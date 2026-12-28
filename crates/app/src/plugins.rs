//! Sandboxed JavaScript community plugins powered by `rune-psychoscript`.
//!
//! Each subfolder of the plugins directory holding an `init.js` loads into its own VM, exposing
//! commands on local folders and optional custom pane views. File access is strictly confined to
//! the active root folders via `@openexplorer` (`list`, `walk`) and `ui.image`.

mod fetch;
mod host;
mod remote;
mod sandbox;
mod ui_nodes;
#[cfg(test)]
mod tests;

pub use remote::{PluginBrowse, TransferGroup, TransferItem, TransferPrompt};
pub(crate) use remote::{
    drive_sync_to_location, ensure_drive_subfolders, picker_title, picker_window_view,
    revalidate_items,
};
#[cfg(test)]
pub(crate) use remote::ensure_subfolders_with;

use std::cell::{Cell, Ref, RefCell};
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use openexplorer_i18n::{t, tr};
use rune::{El, Image, ImageCache, SurfaceFit, Tx, Waker, el};
use rune_psychoscript::{Completer, Data, JsFn, Script};
use serde::{Deserialize, Serialize};

use crate::State;
use crate::model::Location;

pub use fetch::is_safe_network_host;
pub(crate) use sandbox::check_action_confined_path;
use sandbox::{check_confined_no_symlinks, effective_perms, is_within_root, normalize_lexical};

const MAX_REMOTE_IMAGE_ENTRIES: usize = 256;
const MAX_PLUGIN_SETTINGS: usize = 16;
const MAX_SETTING_VAL_BYTES: usize = 4096;
const MAX_STORAGE_BYTES: usize = 64 * 1024;
const MAX_STORAGE_KEYS: usize = 64;
const MAX_NETWORK_HOSTS: usize = 16;

/// Where a runnable plugin command appears in a pane's context menu.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CommandScope {
    /// Only when right-clicking the open folder itself (no selected items).
    #[default]
    Folder,
    /// Only when one or more items are selected.
    Selection,
    /// Both on empty folder background and with selected items.
    Any,
}

/// Capabilities explicitly declared by a plugin and individually approved/revoked by the user.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PluginPermissions {
    pub read_files: bool,
    pub open_files: bool,
    pub write_remote: bool,
    pub network: Vec<String>,
}

impl PluginPermissions {
    pub fn normalized(&self) -> Self {
        let mut net: Vec<String> = self
            .network
            .iter()
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| is_safe_network_host(h))
            .collect();
        net.sort();
        net.dedup();
        net.truncate(MAX_NETWORK_HOSTS);
        Self {
            read_files: self.read_files,
            open_files: self.open_files,
            write_remote: self.write_remote,
            network: net,
        }
    }

    pub fn is_empty(&self) -> bool {
        !self.read_files && !self.open_files && !self.write_remote && self.network.is_empty()
    }

    pub fn count(&self) -> usize {
        usize::from(self.read_files)
            + usize::from(self.open_files)
            + usize::from(self.write_remote)
            + self.network.len()
    }

    /// Capabilities in `self` that are not currently granted in `granted`.
    pub fn pending_against(&self, granted: &Self) -> Self {
        let grant_set: HashSet<&str> = granted.network.iter().map(String::as_str).collect();
        Self {
            read_files: self.read_files && !granted.read_files,
            open_files: self.open_files && !granted.open_files,
            write_remote: self.write_remote && !granted.write_remote,
            network: self
                .network
                .iter()
                .filter(|h| !grant_set.contains(h.as_str()))
                .cloned()
                .collect(),
        }
    }

    /// Capabilities both declared in `self` and approved in `granted`.
    pub fn effective_against(&self, granted: &Self) -> Self {
        let grant_set: HashSet<&str> = granted.network.iter().map(String::as_str).collect();
        Self {
            read_files: self.read_files && granted.read_files,
            open_files: self.open_files && granted.open_files,
            write_remote: self.write_remote && granted.write_remote,
            network: self
                .network
                .iter()
                .filter(|h| grant_set.contains(h.as_str()))
                .cloned()
                .collect(),
        }
    }

    pub fn is_network_allowed(&self, host: &str) -> bool {
        let low = host.trim().to_ascii_lowercase();
        self.network.iter().any(|h| h == &low)
    }
}

fn clean_meta_str(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for ch in raw.trim().chars() {
        if ch.is_control() {
            continue;
        }
        if out.chars().count() >= max_chars {
            break;
        }
        out.push(ch);
    }
    out
}

fn sanitize_setting_defs(defs: Vec<PluginSettingDef>) -> Vec<PluginSettingDef> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(defs.len().min(MAX_PLUGIN_SETTINGS));
    for d in defs {
        if !is_valid_setting_id(&d.id) || !seen.insert(d.id.clone()) {
            continue;
        }
        let label = {
            let l = clean_meta_str(&d.label, 128);
            if l.is_empty() { d.id.clone() } else { l }
        };
        let description = clean_meta_str(&d.description, 512);
        out.push(PluginSettingDef {
            id: d.id,
            label,
            description,
            secret: d.secret,
        });
        if out.len() >= MAX_PLUGIN_SETTINGS {
            break;
        }
    }
    out
}

fn scrub_secrets(msg: &str, defs: &Arc<Mutex<Vec<PluginSettingDef>>>, vals: &Arc<Mutex<BTreeMap<String, String>>>) -> String {
    let secret_vals: Vec<String> = {
        let ds = defs.lock().unwrap_or_else(|e| e.into_inner());
        let vs = vals.lock().unwrap_or_else(|e| e.into_inner());
        ds.iter()
            .filter(|d| d.secret)
            .filter_map(|d| vs.get(&d.id))
            .filter(|v| v.len() >= 4)
            .cloned()
            .collect()
    };
    let mut out = msg.to_string();
    for secret in secret_vals {
        if out.contains(&secret) {
            out = out.replace(&secret, "[secret]");
        }
    }
    out
}

#[derive(Default)]
struct RemoteImageCache {
    map: HashMap<String, VerifyState>,
    order: VecDeque<String>,
}

impl RemoteImageCache {
    fn get(&self, url: &str) -> Option<VerifyState> {
        self.map.get(url).cloned()
    }

    fn insert(&mut self, url: String, state: VerifyState) {
        if !self.map.contains_key(&url) {
            let mut rotations = self.order.len();
            while self.map.len() >= MAX_REMOTE_IMAGE_ENTRIES && rotations > 0 {
                let Some(oldest) = self.order.pop_front() else {
                    break;
                };
                if matches!(self.map.get(&oldest), Some(VerifyState::Pending)) {
                    self.order.push_back(oldest);
                    rotations -= 1;
                } else {
                    self.map.remove(&oldest);
                }
            }
            self.order.push_back(url.clone());
        }
        self.map.insert(url, state);
    }

    fn remove(&mut self, url: &str) {
        self.map.remove(url);
    }

    fn remove_paths(&mut self, paths: &[PathBuf]) {
        if paths.is_empty() {
            return;
        }
        self.map
            .retain(|_, v| !matches!(v, VerifyState::Allowed(p) if paths.iter().any(|ev| ev == p)));
    }

    fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }
}

fn draw_scaled_image(
    images: &Option<Rc<ImageCache>>,
    canon: &Path,
    w: f32,
    h: f32,
    mut node: El,
    pending_imgs: &RefCell<Vec<Image>>,
) -> El {
    if let Some(images) = images {
        let size_pt = scaled_cover_pt(w, h);
        let img = images.file_scaled(canon, size_pt, 2.0);
        node = node.pixels_fit(img.pixels(), SurfaceFit::Fill);
        if !img.is_ready() {
            let mut pending = pending_imgs.borrow_mut();
            let id = img.id();
            if !pending.iter().any(|existing| existing.id() == id) {
                pending.push(img);
            }
        }
    }
    node
}

/// Configuration field declared by `module.exports.settings` and edited in Opções › Plugins.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginSettingDef {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub secret: bool,
}

fn is_valid_setting_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 48
        && id
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'-'))
}

fn setting_keyring_entry(plugin_id: &str, setting_id: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new("openexplorer", &format!("plugin:{plugin_id}:{setting_id}"))
        .map_err(|e| e.to_string())
}

