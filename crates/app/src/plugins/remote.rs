//! Remote Drive destination tokens, folder picker (`@openexplorer.pickFolder`), confirmed
//! upload/move (`@openexplorer.transfer`), and native `ui.input` state synchronization.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use openexplorer_gdrive::Drive;
use openexplorer_i18n::{t, tr};
use rune::{El, TextEdit, el, icon, row, text};
use rune_kit::{Button, ButtonVariant};
use rune_psychoscript::{Completer, Data};

use super::sandbox::{
    check_confined_no_symlinks_prepared, is_within_root, normalize_lexical, prepare_roots,
};
use super::{PendingGuard, is_safe_plugin_folder_name};
use crate::model::{Location, Space};
use crate::sync::SyncLocation;
use crate::{State, actions, icons, layout, sync, ui};

pub(super) const MAX_DESTINATIONS_PER_PLUGIN: usize = 32;
pub(super) const MAX_PLUGIN_INPUTS_PER_PLUGIN: usize = 64;
pub(super) const MAX_INPUT_TEXT_BYTES: usize = 4096;
pub(super) const MAX_TRANSFER_SOURCES: usize = 500;
pub(super) const MAX_TRANSFER_GROUPS: usize = 64;
pub(super) const MAX_SUBFOLDER_DEPTH: usize = 8;
const MAX_SEGMENT_CHARS: usize = 200;

/// Per-`(email, parent_id)` locks serializing plugin subfolder resolve+create chains so
/// concurrent transfers to the same Drive folder don't create duplicates while unrelated
/// accounts or folders never block each other.
type MkdirLockMap = HashMap<(String, String), Arc<Mutex<()>>>;

static PLUGIN_MKDIR_LOCKS: LazyLock<Mutex<MkdirLockMap>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(super) fn mkdir_lock_for(email: &str, parent_id: &str) -> Arc<Mutex<()>> {
    let mut map = PLUGIN_MKDIR_LOCKS.lock().unwrap_or_else(|e| e.into_inner());
    if map.len() > 128 {
        map.retain(|_, lock| Arc::strong_count(lock) > 1);
    }
    map.entry((email.to_string(), parent_id.to_string()))
        .or_default()
        .clone()
}

pub(super) fn is_valid_dest_token(token: &str) -> bool {
    parse_dest_token_seq(token).is_some()
}

pub(super) fn parse_dest_token_seq(token: &str) -> Option<u64> {
    if token.len() > 32 {
        return None;
    }
    let digits = token.strip_prefix("dest-")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u64>().ok().filter(|&n| n > 0)
}

pub(super) fn sanitize_remote_destinations(
    raw: HashMap<String, BTreeMap<String, SyncLocation>>,
) -> (HashMap<String, BTreeMap<String, SyncLocation>>, u64) {
    let mut max_seq: u64 = 0;
    let mut out = HashMap::new();
    for (pid, map) in raw {
        if !is_safe_plugin_folder_name(&pid) {
            continue;
        }
        let mut entries: Vec<(u64, String, SyncLocation)> = map
            .into_iter()
            .filter_map(|(tok, loc)| {
                let seq = parse_dest_token_seq(&tok)?;
                matches!(loc, SyncLocation::Drive { .. }).then_some((seq, tok, loc))
            })
            .collect();
        entries.sort_by_key(|(seq, _, _)| *seq);
        if entries.len() > MAX_DESTINATIONS_PER_PLUGIN {
            let drain = entries.len() - MAX_DESTINATIONS_PER_PLUGIN;
            entries.drain(0..drain);
        }
        if entries.is_empty() {
            continue;
        }
        let mut clean = BTreeMap::new();
        for (seq, tok, loc) in entries {
            max_seq = max_seq.max(seq);
            clean.insert(tok, loc);
        }
        out.insert(pid, clean);
    }
    (out, max_seq)
}