fn load_setting_secret(plugin_id: &str, setting_id: &str) -> String {
    if cfg!(test) {
        return String::new();
    }
    setting_keyring_entry(plugin_id, setting_id)
        .and_then(|e| e.get_password().map_err(|e| e.to_string()))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn save_setting_secret(plugin_id: &str, setting_id: &str, value: &str) -> Result<(), String> {
    if cfg!(test) {
        return Ok(());
    }
    let entry = setting_keyring_entry(plugin_id, setting_id)?;
    let trimmed = value.trim();
    if trimmed.is_empty() {
        let _ = entry.delete_credential();
    } else {
        entry.set_password(trimmed).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// One command exported by a plugin.
pub struct PluginCommand {
    pub id: String,
    pub label: String,
    pub scope: CommandScope,
    pub view: Option<JsFn>,
    pub run: Option<JsFn>,
    pub on_zoom: Option<JsFn>,
}

#[derive(Default)]
struct LoadedMeta {
    name: String,
    version: Option<String>,
    description: Option<String>,
    permissions: PluginPermissions,
    settings: Vec<PluginSettingDef>,
    commands: Vec<PluginCommand>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct CachedMeta {
    name: String,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    permissions: PluginPermissions,
    #[serde(default)]
    settings: Vec<PluginSettingDef>,
}

const MAX_SAVED_FOLDER_VIEWS: usize = 512;

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct StoredPluginState {
    disabled: BTreeSet<String>,
    meta: HashMap<String, CachedMeta>,
    granted: HashMap<String, PluginPermissions>,
    settings: HashMap<String, BTreeMap<String, String>>,
    folder_views: BTreeMap<String, (String, String)>,
    remote_destinations: HashMap<String, BTreeMap<String, crate::sync::SyncLocation>>,
    next_dest_seq: u64,
}

fn folder_view_key(dir: &Path) -> Option<String> {
    let clean = normalize_lexical(dir)?;
    if !clean.is_absolute() {
        return None;
    }
    let mut s = clean.to_str()?.to_owned();
    if crate::ops::IGNORES_CASE {
        s = s.to_lowercase();
    }
    (!s.is_empty()).then_some(s)
}

static STATE_SAVE_NONCE: AtomicU64 = AtomicU64::new(1);
const MAX_STATE_BYTES: u64 = 1024 * 1024;

fn is_safe_plugin_folder_name(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('.')
        && id != ".."
        && !id.ends_with([' ', '.'])
        && !id.contains(['/', '\\', ':', '\0'])
        && !id.chars().any(char::is_control)
        && !crate::plugin_catalog::is_windows_reserved(id)
}

fn atomic_write_bytes(path: &Path, bytes: &[u8], sync_to_disk: bool) -> Result<(), String> {
    let parent = path.parent().ok_or_else(|| "invalid storage path".to_string())?;
    if let Ok(meta) = std::fs::symlink_metadata(parent)
        && (meta.file_type().is_symlink() || !meta.is_dir())
    {
        return Err("storage directory must not be a symlink".into());
    }
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let meta = std::fs::symlink_metadata(parent).map_err(|e| e.to_string())?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err("storage directory must not be a symlink".into());
    }
    let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("plugin-data.json");
    let nonce = STATE_SAVE_NONCE.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{fname}.{}.{nonce}.tmp", std::process::id()));
    use std::io::Write as _;
    let res = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .and_then(|mut f| {
            f.write_all(bytes)?;
            if sync_to_disk {
                f.sync_all()?;
            }
            Ok(())
        })
        .and_then(|()| std::fs::rename(&tmp, path));
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res.map_err(|e| e.to_string())
}

impl StoredPluginState {
    fn load(path: &Path) -> Self {
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            return Self::default();
        };
        if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_STATE_BYTES {
            return Self::default();
        }
        let Some(mut loaded): Option<Self> = std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
        else {
            return Self::default();
        };
        let mut clean_views = BTreeMap::new();
        for (raw_key, (pid, cid)) in std::mem::take(&mut loaded.folder_views) {
            let Some(norm_key) = folder_view_key(Path::new(&raw_key)) else {
                continue;
            };
            if !is_safe_plugin_folder_name(&pid)
                || cid.is_empty()
                || cid.len() > 64
                || cid.chars().any(char::is_control)
            {
                continue;
            }
            clean_views.insert(norm_key, (pid, cid));
            if clean_views.len() >= MAX_SAVED_FOLDER_VIEWS {
                break;
            }
        }
        loaded.folder_views = clean_views;
        let (clean_dests, max_seq) =
            remote::sanitize_remote_destinations(std::mem::take(&mut loaded.remote_destinations));
        loaded.remote_destinations = clean_dests;
        loaded.next_dest_seq = loaded.next_dest_seq.max(max_seq);
        loaded
    }

    fn save(&self, path: &Path) {
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = atomic_write_bytes(path, json.as_bytes(), true);
        }
    }
}

/// One loaded or disabled community plugin (`<plugins_dir>/<id>/init.js`).
pub struct Plugin {
    pub id: String,
    dir: PathBuf,
    script: Option<Script>,
    meta: Rc<RefCell<LoadedMeta>>,
    action_roots: Arc<Mutex<Vec<PathBuf>>>,
    declared_perms: Arc<Mutex<PluginPermissions>>,
    granted_perms: Arc<Mutex<PluginPermissions>>,
    setting_defs: Arc<Mutex<Vec<PluginSettingDef>>>,
    setting_values: Arc<Mutex<BTreeMap<String, String>>>,
    alive: Arc<AtomicBool>,
    cache_lock: Arc<Mutex<()>>,
    remote_images: Arc<Mutex<RemoteImageCache>>,
    enabled: bool,
    static_error: Option<String>,
}

impl Plugin {
    pub fn name(&self) -> Ref<'_, str> {
        Ref::map(self.meta.borrow(), |m| m.name.as_str())
    }

    pub fn commands(&self) -> Ref<'_, [PluginCommand]> {
        Ref::map(self.meta.borrow(), |m| m.commands.as_slice())
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn version(&self) -> Option<String> {
        self.meta.borrow().version.clone()
    }

    pub fn description(&self) -> Option<String> {
        self.meta.borrow().description.clone()
    }

    pub fn declared_permissions(&self) -> PluginPermissions {
        self.declared_perms.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn granted_permissions(&self) -> PluginPermissions {
        self.granted_perms.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn pending_permissions(&self) -> PluginPermissions {
        self.declared_permissions()
            .pending_against(&self.granted_permissions())
    }

    pub fn settings_defs(&self) -> Vec<PluginSettingDef> {
        self.setting_defs.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn settings_values(&self) -> BTreeMap<String, String> {
        self.setting_values.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn error(&self) -> Option<String> {
        if let Some(err) = &self.static_error {
            return Some(err.clone());
        }
        self.script
            .as_ref()
            .and_then(|s| s.error())
            .map(|e| e.message)
    }
}

/// Host navigation / open / folder-picker action sent from `@openexplorer`.
pub(crate) enum PluginAction {
    Navigate {
        plugin_id: String,
        path: PathBuf,
        completer: Option<Completer>,
        guard: Option<PendingGuard>,
    },
    Open {
        plugin_id: String,
        path: PathBuf,
        completer: Option<Completer>,
        guard: Option<PendingGuard>,
    },
    PickFolder {
        plugin_id: String,
        title: Option<String>,
        initial_token: Option<String>,
        completer: Option<Completer>,
        guard: Option<PendingGuard>,
    },
}

impl PluginAction {
    pub(crate) fn plugin_id(&self) -> &str {
        match self {
            PluginAction::Navigate { plugin_id, .. }
            | PluginAction::Open { plugin_id, .. }
            | PluginAction::PickFolder { plugin_id, .. } => plugin_id,
        }
    }

    pub(crate) fn is_live(&self) -> bool {
        match self {
            PluginAction::Navigate { completer, .. }
            | PluginAction::Open { completer, .. }
            | PluginAction::PickFolder { completer, .. } => {
                completer.as_ref().is_none_or(Completer::is_live)
            }
        }
    }

    pub(crate) fn settle_ok(&mut self) {
        match self {
            PluginAction::Navigate { completer, guard, .. }
            | PluginAction::Open { completer, guard, .. } => {
                if let Some(c) = completer.take() {
                    c.complete(Data::Bool(true));
                }
                let _ = guard.take();
            }
            PluginAction::PickFolder { completer, guard, .. } => {
                if let Some(c) = completer.take() {
                    c.complete(move_result_cancelled());
                }
                let _ = guard.take();
            }
        }
    }

    pub(crate) fn settle_err(&mut self, err: &str) {
        match self {
            PluginAction::Navigate { completer, guard, .. }
            | PluginAction::Open { completer, guard, .. }
            | PluginAction::PickFolder { completer, guard, .. } => {
                if let Some(c) = completer.take() {
                    c.reject(err);
                }
                let _ = guard.take();
            }
        }
    }

    pub(crate) fn take_pick_folder(&mut self) -> Option<PickFolderParts> {
        match self {
            PluginAction::PickFolder { plugin_id, title, initial_token, completer, guard } => Some(PickFolderParts {
                plugin_id: std::mem::take(plugin_id),
                title: title.take(),
                initial_token: initial_token.take(),
                completer: completer.take(),
                guard: guard.take(),
            }),
            _ => None,
        }
    }
}

pub(crate) struct PickFolderParts {
    pub(crate) plugin_id: String,
    pub(crate) title: Option<String>,
    pub(crate) initial_token: Option<String>,
    pub(crate) completer: Option<Completer>,
    pub(crate) guard: Option<PendingGuard>,
}

impl Drop for PluginAction {
    fn drop(&mut self) {
        self.settle_err("cancelled");
    }
}

/// Confirmation prompt sent to the UI when a plugin requests `@openexplorer.move(paths, to)`.
pub struct MovePrompt {
    pub plugin_name: String,
    pub file_count: usize,
    pub sources: Vec<PathBuf>,
    pub dst: PathBuf,
    pub folders: Vec<(String, usize)>,
    pub reload: Vec<Location>,
    completer: Option<Completer>,
}

impl MovePrompt {
    /// Builds a preview prompt for headless UI scenes without touching real files or VM completers.
    pub fn preview(plugin_name: String, dst: PathBuf, file_count: usize, folders: Vec<(String, usize)>) -> Self {
        MovePrompt {
            plugin_name,
            file_count,
            sources: Vec::new(),
            dst,
            folders,
            reload: Vec::new(),
            completer: None,
        }
    }

    /// Whether the plugin VM or promise was torn down before the user answered.
    pub fn is_stale(&self) -> bool {
        self.completer.as_ref().is_some_and(|c| !c.is_live())
    }

    /// Resolves `@openexplorer.move(...)` with `{ queued: n }`.
    pub fn settle_queued(&mut self, queued: usize) {
        if let Some(c) = self.completer.take() {
            c.complete(move_result_queued(queued));
        }
    }

    /// Resolves `@openexplorer.move(...)` with `{ cancelled: true }`.
    pub fn settle_cancelled(&mut self) {
        if let Some(c) = self.completer.take() {
            c.complete(move_result_cancelled());
        }
    }
}

impl Drop for MovePrompt {
    fn drop(&mut self) {
        if let Some(c) = self.completer.take() {
            c.complete(move_result_cancelled());
        }
    }
}

fn move_result_queued(queued: usize) -> Data {
    let mut map = BTreeMap::new();
    map.insert("queued".into(), Data::Integer(i64::try_from(queued).unwrap_or(i64::MAX)));
    Data::Map(map)
}

fn move_result_cancelled() -> Data {
    let mut map = BTreeMap::new();
    map.insert("cancelled".into(), Data::Bool(true));
    Data::Map(map)
}

const REMOTE_IMAGE_RETRY_COOLDOWN: Duration = Duration::from_secs(30);

#[derive(Clone)]
enum VerifyState {
    Pending,
    Allowed(PathBuf),
    Denied,
    Cooldown(std::time::Instant),
}

/// All loaded plugins and the shared host state they access.
#[derive(Default)]
pub struct Plugins {
    plugins: Vec<Plugin>,
    allowed_roots: Arc<Mutex<Vec<PathBuf>>>,
    roots_gen: Arc<AtomicU64>,
    verify_ver: Arc<AtomicU64>,
    polled_verify_ver: u64,
    rendered_verify_ver: Cell<u64>,
    verified_images: Arc<Mutex<HashMap<(u64, String), VerifyState>>>,
    images: Option<Rc<ImageCache>>,
    waker: Option<Waker>,
    outbox: Option<Sender<crate::Msg>>,
    dir: Option<PathBuf>,
    state_path: Option<PathBuf>,
    image_cache_root: Option<PathBuf>,
    state: StoredPluginState,
    pending_dir: Option<PathBuf>,
    pending_scene_plugin: Option<&'static str>,
    pending_scene_state: Option<PathBuf>,
    pending_ops: Arc<AtomicUsize>,
    pending_images: Rc<RefCell<Vec<Image>>>,
    last_error: Arc<Mutex<Option<String>>>,
    /// Native `TextEdit` state backing `ui.input` nodes, owned directly on `Plugins` so
    /// `rune_kit::TextInput::on_edit_opt` can return `&mut TextEdit` tied to `&mut State`.
    pub(crate) input_edits: HashMap<String, rune::TextEdit>,
    input_sync: Rc<RefCell<remote::PluginInputSync>>,
}

/// Mock installed plugin entry for headless Opções scenes without touching disk or VMs.
pub struct PreviewPlugin<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub version: Option<&'a str>,
    pub description: Option<&'a str>,
    pub permissions: PluginPermissions,
    pub granted: PluginPermissions,
    pub settings: &'a [(&'a str, &'a str, &'a str, bool)],
    pub enabled: bool,
    pub error: Option<&'a str>,
}

impl Plugins {
    pub fn is_empty(&self) -> bool {
        self.plugins.is_empty()
    }

    pub fn len(&self) -> usize {
        self.plugins.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Plugin> {
        self.plugins.iter()
    }

    pub fn index_of(&self, id: &str) -> Option<usize> {
        self.plugins.iter().position(|p| p.id == id)
    }

    pub fn is_installed(&self, id: &str) -> bool {
        self.plugins.iter().any(|p| p.id == id)
    }

    pub fn installed_version(&self, id: &str) -> Option<String> {
        self.plugins.iter().find(|p| p.id == id).and_then(Plugin::version)
    }

    pub fn dir(&self) -> PathBuf {
        self.dir
            .clone()
            .unwrap_or_else(|| openexplorer_gdrive::config_dir().join("plugins"))
    }

    pub fn has_pending_dir(&self) -> bool {
        self.pending_dir.is_some()
    }

    /// Sets a custom plugins directory to load during [`setup`](crate::setup) (used by scenes).
    pub fn set_dir(&mut self, dir: PathBuf) {
        self.pending_dir = Some(dir);
        self.pending_scene_plugin = None;
        self.pending_scene_state = None;
    }

    /// Configures a headless scene plugin directory, target plugin ID, and optional state file.
    pub fn set_scene(&mut self, dir: PathBuf, plugin_id: &'static str, state_path: Option<PathBuf>) {
        self.pending_dir = Some(dir);
        self.pending_scene_plugin = Some(plugin_id);
        self.pending_scene_state = state_path;
    }

    /// Returns the plugin ID requested by [`set_scene`](Self::set_scene), clearing the override.
    pub fn take_scene_plugin(&mut self) -> Option<&'static str> {
        self.pending_scene_plugin.take()
    }

    #[cfg(test)]
    pub(crate) fn set_state_path(&mut self, path: PathBuf) {
        if self.image_cache_root.is_none() {
            self.image_cache_root = path.parent().map(|p| p.join("plugins-images"));
        }
        self.state_path = Some(path);
    }

    /// Populates mock installed plugins for headless Opções scenes without touching disk or VMs.
    pub fn set_preview_plugins(&mut self, items: Vec<PreviewPlugin<'_>>) {
        self.pending_dir = None;
        self.state_path = None;
        self.image_cache_root = None;
        self.state = StoredPluginState::default();
        self.plugins = items
            .into_iter()
            .map(|item| {
                let declared = item.permissions.normalized();
                let granted = declared.effective_against(&item.granted.normalized());
                let defs: Vec<PluginSettingDef> = item
                    .settings
                    .iter()
                    .map(|(id, label, desc, secret)| PluginSettingDef {
                        id: (*id).to_string(),
                        label: (*label).to_string(),
                        description: (*desc).to_string(),
                        secret: *secret,
                    })
                    .collect();
                Plugin {
                    id: item.id.to_string(),
                    dir: PathBuf::new(),
                    script: None,
                    meta: Rc::new(RefCell::new(LoadedMeta {
                        name: item.name.to_string(),
                        version: item.version.map(str::to_string),
                        description: item.description.map(str::to_string),
                        permissions: declared.clone(),
                        settings: defs.clone(),
                        commands: Vec::new(),
                    })),
                    action_roots: Arc::new(Mutex::new(Vec::new())),
                    declared_perms: Arc::new(Mutex::new(declared)),
                    granted_perms: Arc::new(Mutex::new(granted)),
                    setting_defs: Arc::new(Mutex::new(defs)),
                    setting_values: Arc::new(Mutex::new(BTreeMap::new())),
                    alive: Arc::new(AtomicBool::new(true)),
                    cache_lock: Arc::new(Mutex::new(())),
                    remote_images: Arc::new(Mutex::new(RemoteImageCache::default())),
                    enabled: item.enabled,
                    static_error: item.error.map(str::to_string),
                }
            })
            .collect();
    }

    /// Starts plugins from `pending_dir` if set, otherwise `default_dir` + persisted state file.
    pub fn start_with_default(
        &mut self,
        default_dir: PathBuf,
        images: Rc<ImageCache>,
        waker: Waker,
        outbox: Option<Sender<crate::Msg>>,
    ) {
        let dir = if let Some(custom) = self.pending_dir.take() {
            self.state_path = self.pending_scene_state.take();
            self.image_cache_root = None;
            custom
        } else {
            self.state_path = Some(openexplorer_gdrive::config_dir().join("plugins-state.json"));
            self.image_cache_root = crate::cache::root().parent().map(|p| p.join("plugins-images"));
            default_dir
        };
        self.start(&dir, images, waker, outbox);
    }

    /// Loads every `<dir>/<id>/init.js` plugin and attaches `images`, `waker` and `outbox`.
    pub fn start(&mut self, dir: &Path, images: Rc<ImageCache>, waker: Waker, outbox: Option<Sender<crate::Msg>>) {
        self.dir = Some(dir.to_path_buf());
        self.images = Some(images);
        self.waker = Some(waker);
        self.outbox = outbox;
        self.state = self
            .state_path
            .as_deref()
            .map(StoredPluginState::load)
            .unwrap_or_default();
        self.scan_dir(dir);
    }

    /// Re-scans the configured plugins directory, preserving enabled/disabled state.
    pub fn reload(&mut self) {
        let dir = self.dir();
        self.scan_dir(&dir);
    }

    fn save_state(&self) {
        if let Some(path) = &self.state_path {
            self.state.save(path);
        }
    }

    fn scan_dir(&mut self, dir: &Path) {
        for p in &self.plugins {
            p.alive.store(false, Ordering::Release);
        }
        self.plugins.clear();
        self.input_edits.clear();
        self.input_sync.borrow_mut().snapshot.clear();
        self.input_sync.borrow_mut().last_js_value.clear();
        self.input_sync.borrow_mut().pending_resets.clear();
        *self.last_error.lock().unwrap_or_else(|e| e.into_inner()) = None;
        if !dir.is_dir() {
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        let mut subdirs: Vec<(String, PathBuf)> = rd
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                if !is_safe_plugin_folder_name(&name) {
                    return None;
                }
                let p = e.path();
                let Ok(meta) = std::fs::symlink_metadata(&p) else {
                    return None;
                };
                if !meta.file_type().is_symlink() && meta.is_dir() && p.join("init.js").is_file() {
                    Some((name, p))
                } else {
                    None
                }
            })
            .collect();
        subdirs.sort_by(|a, b| a.0.cmp(&b.0));

        let mut meta_changed = false;
        for (id, folder) in subdirs {
            let enabled = !self.state.disabled.contains(&id);
            let cached = self.state.meta.get(&id).cloned();
            let prev_cached_settings = cached.as_ref().map(|c| sanitize_setting_defs(c.settings.clone())).unwrap_or_default();
            let initial = match cached {
                Some(c) => LoadedMeta {
                    name: {
                        let n = clean_meta_str(&c.name, 128);
                        if n.is_empty() { id.clone() } else { n }
                    },
                    version: c.version.map(|v| clean_meta_str(&v, 64)).filter(|v| !v.is_empty()),
                    description: c.description.map(|d| clean_meta_str(&d, 512)).filter(|d| !d.is_empty()),
                    permissions: c.permissions.normalized(),
                    settings: prev_cached_settings.clone(),
                    commands: Vec::new(),
                },
                None => LoadedMeta {
                    name: id.clone(),
                    version: None,
                    description: None,
                    permissions: PluginPermissions::default(),
                    settings: Vec::new(),
                    commands: Vec::new(),
                },
            };
            let initial_perms = initial.permissions.clone();
            let initial_settings = initial.settings.clone();
            let granted_raw = self.state.granted.get(&id).cloned().unwrap_or_default().normalized();
            let declared_perms = Arc::new(Mutex::new(initial_perms.clone()));
            let granted_perms = Arc::new(Mutex::new(initial_perms.effective_against(&granted_raw)));
            let setting_defs = Arc::new(Mutex::new(initial_settings.clone()));
            let stored_plain = self.state.settings.get(&id).cloned().unwrap_or_default();
            let setting_values = Arc::new(Mutex::new(resolve_effective_settings(&id, &initial_settings, &stored_plain)));
            let alive = Arc::new(AtomicBool::new(enabled));
            let cache_lock = Arc::new(Mutex::new(()));
            let remote_images = Arc::new(Mutex::new(RemoteImageCache::default()));
            let meta_out = Rc::new(RefCell::new(initial));
            let action_roots = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
            let mut plugin = Plugin {
                id: id.clone(),
                dir: folder.clone(),
                script: None,
                meta: meta_out.clone(),
                action_roots,
                declared_perms,
                granted_perms: granted_perms.clone(),
                setting_defs,
                setting_values: setting_values.clone(),
                alive: alive.clone(),
                cache_lock,
                remote_images,
                enabled,
                static_error: None,
            };
            let (script, static_error) = if enabled {
                let hctx = self.host_ctx(&plugin, alive);
                match host::load_script(&folder, hctx) {
                    Ok(s) => {
                        let m = meta_out.borrow();
                        let fresh_perms = m.permissions.clone();
                        let fresh = CachedMeta {
                            name: m.name.clone(),
                            version: m.version.clone(),
                            description: m.description.clone(),
                            permissions: fresh_perms.clone(),
                            settings: m.settings.clone(),
                        };
                        let stale = self.state.meta.get(&id).is_none_or(|prev| {
                            prev.name != fresh.name
                                || prev.version != fresh.version
                                || prev.description != fresh.description
                                || prev.permissions != fresh.permissions
                                || prev.settings != fresh.settings
                        });
                        if stale {
                            self.state.meta.insert(id.clone(), fresh);
                            meta_changed = true;
                        }
                        if reconcile_settings_schema(
                            &id,
                            &prev_cached_settings,
                            &m.settings,
                            &mut self.state.settings,
                            &setting_values,
                        ) {
                            meta_changed = true;
                        }
                        let current_plain = self.state.settings.get(&id).cloned().unwrap_or_default();
                        *setting_values.lock().unwrap_or_else(|e| e.into_inner()) =
                            resolve_effective_settings(&id, &m.settings, &current_plain);
                        let trimmed = fresh_perms.effective_against(&granted_raw);
                        *granted_perms.lock().unwrap_or_else(|e| e.into_inner()) = trimmed.clone();
                        if trimmed != granted_raw {
                            if trimmed.is_empty() {
                                self.state.granted.remove(&id);
                            } else {
                                self.state.granted.insert(id.clone(), trimmed);
                            }
                            meta_changed = true;
                        }
                        (Some(s), None)
                    }
                    Err(err) => (None, Some(err)),
                }
            } else {
                (None, None)
            };
            plugin.script = script;
            plugin.static_error = static_error;
            self.plugins.push(plugin);
        }
        if meta_changed {
            self.save_state();
        }
    }

    fn storage_file(&self, id: &str) -> Option<PathBuf> {
        if !is_safe_plugin_folder_name(id) {
            return None;
        }
        let base = self.state_path.as_deref()?.parent()?;
        Some(base.join("plugins-storage").join(format!("{id}.json")))
    }

    fn image_cache_dir(&self, id: &str) -> Option<PathBuf> {
        if !is_safe_plugin_folder_name(id) {
            return None;
        }
        self.image_cache_root.as_ref().map(|root| root.join(id))
    }

    fn host_ctx(&self, plugin: &Plugin, alive: Arc<AtomicBool>) -> host::HostCtx {
        host::HostCtx {
            id: plugin.id.clone(),
            meta: plugin.meta.clone(),
            allowed_roots: self.allowed_roots.clone(),
            action_roots: plugin.action_roots.clone(),
            roots_gen: self.roots_gen.clone(),
            verify_ver: self.verify_ver.clone(),
            verified_images: self.verified_images.clone(),
            remote_images: plugin.remote_images.clone(),
            declared_perms: plugin.declared_perms.clone(),
            granted_perms: plugin.granted_perms.clone(),
            setting_defs: plugin.setting_defs.clone(),
            setting_values: plugin.setting_values.clone(),
            alive,
            cache_lock: plugin.cache_lock.clone(),
            pending_ops: self.pending_ops.clone(),
            pending_images: self.pending_images.clone(),
            images: self.images.clone(),
            waker: self.waker.clone(),
            outbox: self.outbox.clone(),
            storage_path: self.storage_file(&plugin.id),
            image_cache_dir: self.image_cache_dir(&plugin.id),
            last_error: self.last_error.clone(),
            input_sync: self.input_sync.clone(),
        }
    }

    /// Updates cached metadata for `id` so disabled plugins updated from the catalog immediately
    /// reflect their new version, description, and declared permissions before being re-enabled.
    #[cfg(test)]
    pub fn cache_catalog_meta(
        &mut self,
        id: &str,
        name: &str,
        version: &str,
        description: &str,
        permissions: PluginPermissions,
    ) {
        let settings = self
            .state
            .meta
            .get(id)
            .map(|c| c.settings.clone())
            .unwrap_or_default();
        self.state.meta.insert(
            id.to_string(),
            CachedMeta {
                name: name.to_string(),
                version: (!version.trim().is_empty()).then(|| version.to_string()),
                description: (!description.trim().is_empty()).then(|| description.to_string()),
                permissions: permissions.normalized(),
                settings,
            },
        );
        self.save_state();
    }

    /// Updates declared settings values for plugin `id` live (saving secrets to OS keyring).
    pub fn set_plugin_settings(&mut self, id: &str, values: BTreeMap<String, String>) -> Result<(), String> {
        let Some(pi) = self.index_of(id) else {
            return Err(t!("plugins.err_not_found").into());
        };
        let defs = self.plugins[pi].settings_defs();
        let mut validated = Vec::with_capacity(defs.len());
        for def in &defs {
            let trimmed = values
                .get(&def.id)
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            if trimmed.len() > MAX_SETTING_VAL_BYTES {
                return Err(tr!("plugins.err_setting_too_long", label = def.label.as_str()));
            }
            if trimmed.chars().any(char::is_control) {
                return Err(tr!("plugins.err_setting_control_chars", label = def.label.as_str()));
            }
            validated.push((def, trimmed));
        }

        let mut plain = BTreeMap::new();
        let mut effective = BTreeMap::new();
        for (def, trimmed) in validated {
            if def.secret {
                save_setting_secret(id, &def.id, &trimmed)?;
                if !trimmed.is_empty() {
                    effective.insert(def.id.clone(), trimmed);
                }
            } else if !trimmed.is_empty() {
                plain.insert(def.id.clone(), trimmed.clone());
                effective.insert(def.id.clone(), trimmed);
            }
        }
        if plain.is_empty() {
            self.state.settings.remove(id);
        } else {
            self.state.settings.insert(id.to_string(), plain);
        }
        *self.plugins[pi]
            .setting_values
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = effective;
        self.verify_ver.fetch_add(1, Ordering::Release);
        self.save_state();
        if let Some(w) = &self.waker {
            w();
        }
        Ok(())
    }

    /// Updates user-granted permissions for plugin `id` immediately without restarting its VM.
    pub fn set_permissions(&mut self, id: &str, approved: PluginPermissions) {
        let mut norm = approved.normalized();
        if let Some(pi) = self.index_of(id) {
            let declared = self.plugins[pi].declared_permissions();
            norm = declared.effective_against(&norm);
            *self.plugins[pi]
                .granted_perms
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = norm.clone();
            self.plugins[pi]
                .remote_images
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
        }
        if norm.is_empty() {
            self.state.granted.remove(id);
        } else {
            self.state.granted.insert(id.to_string(), norm);
        }
        self.verify_ver.fetch_add(1, Ordering::Release);
        self.save_state();
        if let Some(w) = &self.waker {
            w();
        }
    }

    /// Applies verified catalog metadata and approved permissions, reloads plugins from disk,
    /// trims grants against declared permissions, and persists plugin state in one pass.
    pub fn finish_catalog_install(
        &mut self,
        id: &str,
        name: &str,
        version: &str,
        description: &str,
        permissions: PluginPermissions,
        approved: Option<PluginPermissions>,
    ) {
        let existing_settings = self
            .state
            .meta
            .get(id)
            .map(|c| sanitize_setting_defs(c.settings.clone()))
            .unwrap_or_default();
        self.state.meta.insert(
            id.to_string(),
            CachedMeta {
                name: name.to_string(),
                version: (!version.trim().is_empty()).then(|| version.to_string()),
                description: (!description.trim().is_empty()).then(|| description.to_string()),
                permissions: permissions.normalized(),
                settings: existing_settings,
            },
        );
        if let Some(perms) = approved {
            let norm = perms.normalized();
            if norm.is_empty() {
                self.state.granted.remove(id);
            } else {
                self.state.granted.insert(id.to_string(), norm);
            }
        }
        self.reload();
        if let Some(pi) = self.index_of(id) {
            let declared = self.plugins[pi].declared_permissions();
            let current = self.plugins[pi].granted_permissions();
            let trimmed = declared.effective_against(&current);
            *self.plugins[pi]
                .granted_perms
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = trimmed.clone();
            if trimmed.is_empty() {
                self.state.granted.remove(id);
            } else {
                self.state.granted.insert(id.to_string(), trimmed);
            }
        }
        self.save_state();
    }

    /// Snapshots `(plugin_id, command_ids)` before a reload or uninstall so active/inactive pane
    /// views can be remapped accurately even when alphabetical indices shift.
    pub fn view_snapshot(&self) -> Vec<(String, Vec<String>)> {
        self.plugins
            .iter()
            .map(|p| {
                let cmds = p.commands().iter().map(|c| c.id.clone()).collect();
                (p.id.clone(), cmds)
            })
            .collect()
    }

    /// Resolves `(plugin_id, cmd_id)` to current `(pi, ci)` if that plugin exists and is enabled.
    pub fn find_command(&self, plugin_id: &str, cmd_id: &str) -> Option<(usize, usize)> {
        let pi = self.index_of(plugin_id)?;
        let plugin = &self.plugins[pi];
        if !plugin.enabled {
            return None;
        }
        let ci = plugin.commands().iter().position(|c| c.id == cmd_id)?;
        Some((pi, ci))
    }

    /// Enables or disables plugin `id`, tearing down or starting its JS VM and saving state.
    pub fn set_enabled(&mut self, id: &str, enabled: bool) -> Result<(), String> {
        let Some(pi) = self.index_of(id) else {
            return Err(t!("plugins.err_not_found").into());
        };
        if !enabled {
            self.state.disabled.insert(id.to_string());
            let plugin = &mut self.plugins[pi];
            plugin.enabled = false;
            plugin.alive.store(false, Ordering::Release);
            plugin.script = None;
            plugin.static_error = None;
            plugin.action_roots.lock().unwrap_or_else(|e| e.into_inner()).clear();
            plugin.remote_images.lock().unwrap_or_else(|e| e.into_inner()).clear();
            let cached = {
                let mut m = plugin.meta.borrow_mut();
                m.commands.clear();
                CachedMeta {
                    name: m.name.clone(),
                    version: m.version.clone(),
                    description: m.description.clone(),
                    permissions: m.permissions.clone(),
                    settings: m.settings.clone(),
                }
            };
            self.state.meta.insert(id.to_string(), cached);
            self.clear_plugin_inputs(id);
            self.verify_ver.fetch_add(1, Ordering::Release);
            self.save_state();
            return Ok(());
        }

        let dir = self.plugins[pi].dir.clone();
        if !dir.is_dir() {
            return Err(t!("plugins.err_folder_missing").into());
        }
        self.state.disabled.remove(id);
        self.plugins[pi].script = None;
        self.plugins[pi].alive.store(false, Ordering::Release);
        self.plugins[pi].action_roots.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.plugins[pi].remote_images.lock().unwrap_or_else(|e| e.into_inner()).clear();
        let meta_rc = self.plugins[pi].meta.clone();
        let dec_rc = self.plugins[pi].declared_perms.clone();
        let gr_rc = self.plugins[pi].granted_perms.clone();
        let sdefs_rc = self.plugins[pi].setting_defs.clone();
        let svals_rc = self.plugins[pi].setting_values.clone();
        let prev_dec = dec_rc.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let prev_gr = gr_rc.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let prev_defs = sdefs_rc.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let prev_cached_settings = sanitize_setting_defs(
            self.state
                .meta
                .get(id)
                .map(|c| c.settings.clone())
                .unwrap_or_default(),
        );
        *dec_rc.lock().unwrap_or_else(|e| e.into_inner()) = PluginPermissions::default();
        *gr_rc.lock().unwrap_or_else(|e| e.into_inner()) = PluginPermissions::default();
        *sdefs_rc.lock().unwrap_or_else(|e| e.into_inner()) = prev_cached_settings.clone();
        let granted_raw = self.state.granted.get(id).cloned().unwrap_or_default().normalized();
        let fresh_alive = Arc::new(AtomicBool::new(true));
        let hctx = self.host_ctx(&self.plugins[pi], fresh_alive.clone());
        let (script, static_error) = match host::load_script(&dir, hctx) {
            Ok(s) => {
                let m = meta_rc.borrow();
                let _ = reconcile_settings_schema(
                    id,
                    &prev_cached_settings,
                    &m.settings,
                    &mut self.state.settings,
                    &svals_rc,
                );
                let current_plain = self.state.settings.get(id).cloned().unwrap_or_default();
                let effective_vals = resolve_effective_settings(id, &m.settings, &current_plain);
                *svals_rc.lock().unwrap_or_else(|e| e.into_inner()) = effective_vals;
                let trimmed = m.permissions.effective_against(&granted_raw);
                *gr_rc.lock().unwrap_or_else(|e| e.into_inner()) = trimmed.clone();
                if trimmed != granted_raw {
                    if trimmed.is_empty() {
                        self.state.granted.remove(id);
                    } else {
                        self.state.granted.insert(id.to_string(), trimmed);
                    }
                }
                self.state.meta.insert(
                    id.to_string(),
                    CachedMeta {
                        name: m.name.clone(),
                        version: m.version.clone(),
                        description: m.description.clone(),
                        permissions: m.permissions.clone(),
                        settings: m.settings.clone(),
                    },
                );
                (Some(s), None)
            }
            Err(err) => {
                fresh_alive.store(false, Ordering::Release);
                *dec_rc.lock().unwrap_or_else(|e| e.into_inner()) = prev_dec;
                *gr_rc.lock().unwrap_or_else(|e| e.into_inner()) = prev_gr;
                *sdefs_rc.lock().unwrap_or_else(|e| e.into_inner()) = prev_defs;
                (None, Some(err))
            }
        };
        let plugin = &mut self.plugins[pi];
        plugin.alive = fresh_alive;
        plugin.enabled = true;
        plugin.script = script;
        plugin.static_error = static_error;
        self.verify_ver.fetch_add(1, Ordering::Release);
        self.save_state();
        Ok(())
    }

    /// Removes plugin `id` from disk (refusing symlinks) and unloads its VM.
    pub fn uninstall(&mut self, id: &str) -> Result<String, String> {
        if !is_safe_plugin_folder_name(id) {
            return Err(t!("plugins.err_invalid_id").into());
        }
        let dir = self.dir();
        if let Ok(meta) = std::fs::symlink_metadata(&dir)
            && (meta.file_type().is_symlink() || !meta.is_dir())
        {
            return Err(t!("plugins.err_dir_not_dir").into());
        }
        let target = dir.join(id);
        if let Ok(meta) = std::fs::symlink_metadata(&target) {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(t!("plugins.err_remove_symlink").into());
            }
            std::fs::remove_dir_all(&target).map_err(|e| e.to_string())?;
        }
        let name = self
            .index_of(id)
            .map(|pi| self.plugins[pi].name().to_string())
            .unwrap_or_else(|| id.to_string());
        let cache_lock_arc = if let Some(pi) = self.index_of(id) {
            let plugin = &self.plugins[pi];
            plugin.alive.store(false, Ordering::Release);
            plugin.remote_images.lock().unwrap_or_else(|e| e.into_inner()).clear();
            for def in plugin.settings_defs() {
                if def.secret {
                    let _ = save_setting_secret(id, &def.id, "");
                }
            }
            Some(plugin.cache_lock.clone())
        } else {
            None
        };
        self.plugins.retain(|p| p.id != id);
        self.state.disabled.remove(id);
        self.state.meta.remove(id);
        self.state.granted.remove(id);
        self.state.settings.remove(id);
        self.state.folder_views.retain(|_, (pid, _)| pid != id);
        self.state.remote_destinations.remove(id);
        self.clear_plugin_inputs(id);
        if let Some(sf) = self.storage_file(id) {
            let _ = std::fs::remove_file(sf);
        }
        let _cache_guard = cache_lock_arc
            .as_ref()
            .map(|l| l.lock().unwrap_or_else(|e| e.into_inner()));
        if let Some(ic_dir) = self.image_cache_dir(id)
            && let Ok(meta) = std::fs::symlink_metadata(&ic_dir)
            && !meta.file_type().is_symlink()
            && meta.is_dir()
        {
            let _ = std::fs::remove_dir_all(ic_dir);
        }
        self.verify_ver.fetch_add(1, Ordering::Release);
        self.save_state();
        Ok(name)
    }

    /// Saves or clears the custom plugin view assigned to local folder `dir` across sessions.
    pub fn remember_folder_view(&mut self, dir: &Path, view: Option<(&str, &str)>) {
        let Some(key) = folder_view_key(dir) else {
            return;
        };
        match view {
            Some((plugin_id, cmd_id)) => {
                if self
                    .state
                    .folder_views
                    .get(&key)
                    .is_some_and(|(p, c)| p == plugin_id && c == cmd_id)
                {
                    return;
                }
                while !self.state.folder_views.contains_key(&key)
                    && self.state.folder_views.len() >= MAX_SAVED_FOLDER_VIEWS
                {
                    self.state.folder_views.pop_first();
                }
                self.state
                    .folder_views
                    .insert(key, (plugin_id.to_string(), cmd_id.to_string()));
                self.save_state();
            }
            None => {
                if self.state.folder_views.remove(&key).is_some() {
                    self.save_state();
                }
            }
        }
    }

    /// Resolves `(pi, ci)` if local folder `dir` has a saved custom plugin view that is enabled.
    pub fn saved_folder_view(&self, dir: &Path) -> Option<(usize, usize)> {
        let key = folder_view_key(dir)?;
        let (pid, cid) = self.state.folder_views.get(&key)?;
        let (pi, ci) = self.find_command(pid, cid)?;
        self.plugins[pi]
            .commands()
            .get(ci)
            .is_some_and(|c| c.view.is_some())
            .then_some((pi, ci))
    }

    /// Restores any saved custom plugin view for `pane` when its current location is a marked local folder.
    pub fn apply_saved_view(&self, pane: &mut crate::model::Pane) {
        if pane.plugin_view.is_none()
            && let Location::Local(ref dir) = pane.loc
            && let Some((pi, ci)) = self.saved_folder_view(dir)
        {
            pane.plugin_view = Some((pi, ci, pane.moves));
        }
    }

    /// Restores saved custom plugin views across all non-picker active panes and stashed tabs.
    pub fn apply_saved_views(&self, panes: &mut [crate::model::Pane], tabs: &mut [crate::tabs::PaneTabs]) {
        for (p, pane) in panes.iter_mut().enumerate() {
            if p != crate::layout::PICKER_PANE {
                self.apply_saved_view(pane);
            }
        }
        for (p, tab) in tabs.iter_mut().enumerate() {
            if p == crate::layout::PICKER_PANE {
                continue;
            }
            for pane in tab.items.iter_mut().filter_map(|slot| slot.pane.as_mut()) {
                self.apply_saved_view(pane);
            }
        }
    }

    /// Synchronizes every non-picker pane and stashed tab currently open at `dir` with the saved
    /// custom plugin view for that folder (after toggling it on/off or leaving via `set_view_mode`).
    pub fn sync_folder_view(&self, dir: &Path, panes: &mut [crate::model::Pane], tabs: &mut [crate::tabs::PaneTabs]) {
        let Some(target_key) = folder_view_key(dir) else {
            return;
        };
        let saved = self.saved_folder_view(dir);
        let pane_iter = panes
            .iter_mut()
            .enumerate()
            .chain(tabs.iter_mut().enumerate().flat_map(|(p, t)| {
                t.items
                    .iter_mut()
                    .filter_map(move |slot| slot.pane.as_mut().map(|pane| (p, pane)))
            }));
        for (p, pane) in pane_iter {
            if p == crate::layout::PICKER_PANE {
                continue;
            }
            if let Location::Local(ref pdir) = pane.loc
                && folder_view_key(pdir).as_deref() == Some(target_key.as_str())
            {
                pane.plugin_view = saved.map(|(pi, ci)| (pi, ci, pane.moves));
            }
        }
    }

    /// Moves saved custom plugin views at or under `from` to `to` after a local folder rename or move.
    pub fn remap_folder_views(&mut self, from: &Path, to: &Path) {
        let (Some(from_clean), Some(to_clean)) = (normalize_lexical(from), normalize_lexical(to)) else {
            return;
        };
        if !from_clean.is_absolute() || !to_clean.is_absolute() {
            return;
        }
        let n_from = from_clean.components().count();
        let old = std::mem::take(&mut self.state.folder_views);
        let mut next = BTreeMap::new();
        let mut changed = false;
        for (key, val) in old {
            let Some(cand) = normalize_lexical(Path::new(&key)).filter(|p| p.is_absolute()) else {
                changed = true;
                continue;
            };
            if is_within_root(&cand, &from_clean) {
                let mut remapped = to_clean.clone();
                for comp in cand.components().skip(n_from) {
                    remapped.push(comp.as_os_str());
                }
                match folder_view_key(&remapped) {
                    Some(new_key) => {
                        if new_key != key {
                            changed = true;
                        }
                        next.insert(new_key, val);
                    }
                    None => changed = true,
                }
            } else {
                next.entry(key).or_insert(val);
            }
        }
        self.state.folder_views = next;
        if changed {
            self.save_state();
        }
    }

    /// Drops saved custom plugin views at or under local `dir` after the folder is deleted or trashed.
    pub fn remove_folder_views_under(&mut self, dir: &Path) {
        let Some(root_clean) = normalize_lexical(dir).filter(|p| p.is_absolute()) else {
            return;
        };
        let before = self.state.folder_views.len();
        self.state.folder_views.retain(|key, _| {
            normalize_lexical(Path::new(key))
                .filter(|p| p.is_absolute())
                .is_some_and(|cand| !is_within_root(&cand, &root_clean))
        });
        if self.state.folder_views.len() != before {
            self.save_state();
        }
    }

    /// Reconciles `pane.plugin_view` on active panes and inactive tabs, remapping `(pi, ci)` across
    /// alphabetical shifts when `prev` is supplied and clearing views whose command stopped existing.
    pub fn reconcile_views(
        &self,
        prev: Option<&[(String, Vec<String>)]>,
        panes: &mut [crate::model::Pane],
        tabs: &mut [crate::tabs::PaneTabs],
    ) {
        let pane_iter = panes
            .iter_mut()
            .enumerate()
            .chain(tabs.iter_mut().enumerate().flat_map(|(p, t)| {
                t.items
                    .iter_mut()
                    .filter_map(move |slot| slot.pane.as_mut().map(|pane| (p, pane)))
            }));
        for (p, pane) in pane_iter {
            if p == crate::layout::PICKER_PANE {
                pane.plugin_view = None;
                continue;
            }
            if let Some((pi, ci, moves)) = pane.plugin_view {
                let next = if moves != pane.moves {
                    None
                } else {
                    match prev {
                        Some(snap) => snap.get(pi).and_then(|(pid, cmds)| {
                            let cid = cmds.get(ci)?;
                            let (new_pi, new_ci) = self.find_command(pid, cid)?;
                            let valid = self.plugins[new_pi]
                                .commands()
                                .get(new_ci)
                                .is_some_and(|c| c.view.is_some());
                            valid.then_some((new_pi, new_ci, moves))
                        }),
                        None => self
                            .plugins
                            .get(pi)
                            .is_some_and(|pl| pl.enabled && pl.commands().get(ci).is_some_and(|c| c.view.is_some()))
                            .then_some((pi, ci, moves)),
                    }
                };
                pane.plugin_view = next;
            }
            if pane.plugin_view.is_none() {
                self.apply_saved_view(pane);
            }
        }
    }

    /// Clears `pane.plugin_view` on any pane whose active plugin command was disabled or removed.
    #[cfg(test)]
    pub fn reconcile_pane_views(&self, panes: &mut [crate::model::Pane]) {
        self.reconcile_views(None, panes, &mut []);
    }

    /// Returns the latest unhandled async runtime error reported by any plugin script, if any.
    pub fn take_error(&self) -> Option<String> {
        self.last_error.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    /// Whether plugin `id` currently exists and is enabled.
    pub fn is_plugin_enabled(&self, id: &str) -> bool {
        self.index_of(id).is_some_and(|pi| self.plugins[pi].enabled)
    }

    /// Whether plugin `id` is currently enabled and holds effective `openFiles` permission.
    pub fn plugin_allows_open(&self, id: &str) -> bool {
        self.index_of(id).is_some_and(|pi| {
            let p = &self.plugins[pi];
            p.enabled && effective_perms(&p.declared_perms, &p.granted_perms).open_files
        })
    }

    /// Whether plugin `id` is currently enabled and holds effective `writeRemote` permission.
    pub fn plugin_allows_write_remote(&self, id: &str) -> bool {
        self.index_of(id).is_some_and(|pi| {
            let p = &self.plugins[pi];
            p.enabled && effective_perms(&p.declared_perms, &p.granted_perms).write_remote
        })
    }

    /// Registers a `SyncLocation::Drive` chosen by the user for `plugin_id` and returns an opaque
    /// host-side token. Reuses the existing token if the exact destination is already stored.
    pub(crate) fn register_drive_destination(
        &mut self,
        plugin_id: &str,
        loc: crate::sync::SyncLocation,
    ) -> Option<String> {
        if !is_safe_plugin_folder_name(plugin_id) || !matches!(loc, crate::sync::SyncLocation::Drive { .. }) {
            return None;
        }
        let map = self
            .state
            .remote_destinations
            .entry(plugin_id.to_string())
            .or_default();
        if let Some((tok, _)) = map.iter().find(|(_, existing)| *existing == &loc) {
            return Some(tok.clone());
        }
        while map.len() >= remote::MAX_DESTINATIONS_PER_PLUGIN {
            let oldest = map
                .keys()
                .min_by_key(|k| remote::parse_dest_token_seq(k).unwrap_or(u64::MAX))
                .cloned();
            let Some(oldest) = oldest else { break };
            map.remove(&oldest);
        }
        self.state.next_dest_seq = self.state.next_dest_seq.saturating_add(1);
        let token = format!("dest-{}", self.state.next_dest_seq);
        map.insert(token.clone(), loc);
        self.save_state();
        Some(token)
    }

    /// Resolves an opaque destination token previously issued to `plugin_id`.
    pub(crate) fn resolve_drive_destination(
        &self,
        plugin_id: &str,
        token: &str,
    ) -> Option<crate::sync::SyncLocation> {
        if !remote::is_valid_dest_token(token) {
            return None;
        }
        match self.state.remote_destinations.get(plugin_id)?.get(token)? {
            loc @ crate::sync::SyncLocation::Drive { .. } => Some(loc.clone()),
            _ => None,
        }
    }

    /// Clears `ui.input` edits and sync state belonging to `plugin_id`.
    fn clear_plugin_inputs(&mut self, plugin_id: &str) {
        let prefix = remote::input_prefix(plugin_id);
        self.input_edits.retain(|k, _| !k.starts_with(&prefix));
        self.input_sync.borrow_mut().clear_prefix(&prefix);
    }

    /// Prepares `input_edits` for editing key `full_key` inside `plugin_id`, applying any queued
    /// programmatic reset and enforcing the per-plugin input cap.
    pub(crate) fn input_edit_mut(&mut self, plugin_id: &str, full_key: &str) -> Option<&mut rune::TextEdit> {
        let prefix = remote::input_prefix(plugin_id);
        if !full_key.starts_with(&prefix)
            || !self.index_of(plugin_id).is_some_and(|i| self.plugins[i].enabled)
        {
            return None;
        }
        {
            let mut sync = self.input_sync.borrow_mut();
            sync.apply_reset_for(full_key, &mut self.input_edits);
        }
        if !self.input_edits.contains_key(full_key) {
            let count = self.input_edits.keys().filter(|k| k.starts_with(&prefix)).count();
            if count >= remote::MAX_PLUGIN_INPUTS_PER_PLUGIN {
                return None;
            }
            let init = self
                .input_sync
                .borrow()
                .last_js_value
                .get(full_key)
                .cloned()
                .unwrap_or_default();
            self.input_edits.insert(full_key.to_string(), rune::TextEdit::new(init));
        }
        self.input_edits.get_mut(full_key)
    }

    /// Records the latest user-edited value for `full_key` so subsequent renders won't overwrite it.
    pub(crate) fn record_input_value(&mut self, full_key: &str) -> String {
        self.input_sync
            .borrow_mut()
            .apply_reset_for(full_key, &mut self.input_edits);
        let Some(ed) = self.input_edits.get_mut(full_key) else {
            self.verify_ver.fetch_add(1, Ordering::Release);
            return String::new();
        };
        if ed.text.len() > remote::MAX_INPUT_TEXT_BYTES {
            let clamped = remote::clamp_input_text(&ed.text);
            *ed = rune::TextEdit::new(clamped);
        }
        let val = ed.text.clone();
        self.input_sync
            .borrow_mut()
            .last_js_value
            .insert(full_key.to_string(), val.clone());
        self.verify_ver.fetch_add(1, Ordering::Release);
        val
    }

    /// Bumps the plugin render version counter (used by `ui.input` callbacks).
    pub(crate) fn bump_verify_ver(&self) {
        self.verify_ver.fetch_add(1, Ordering::Release);
    }

    /// Collects permitted roots for a specific plugin (`allowed_roots` + its own `action_roots`).
    pub fn roots_for_plugin(&self, id: &str) -> Vec<PathBuf> {
        let mut roots = self.allowed_roots.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(pi) = self.index_of(id) {
            let ars = self.plugins[pi].action_roots.lock().unwrap_or_else(|e| e.into_inner());
            for ar in ars.iter() {
                if !roots.iter().any(|r| r == ar) {
                    roots.push(ar.clone());
                }
            }
        }
        roots
    }

    /// Dispatches a `Ctrl+wheel` or pinch zoom delta to `onZoom(delta)` on plugin `pi`, command `ci`.
    pub fn dispatch_zoom(&self, pi: usize, ci: usize, delta: f64) -> bool {
        if !delta.is_finite() || delta == 0.0 {
            return false;
        }
        let Some(plugin) = self.plugins.get(pi) else {
            return false;
        };
        if !plugin.enabled {
            return false;
        }
        let Some(script) = &plugin.script else {
            return false;
        };
        if script.error().is_some() {
            return false;
        }
        let on_zoom = {
            let meta = plugin.meta.borrow();
            meta.commands.get(ci).and_then(|c| c.on_zoom.clone())
        };
        let Some(on_zoom) = on_zoom else {
            return false;
        };
        if let Err(err) = script.eval_fn(&on_zoom, &[Data::Number(delta)]) {
            openexplorer_gdrive::log(&format!("plugin {}: onZoom error: {err}", plugin.id));
        }
        self.verify_ver.fetch_add(1, Ordering::Release);
        true
    }

    /// Collects all currently permitted roots (active views + active open command folders).
    pub fn current_roots(&self) -> Vec<PathBuf> {
        let mut roots = self.allowed_roots.lock().unwrap_or_else(|e| e.into_inner()).clone();
        for plugin in &self.plugins {
            let ars = plugin.action_roots.lock().unwrap_or_else(|e| e.into_inner());
            for ar in ars.iter() {
                if !roots.iter().any(|r| r == ar) {
                    roots.push(ar.clone());
                }
            }
        }
        roots
    }

    /// Re-validates a previously queued `MovePrompt` right before starting `local_transfer`
    /// so TOCTOU swaps or closed-folder moves cannot bypass symlink or root confinement.
    pub fn revalidate_move(&self, sources: &[PathBuf], dst: &Path) -> Result<Vec<PathBuf>, String> {
        let roots = self.current_roots();
        let clean_to = normalize_lexical(dst)
            .ok_or_else(|| "path traversal (`..`) is not allowed".to_string())?;
        let to_meta = std::fs::symlink_metadata(&clean_to).map_err(|e| e.to_string())?;
        if to_meta.file_type().is_symlink() || !to_meta.is_dir() {
            return Err("destination folder is no longer valid".into());
        }
        let canon_to = check_confined_no_symlinks(&clean_to, &roots)?;
        let mut live_sources = Vec::with_capacity(sources.len());
        let mut seen = HashSet::new();
        for src in sources {
            let Some(clean_src) = normalize_lexical(src) else {
                continue;
            };
            let Ok(meta) = std::fs::symlink_metadata(&clean_src) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.is_file() {
                continue;
            }
            let Ok(canon_src) = check_confined_no_symlinks(&clean_src, &roots) else {
                continue;
            };
            let Some(parent) = clean_src.parent() else {
                continue;
            };
            let Ok(canon_parent) = check_confined_no_symlinks(parent, &roots) else {
                continue;
            };
            if canon_parent != canon_to && seen.insert(canon_src) {
                live_sources.push(clean_src);
            }
        }
        Ok(live_sources)
    }

    /// Updates the allowed filesystem roots to `roots` for custom views, clearing any plugin's
    /// temporary action roots whose folders are no longer open in a local Explore pane.
    pub fn has_plugins(&self) -> bool {
        !self.plugins.is_empty()
    }

    pub fn sync_roots(&self, roots: &[&Path], open_local_roots: &[&Path]) {
        if self.plugins.is_empty() {
            let mut cur = self.allowed_roots.lock().unwrap_or_else(|e| e.into_inner());
            if cur.is_empty() {
                return;
            }
            cur.clear();
            drop(cur);
            self.roots_gen.fetch_add(1, Ordering::Release);
            self.verified_images.lock().unwrap_or_else(|e| e.into_inner()).clear();
            self.pending_images.borrow_mut().clear();
            return;
        }
        for plugin in &self.plugins {
            let mut ars = plugin.action_roots.lock().unwrap_or_else(|e| e.into_inner());
            ars.retain(|dir| open_local_roots.contains(&dir.as_path()));
        }
        let mut cur = self.allowed_roots.lock().unwrap_or_else(|e| e.into_inner());
        if cur.len() == roots.len() && cur.iter().zip(roots).all(|(a, b)| a.as_path() == *b) {
            return;
        }
        cur.clear();
        cur.extend(roots.iter().map(|p| p.to_path_buf()));
        drop(cur);
        self.roots_gen.fetch_add(1, Ordering::Release);
        self.verified_images.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.pending_images.borrow_mut().clear();
    }

    /// Runs plugin `pi`, command `ci`'s action function `run(folder, selection)` on local `folder`.
    pub fn run_command(
        &self,
        pi: usize,
        ci: usize,
        folder: &Path,
        selection: &[PathBuf],
        tx: Option<&mut Tx>,
    ) -> Result<(), String> {
        let Some(plugin) = self.plugins.get(pi) else {
            return Err("plugin not found".into());
        };
        if !plugin.enabled {
            return Err("plugin is disabled".into());
        }
        let Some(script) = &plugin.script else {
            return Err("plugin failed to start".into());
        };
        let run_fn = {
            let meta = plugin.meta.borrow();
            meta.commands.get(ci).and_then(|c| c.run.clone())
        };
        let Some(run_fn) = run_fn else {
            return Err("plugin command has no run handler".into());
        };
        let folder_buf = folder.to_path_buf();
        let added = {
            let mut ars = plugin.action_roots.lock().unwrap_or_else(|e| e.into_inner());
            if !ars.iter().any(|r| r == &folder_buf) {
                ars.push(folder_buf.clone());
                true
            } else {
                false
            }
        };
        let sel_list = Data::List(
            selection
                .iter()
                .map(|p| Data::String(p.to_string_lossy().into_owned()))
                .collect(),
        );
        let res = script
            .spawn_fn(
                &run_fn,
                &[Data::String(folder.to_string_lossy().into_owned()), sel_list],
                tx,
            )
            .map_err(|e| e.message);
        if res.is_err() && added {
            plugin
                .action_roots
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|r| r != &folder_buf);
        }
        res
    }

    /// Advances plugin timers and async host completions; returns `true` when any script changed.
    pub fn poll(&mut self, now: f64, tx: &mut Tx) -> bool {
        self.input_sync.borrow_mut().flush_resets(&mut self.input_edits);
        self.pending_images.borrow_mut().retain(|img| !img.is_ready());
        let cur_verify = self.verify_ver.load(Ordering::Acquire);
        let mut changed = cur_verify != self.polled_verify_ver;
        self.polled_verify_ver = cur_verify;
        for plugin in &self.plugins {
            if plugin.enabled
                && let Some(script) = &plugin.script
            {
                changed |= script.poll(now, tx);
            }
        }
        changed
    }

    /// Whether background `@openexplorer` work and requested cover decodes have settled (for `--settle`).
    pub fn settled(&self) -> bool {
        if self.pending_ops.load(Ordering::Acquire) > 0 {
            return false;
        }
        if self.rendered_verify_ver.get() != self.verify_ver.load(Ordering::Acquire) {
            return false;
        }
        let mut imgs = self.pending_images.borrow_mut();
        imgs.retain(|img| !img.is_ready());
        imgs.is_empty()
    }

    /// Renders plugin `pi`, command `ci`'s custom view for local `folder` in pane `p`.
    pub fn render_pane_view(&self, p: usize, pi: usize, ci: usize, folder: &Path, listing_ver: u64, dark: bool) -> El {
        let Some(plugin) = self.plugins.get(pi) else {
            return el().w_full().grow(1.0);
        };
        if !plugin.enabled {
            return el().w_full().grow(1.0);
        }
        let Some(script) = &plugin.script else {
            return el().w_full().grow(1.0);
        };
        let cur_verify = self.verify_ver.load(Ordering::Acquire);
        self.rendered_verify_ver.set(cur_verify);
        if let Some(err) = script.error() {
            return wrap_pane_el(p, false, script.error_card::<State>(&err, dark));
        }
        let (view_fn, has_zoom) = {
            let meta = plugin.meta.borrow();
            match meta.commands.get(ci) {
                Some(c) => (c.view.clone(), c.on_zoom.is_some()),
                None => (None, false),
            }
        };
        let Some(view_fn) = view_fn else {
            return el().w_full().grow(1.0);
        };
        let ver = mix_version(
            script.version(),
            folder,
            ci,
            listing_ver,
            cur_verify,
        );
        let id = format!("pane-{p}-{ci}");
        let args = [
            Data::String(folder.to_string_lossy().into_owned()),
            Data::Integer(i64::try_from(listing_ver).unwrap_or(i64::MAX)),
        ];
        {
            let prefix = remote::input_prefix(&plugin.id);
            let mut sync = self.input_sync.borrow_mut();
            sync.snapshot.retain(|k, _| !k.starts_with(&prefix));
            for (k, v) in &self.input_edits {
                if k.starts_with(&prefix) {
                    sync.snapshot.insert(k.clone(), v.clone());
                }
            }
        }
        match script.render_fn::<State>(&id, ver, dark, &view_fn, &args) {
            Ok(Some(rendered)) => wrap_pane_el(p, has_zoom, rendered),
            Ok(None) => el().w_full().grow(1.0),
            Err(err) => wrap_pane_el(p, false, script.error_card::<State>(&err, dark)),
        }
    }
}