pub(crate) fn drive_sync_to_location(loc: &SyncLocation) -> Option<Location> {
    match loc {
        SyncLocation::Drive { email, shared_drive_id, shared_drive_name, path } => {
            let space = match (shared_drive_id, shared_drive_name) {
                (Some(id), Some(name)) => Space::Shared { id: id.clone(), name: name.clone() },
                (Some(id), None) => Space::Shared { id: id.clone(), name: id.clone() },
                _ => Space::MyDrive,
            };
            Some(Location::Drive {
                email: email.clone(),
                space,
                path: path.clone(),
            })
        }
        _ => None,
    }
}

pub(super) fn is_valid_input_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'-' | b'.' | b':'))
}

pub(super) fn input_prefix(plugin_id: &str) -> String {
    format!("plugin-input:{plugin_id}:")
}

pub(super) fn clamp_input_text(s: &str) -> String {
    if s.len() <= MAX_INPUT_TEXT_BYTES {
        return s.to_owned();
    }
    let mut end = MAX_INPUT_TEXT_BYTES;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

/// Shared host-side mirror for native `ui.input` fields rendered by plugins.
#[derive(Default)]
pub(super) struct PluginInputSync {
    /// Snapshot of `Plugins::input_edits` copied before each `render_pane_view`.
    pub(super) snapshot: HashMap<String, TextEdit>,
    /// Last value passed by JS (or produced by user typing) so renders don't clobber typing.
    pub(super) last_js_value: HashMap<String, String>,
    /// Programmatic value changes from JS waiting to be written into `Plugins::input_edits`.
    pub(super) pending_resets: HashMap<String, String>,
}

impl PluginInputSync {
    pub(super) fn clear_prefix(&mut self, prefix: &str) {
        self.snapshot.retain(|k, _| !k.starts_with(prefix));
        self.last_js_value.retain(|k, _| !k.starts_with(prefix));
        self.pending_resets.retain(|k, _| !k.starts_with(prefix));
    }

    pub(super) fn plugin_count(&self, prefix: &str) -> usize {
        self.last_js_value.keys().filter(|k| k.starts_with(prefix)).count()
    }

    pub(super) fn flush_resets(&mut self, edits: &mut HashMap<String, TextEdit>) {
        for (k, val) in self.pending_resets.drain() {
            if let Some(ed) = edits.get_mut(&k) {
                *ed = TextEdit::new(val);
            } else {
                edits.insert(k, TextEdit::new(val));
            }
        }
    }

    pub(super) fn apply_reset_for(&mut self, key: &str, edits: &mut HashMap<String, TextEdit>) {
        if let Some(val) = self.pending_resets.remove(key) {
            edits.insert(key.to_string(), TextEdit::new(val));
        }
    }
}

/// Active Drive folder picker request opened by `@openexplorer.pickFolder(options?)`.
pub struct PluginBrowse {
    pub plugin_id: String,
    pub title: Option<String>,
    pub error: Option<(Location, String)>,
    completer: Option<Completer>,
    guard: Option<PendingGuard>,
}

impl PluginBrowse {
    pub(crate) fn new(
        plugin_id: String,
        title: Option<String>,
        completer: Option<Completer>,
        guard: Option<PendingGuard>,
    ) -> Self {
        Self {
            plugin_id,
            title,
            error: None,
            completer,
            guard,
        }
    }

    pub(crate) fn is_live(&self) -> bool {
        self.completer.as_ref().is_none_or(Completer::is_live)
    }

    pub(crate) fn settle_picked(&mut self, token: String, label: String, short_label: String) {
        if let Some(c) = self.completer.take() {
            let mut map = BTreeMap::new();
            map.insert("cancelled".into(), Data::Bool(false));
            map.insert("token".into(), Data::String(token));
            map.insert("label".into(), Data::String(label));
            map.insert("shortLabel".into(), Data::String(short_label));
            map.insert("kind".into(), Data::String("drive".into()));
            c.complete(Data::Map(map));
        }
        let _ = self.guard.take();
    }

    pub(crate) fn settle_cancelled(&mut self) {
        if let Some(c) = self.completer.take() {
            c.complete(super::move_result_cancelled());
        }
        let _ = self.guard.take();
    }
}

impl Drop for PluginBrowse {
    fn drop(&mut self) {
        self.settle_cancelled();
    }
}

/// Title shown on the `Procurar pasta` window while a plugin selects a Google Drive folder.
pub fn picker_title(s: &State) -> &str {
    s.plugin_browse
        .as_ref()
        .and_then(|b| b.title.as_deref())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| t!("plugins.picker_title"))
}

fn chosen_drive_location(s: &State, chosen: &Location) -> Option<SyncLocation> {
    if !actions::editable(chosen) {
        return None;
    }
    match SyncLocation::from_location(chosen)? {
        loc @ SyncLocation::Drive { .. } if loc.reachable(s) => Some(loc),
        _ => None,
    }
}

/// Confirms the selected Drive folder in the plugin picker, mints an opaque host token,
/// settles the JS Promise, and closes the picker window.
pub fn picker_confirm(s: &mut State) {
    let Some(plugin_id) = s.plugin_browse.as_ref().map(|b| b.plugin_id.clone()) else {
        return;
    };
    if !s.plugins.is_plugin_enabled(&plugin_id)
        || !s.plugins.plugin_allows_write_remote(&plugin_id)
        || s.plugin_browse.as_ref().is_some_and(|b| !b.is_live())
    {
        if let Some(mut b) = s.plugin_browse.take() {
            b.settle_cancelled();
        }
        s.close_picker();
        return;
    }
    let chosen = sync::browse_chosen(s);
    let Some(sync_loc) = chosen_drive_location(s, &chosen) else {
        if let Some(b) = &mut s.plugin_browse {
            b.error = Some((chosen, t!("plugins.picker_drive_only").into()));
        }
        s.notify_picker();
        return;
    };
    let Some(token) = s.plugins.register_drive_destination(&plugin_id, sync_loc.clone()) else {
        if let Some(b) = &mut s.plugin_browse {
            b.error = Some((chosen, t!("plugins.picker_drive_only").into()));
        }
        s.notify_picker();
        return;
    };
    let label = sync_loc.display_label();
    let short_label = sync_loc.short_label();
    if let Some(b) = &mut s.plugin_browse {
        b.settle_picked(token, label, short_label);
    }
    s.close_picker();
}

/// Cancels the plugin folder picker window (its `Drop` settles `{ cancelled: true }`).
pub fn picker_cancel(s: &mut State) {
    s.close_picker();
}