pub(crate) struct PendingGuard(Arc<AtomicUsize>);

impl PendingGuard {
    fn new(counter: &Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::Release);
        PendingGuard(counter.clone())
    }
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

fn wrap_pane_el(p: usize, has_zoom: bool, child: El) -> El {
    let mut box_el = el().key(format!("plugin-pane-{p}")).w_full().grow(1.0).min_h(0.0);
    if has_zoom {
        box_el = box_el
            .on_wheel(move |s: &mut State, e: rune::WheelEvent, _tx: &mut Tx| {
                if !(e.mods.ctrl || e.mods.cmd) {
                    return false;
                }
                let delta = if e.dy > 0.0 {
                    1.0
                } else if e.dy < 0.0 {
                    -1.0
                } else {
                    return true;
                };
                if let Some((pi, ci, _)) = s.panes[p].plugin_view {
                    let _ = s.plugins.dispatch_zoom(pi, ci, delta);
                }
                true
            })
            .on_magnify(move |s: &mut State, e: rune::MagnifyEvent, _tx: &mut Tx| {
                if !e.delta.is_finite() || e.delta.abs() < 0.001 {
                    return false;
                }
                let step = (f64::from(e.delta) * 4.0).clamp(-2.0, 2.0);
                if let Some((pi, ci, _)) = s.panes[p].plugin_view {
                    let _ = s.plugins.dispatch_zoom(pi, ci, step);
                }
                true
            });
    }
    box_el.child(child)
}