/// Renders the `Procurar pasta` window when opened by `@openexplorer.pickFolder`.
pub fn picker_window_view(s: &State, cx: &mut rune::Cx<State>) -> El {
    let Some(b) = s.plugin_browse.as_deref().filter(|_| !s.is_placeholder) else {
        return el();
    };
    let hover = ui::hover_motion(s);
    let k = ui::window_kit(s, cx, hover);
    cx.caption_color(k.c.text_base);
    let title_str = picker_title(s).to_string();
    let title = row()
        .gap(8.0)
        .center_y()
        .child(icon(&icons::M_PLUGIN, 15.0).color(k.c.text_accent))
        .child(text(title_str).font(k.ty.text_small).color(k.c.text_base));
    let titlebar = rune_kit::WindowTitlebar::from_insets(cx.chrome_insets())
        .key("picker-titlebar")
        .leading_padding(12.0)
        .fill(k.c.page)
        .leading(title)
        .build(&k);

    let mut layer = Vec::new();
    if crate::sidebar::has_sidebar_overlay(s) {
        let (w, h) = cx.window_size();
        crate::sidebar::floating_layers(s, &k, true, [w, h], &mut layer);
    }
    let menu = ui::context(s, &k, true, &mut layer);
    let tree_menu = ui::tree_context(s, &k, true, &mut layer);
    let address_menu = ui::address_context(s, &k, true, &mut layer);
    let address_field_menu = ui::address_field_context(s, &k, true, &mut layer);
    if s.dialog_in_picker {
        let window = cx.layout_with("picker-window", |r| [r[2], r[3]]);
        ui::dialog(s, &k, window, false, false, &mut layer);
    }
    let pane = ui::pane(s, &k, layout::PICKER_PANE, false, &mut layer);
    ui::notice_toast(s, &k, crate::runtime::NoticeWindow::Picker, &mut layer);

    let chosen = sync::browse_chosen(s);
    let place = chosen_drive_location(s, &chosen);
    let label = place
        .as_ref()
        .map_or_else(|| crate::address::text(&chosen), SyncLocation::display_label);
    let error = b
        .error
        .as_ref()
        .filter(|(at, _)| *at == chosen)
        .map(|(_, why)| why.clone());
    let failed = error.is_some();
    let note = error.or_else(|| place.is_none().then(|| t!("plugins.picker_drive_only").to_string()));
    let mut what = col().key("picker-chosen").grow(1.0).min_w(0.0).gap(2.0).child(
        row()
            .gap(8.0)
            .center_y()
            .min_w(0.0)
            .child(text(t!("sync_ui.folder")).font(k.ty.text_small).color(k.c.text_muted))
            .child(icon(if place.is_some() { &icons::PROVIDER_GDRIVE } else { &icons::FOLDER }, 15.0))
            .child(
                text(label.clone())
                    .font(k.ty.text_small_medium)
                    .color(k.c.text_base)
                    .truncate()
                    .help_when_truncated(label)
                    .min_w(0.0)
                    .shrink(),
            ),
    );
    if let Some(note) = note {
        let color = if failed { k.c.danger.fg } else { k.c.text_muted };
        what = what.child(
            text(note.clone())
                .font(k.ty.caption())
                .color(color)
                .truncate()
                .help_when_truncated(note)
                .min_w(0.0),
        );
    }
    let footer = row()
        .key("picker-footer")
        .w_full()
        .px(14.0)
        .py(10.0)
        .gap(8.0)
        .center_y()
        .child(what)
        .child(
            Button::new(t!("sync_ui.select_this_folder"))
                .variant(ButtonVariant::Submit)
                .disabled(place.is_none())
                .on_press(picker_confirm)
                .build(&k)
                .key("picker-select"),
        )
        .child(
            Button::new(t!("common.cancel"))
                .variant(ButtonVariant::Neutral)
                .on_press(picker_cancel)
                .build(&k)
                .key("picker-cancel"),
        );

    let root = rune::col()
        .key("picker-window")
        .w_full()
        .h_full()
        .fill(k.c.page)
        .child(titlebar)
        .child(
            row()
                .key("picker-body")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .px(8.0)
                .pt(2.0)
                .child(pane),
        )
        .child(footer)
        .child(menu)
        .child(tree_menu)
        .child(address_menu)
        .child(address_field_menu)
        .hover_motion_within(hover, hover);
    ui::window_root(root, layer, k.c.page)
}

use rune::col;

/// One validated source item for `@openexplorer.transfer`.
#[derive(Clone, Debug)]
pub struct TransferItem {
    pub path: PathBuf,
    pub original_name: String,
    pub rename_to: Option<String>,
    pub is_dir: bool,
}

impl TransferItem {
    #[cfg(test)]
    pub fn effective_name(&self) -> &str {
        self.rename_to.as_deref().unwrap_or(&self.original_name)
    }
}

/// One destination folder + its validated source items inside a [`TransferPrompt`].
#[derive(Clone, Debug)]
pub struct TransferGroup {
    pub destination_token: String,
    pub destination_label: String,
    pub resolved_dest: Option<SyncLocation>,
    pub subfolders: Vec<String>,
    pub items: Vec<TransferItem>,
}

impl TransferGroup {
    pub(crate) fn new(
        destination_token: String,
        subfolders: Vec<String>,
        items: Vec<TransferItem>,
    ) -> Self {
        Self {
            destination_token,
            destination_label: String::new(),
            resolved_dest: None,
            subfolders,
            items,
        }
    }
}

/// Confirmation prompt sent to the UI when a plugin requests `@openexplorer.transfer(req)`.
pub struct TransferPrompt {
    pub plugin_id: String,
    pub plugin_name: String,
    pub groups: Vec<TransferGroup>,
    pub remove_local: bool,
    pub reload: Vec<Location>,
    completer: Option<Completer>,
    guard: Option<PendingGuard>,
}

impl TransferPrompt {
    pub(crate) fn new(
        plugin_id: String,
        plugin_name: String,
        groups: Vec<TransferGroup>,
        remove_local: bool,
        reload: Vec<Location>,
        completer: Option<Completer>,
        guard: Option<PendingGuard>,
    ) -> Self {
        Self {
            plugin_id,
            plugin_name,
            groups,
            remove_local,
            reload,
            completer,
            guard,
        }
    }

    pub fn total_items(&self) -> usize {
        self.groups.iter().map(|g| g.items.len()).sum()
    }

    /// Builds a single-group preview prompt for headless UI scenes without touching real files or VM completers.
    pub fn preview(
        plugin_name: String,
        destination_label: String,
        subfolders: Vec<String>,
        items: Vec<TransferItem>,
        remove_local: bool,
    ) -> Self {
        Self::preview_batch(
            plugin_name,
            vec![TransferGroup {
                destination_token: String::new(),
                destination_label,
                resolved_dest: None,
                subfolders,
                items,
            }],
            remove_local,
        )
    }

    /// Builds a multi-group preview prompt for headless UI scenes or tests.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn preview_batch(
        plugin_name: String,
        groups: Vec<TransferGroup>,
        remove_local: bool,
    ) -> Self {
        Self {
            plugin_id: String::new(),
            plugin_name,
            groups,
            remove_local,
            reload: Vec::new(),
            completer: None,
            guard: None,
        }
    }

    pub fn is_stale(&self) -> bool {
        self.completer.as_ref().is_some_and(|c| !c.is_live())
    }

    pub fn settle_queued(&mut self, queued: usize) {
        if let Some(c) = self.completer.take() {
            c.complete(super::move_result_queued(queued));
        }
        let _ = self.guard.take();
    }

    pub fn settle_cancelled(&mut self) {
        if let Some(c) = self.completer.take() {
            c.complete(super::move_result_cancelled());
        }
        let _ = self.guard.take();
    }

    pub fn settle_err(&mut self, err: &str) {
        if let Some(c) = self.completer.take() {
            c.reject(err);
        }
        let _ = self.guard.take();
    }
}

impl Drop for TransferPrompt {
    fn drop(&mut self) {
        self.settle_cancelled();
    }
}

pub(crate) fn validate_segment(raw: &str, what: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{what} cannot be empty"));
    }
    if trimmed.chars().count() > MAX_SEGMENT_CHARS {
        return Err(format!("{what} exceeds {MAX_SEGMENT_CHARS} characters"));
    }
    if trimmed == "." || trimmed == ".." {
        return Err(format!("{what} cannot be `.` or `..`"));
    }
    if trimmed.contains(['/', '\\', '\0'])
        || trimmed.chars().any(|c| {
            c.is_control()
                || matches!(
                    c,
                    '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
                )
        })
    {
        return Err(format!("{what} contains invalid path characters"));
    }
    if let Some(why) = crate::ops::invalid_file_name(trimmed) {
        return Err(why);
    }
    Ok(trimmed.to_string())
}