fn mix_version(script_ver: u64, folder: &Path, cmd_idx: usize, listing_ver: u64, verify_ver: u64) -> u64 {
    let mut h = DefaultHasher::new();
    folder.hash(&mut h);
    cmd_idx.hash(&mut h);
    listing_ver.hash(&mut h);
    verify_ver.hash(&mut h);
    script_ver ^ h.finish().rotate_left(17)
}

/// Target point size passed to `ImageCache::file_scaled`, quantized into tiers so smooth
/// Ctrl+scroll resizing decodes at high enough detail without flooding the cache per pixel step.
pub(crate) fn scaled_cover_pt(w: f32, h: f32) -> f32 {
    let side = w.max(h);
    if !side.is_finite() || side <= 1.0 {
        return 1.0;
    }
    if side <= 128.0 {
        128.0
    } else if side <= 192.0 {
        192.0
    } else if side <= 288.0 {
        288.0
    } else if side <= 432.0 {
        432.0
    } else {
        ((side / 128.0).ceil() * 128.0).clamp(1.0, 2048.0)
    }
}

fn resolve_effective_settings(
    plugin_id: &str,
    defs: &[PluginSettingDef],
    plain: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for def in defs {
        let val = if def.secret {
            load_setting_secret(plugin_id, &def.id)
        } else {
            plain.get(&def.id).map(|s| s.trim().to_string()).unwrap_or_default()
        };
        if !val.is_empty() {
            out.insert(def.id.clone(), val);
        }
    }
    out
}

fn reconcile_settings_schema(
    plugin_id: &str,
    prev_defs: &[PluginSettingDef],
    next_defs: &[PluginSettingDef],
    state_settings: &mut HashMap<String, BTreeMap<String, String>>,
    setting_values: &Arc<Mutex<BTreeMap<String, String>>>,
) -> bool {
    let mut changed = false;
    let next_by_id: HashMap<&str, &PluginSettingDef> = next_defs.iter().map(|d| (d.id.as_str(), d)).collect();
    for old in prev_defs {
        let keep_secret = next_by_id.get(old.id.as_str()).is_some_and(|n| n.secret);
        if old.secret && !keep_secret {
            let _ = save_setting_secret(plugin_id, &old.id, "");
        }
    }
    if let Some(plain) = state_settings.get_mut(plugin_id) {
        let before = plain.len();
        plain.retain(|k, _| next_by_id.get(k.as_str()).is_some_and(|n| !n.secret));
        if plain.len() != before {
            changed = true;
        }
        if plain.is_empty() {
            state_settings.remove(plugin_id);
        }
    }
    let mut vals = setting_values.lock().unwrap_or_else(|e| e.into_inner());
    vals.retain(|k, _| next_by_id.contains_key(k.as_str()));
    changed
}