#[cfg(test)]
pub(crate) struct ValidatedTransfer {
    pub(crate) items: Vec<TransferItem>,
    #[allow(dead_code)]
    pub(crate) subfolders: Vec<String>,
    #[allow(dead_code)]
    pub(crate) reload: Vec<Location>,
}

fn is_strictly_within_prepared(
    clean: &Path,
    canon: &Path,
    prepared_roots: &[(PathBuf, PathBuf)],
) -> bool {
    prepared_roots.iter().any(|(nr, cr)| {
        is_within_root(clean, nr)
            && is_within_root(canon, cr)
            && canon.components().count() > cr.components().count()
    })
}

pub(super) struct RawTransferGroup {
    pub(super) destination: String,
    pub(super) sources: Vec<String>,
    pub(super) subfolders: Vec<String>,
    pub(super) renames: BTreeMap<String, String>,
}

pub(super) fn validate_transfer_batch(
    raw_groups: &[RawTransferGroup],
    roots: &[PathBuf],
) -> Result<(Vec<TransferGroup>, Vec<Location>), String> {
    if raw_groups.is_empty() {
        return Err("batches must not be empty".into());
    }
    if raw_groups.len() > MAX_TRANSFER_GROUPS {
        return Err(format!("too many batches (max {MAX_TRANSFER_GROUPS})"));
    }

    let prepared_roots = prepare_roots(roots);
    let mut global_seen_canon: HashSet<PathBuf> = HashSet::new();
    let mut global_accepted_canon: Vec<(PathBuf, bool)> = Vec::new();
    let mut seen_target_names: HashMap<(String, Vec<String>), HashSet<String>> = HashMap::new();
    let mut reload_seen: HashSet<PathBuf> = HashSet::new();
    let mut reload: Vec<Location> = Vec::new();
    let mut groups: Vec<TransferGroup> = Vec::with_capacity(raw_groups.len());
    let mut total_items: usize = 0;

    for raw in raw_groups {
        let dest_token = raw.destination.trim();
        if dest_token.is_empty() {
            return Err("destination must be a non-empty token string".into());
        }
        if raw.sources.is_empty() {
            return Err("sources must not be empty".into());
        }
        if raw.subfolders.len() > MAX_SUBFOLDER_DEPTH {
            return Err(format!("too many subfolders (max {MAX_SUBFOLDER_DEPTH})"));
        }
        let mut subfolders = Vec::with_capacity(raw.subfolders.len());
        for seg in &raw.subfolders {
            subfolders.push(validate_segment(seg, "subfolder name")?);
        }
        let target_key = (
            dest_token.to_string(),
            subfolders.iter().map(|s| s.to_lowercase()).collect::<Vec<_>>(),
        );
        let group_names = seen_target_names.entry(target_key).or_default();

        let mut items = Vec::with_capacity(raw.sources.len());
        let mut group_seen_canon: HashSet<PathBuf> = HashSet::new();
        let mut seen_raw_keys: HashSet<String> = HashSet::new();

        for raw_src in &raw.sources {
            let src_path = Path::new(raw_src);
            if !src_path.is_absolute() {
                return Err("source path must be absolute".into());
            }
            let clean_src = normalize_lexical(src_path)
                .ok_or_else(|| "path traversal (`..`) is not allowed".to_string())?;
            let meta = std::fs::symlink_metadata(&clean_src).map_err(|e| e.to_string())?;
            if meta.file_type().is_symlink() {
                return Err("symlinks cannot be transferred by plugins".into());
            }
            let is_dir = meta.is_dir();
            if !is_dir && !meta.is_file() {
                return Err("only regular files or folders can be transferred by plugins".into());
            }
            let parent = clean_src
                .parent()
                .ok_or_else(|| "source path has no parent folder".to_string())?;
            let canon_src = check_confined_no_symlinks_prepared(&clean_src, &prepared_roots)?;
            if !is_strictly_within_prepared(&clean_src, &canon_src, &prepared_roots) {
                return Err("source folder cannot be an allowed root".into());
            }
            if !group_seen_canon.insert(canon_src.clone()) {
                continue;
            }
            if !global_seen_canon.insert(canon_src.clone()) {
                return Err("source path appears in multiple batches".into());
            }
            if global_accepted_canon.iter().any(|(other, other_is_dir)| {
                (*other_is_dir && is_within_root(&canon_src, other))
                    || (is_dir && is_within_root(other, &canon_src))
            }) {
                return Err("overlapping source folder and item in batch".into());
            }
            total_items += 1;
            if total_items > MAX_TRANSFER_SOURCES {
                return Err(format!("too many sources (max {MAX_TRANSFER_SOURCES})"));
            }
            global_accepted_canon.push((canon_src.clone(), is_dir));
            seen_raw_keys.insert(raw_src.clone());
            let original_name = clean_src
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "source path has no filename".to_string())?;
            let rename_to = match raw.renames.get(raw_src) {
                Some(target) => {
                    let clean_name = validate_segment(target, "rename target")?;
                    (clean_name != original_name).then_some(clean_name)
                }
                None => None,
            };
            let effective = rename_to.as_deref().unwrap_or(&original_name);
            if !group_names.insert(effective.to_string()) {
                return Err(format!("duplicate destination name in batch: {effective}"));
            }
            let canon_parent = canon_src
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| parent.to_path_buf());
            if reload_seen.insert(canon_parent) {
                reload.push(Location::Local(parent.to_path_buf()));
            }
            items.push(TransferItem {
                path: clean_src,
                original_name,
                rename_to,
                is_dir,
            });
        }

        for key in raw.renames.keys() {
            if !seen_raw_keys.contains(key) {
                return Err("rename key must match a source path".into());
            }
        }
        groups.push(TransferGroup::new(dest_token.to_string(), subfolders, items));
    }

    Ok((groups, reload))
}

#[cfg(test)]
pub(crate) fn validate_transfer_request(
    raw_sources: &[String],
    raw_subfolders: &[String],
    raw_renames: &BTreeMap<String, String>,
    roots: &[PathBuf],
) -> Result<ValidatedTransfer, String> {
    let single = RawTransferGroup {
        destination: "single".into(),
        sources: raw_sources.to_vec(),
        subfolders: raw_subfolders.to_vec(),
        renames: raw_renames.clone(),
    };
    let (mut groups, reload) = validate_transfer_batch(&[single], roots)?;
    let g = groups.pop().expect("single validated transfer group");
    Ok(ValidatedTransfer {
        items: g.items,
        subfolders: g.subfolders,
        reload,
    })
}

pub(crate) fn revalidate_items(items: &[TransferItem], roots: &[PathBuf]) -> Result<Vec<TransferItem>, String> {
    let prepared_roots = prepare_roots(roots);
    let mut live = Vec::with_capacity(items.len());
    let mut seen_canon = HashSet::new();
    let mut accepted_canon: Vec<(PathBuf, bool)> = Vec::with_capacity(items.len());
    let mut seen_names = HashSet::new();
    for item in items {
        let clean = normalize_lexical(&item.path)
            .ok_or_else(|| "path traversal (`..`) is not allowed".to_string())?;
        let meta = std::fs::symlink_metadata(&clean).map_err(|e| e.to_string())?;
        if meta.file_type().is_symlink() {
            return Err(t!("plugins.err_symlink_upload").into());
        }
        let is_dir = meta.is_dir();
        if !is_dir && !meta.is_file() {
            return Err(t!("plugins.err_symlink_upload").into());
        }
        let canon = check_confined_no_symlinks_prepared(&clean, &prepared_roots)?;
        if !is_strictly_within_prepared(&clean, &canon, &prepared_roots) {
            return Err("source folder cannot be an allowed root".into());
        }
        if !seen_canon.insert(canon.clone()) {
            return Err("duplicate source path in batch".into());
        }
        if accepted_canon.iter().any(|(other, other_is_dir)| {
            (*other_is_dir && is_within_root(&canon, other))
                || (is_dir && is_within_root(other, &canon))
        }) {
            return Err("overlapping source folder and item in batch".into());
        }
        accepted_canon.push((canon, is_dir));
        let rename_to = match &item.rename_to {
            Some(name) => Some(validate_segment(name, "rename target")?),
            None => None,
        };
        let eff = rename_to.as_deref().unwrap_or(&item.original_name);
        if !seen_names.insert(eff.to_string()) {
            return Err(format!("duplicate destination name in batch: {eff}"));
        }
        live.push(TransferItem {
            path: clean,
            original_name: item.original_name.clone(),
            rename_to,
            is_dir,
        });
    }
    Ok(live)
}

/// Pure subfolder resolution step parameterized by Drive callbacks for unit testing.
#[cfg(test)]
pub(crate) fn ensure_subfolders_with(
    start_id: &str,
    subfolders: &[String],
    cancelled: &dyn Fn() -> bool,
    find_child: impl FnMut(&str, &str) -> Result<Option<(String, bool, bool)>, String>,
    create_folder: impl FnMut(&str, &str) -> Result<String, String>,
) -> Result<String, String> {
    ensure_subfolders_locked(
        start_id,
        subfolders,
        cancelled,
        |_cur_id| Arc::new(Mutex::new(())),
        find_child,
        create_folder,
    )
}

/// Resolves or creates each segment of `subfolders`, acquiring and releasing `lock_for(cur_id)`
/// around each segment's lookup-and-create step so at most one parent lock is held at a time.
pub(super) fn ensure_subfolders_locked(
    start_id: &str,
    subfolders: &[String],
    cancelled: &dyn Fn() -> bool,
    lock_for: impl Fn(&str) -> Arc<Mutex<()>>,
    mut find_child: impl FnMut(&str, &str) -> Result<Option<(String, bool, bool)>, String>,
    mut create_folder: impl FnMut(&str, &str) -> Result<String, String>,
) -> Result<String, String> {
    let mut cur_id = start_id.to_string();
    for seg in subfolders {
        if cancelled() {
            return Err(crate::ops::CANCELLED.into());
        }
        let lock = lock_for(&cur_id);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        if cancelled() {
            return Err(crate::ops::CANCELLED.into());
        }
        match find_child(&cur_id, seg)? {
            Some((id, is_dir, is_shortcut)) => {
                if is_dir && !is_shortcut {
                    cur_id = id;
                } else {
                    return Err(tr!("plugins.transfer_subfolder_file_clash", name = seg.as_str()));
                }
            }
            None => {
                if cancelled() {
                    return Err(crate::ops::CANCELLED.into());
                }
                cur_id = create_folder(seg, &cur_id)?;
            }
        }
    }
    Ok(cur_id)
}

/// Resolves or creates each segment of `subfolders` under `parent_id`, serialized per
/// `(email, cur_id)` for each segment so concurrent transfers from overlapping roots don't
/// create duplicate sibling folders.
pub(crate) fn ensure_drive_subfolders(
    d: &Drive,
    email: &str,
    parent_id: &str,
    shared_drive: Option<&str>,
    subfolders: &[String],
    cancelled: &dyn Fn() -> bool,
) -> Result<String, String> {
    ensure_subfolders_locked(
        parent_id,
        subfolders,
        cancelled,
        |cur_id| mkdir_lock_for(email, cur_id),
        |cur, seg| {
            let found = d.child_named(cur, shared_drive, seg)?;
            Ok(found.map(|f| (f.id, f.is_dir, f.target.is_some())))
        },
        |seg, cur| Ok(d.create_folder(seg, cur)?.id),
    )
}
