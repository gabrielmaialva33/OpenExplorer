//! Secondary window lifecycle (`AuxWindow`), turn swapping, startup state init, and window builders.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::channel;

use openexplorer_gdrive::store;
use openexplorer_i18n::{t, tr};
use rune::{AppSpec, Key, KeyEvent, Mods, Tx, Waker};

use crate::layout::{MAX_PANES, PICKER_PANE};
use crate::model::{Location, MockDrive, Pane};
use crate::{
    AUTOSTARTED, MainTab, Msg, STARTUP_UPDATE_NOTICE, State, actions, adapt_shown, background,
    batch_rename, bring_into_view, cache, compare, fail, history, in_scene, lasso, layout, layouts,
    model, mounts, open_panes_on, places, preview, refresh_with_scroll,
    rule_editor, rules_meta, scenes, servers, settings, shell_new, switch, sync,
    sync_plugin_roots, sync_ui, sysicons, tabs, tasks_os, tasks_ui, telegram, tips, tray_memory,
    tree, tree_bookmarks, ui, updater, work,
};
use crate::pane::ensure_all_quotas;
#[cfg(windows)]
use crate::{preview_office, win_preview};

pub(crate) fn new_rules_sortable() -> rune_kit::SortableState {
    rune_kit::SortableState::new().cancel_outside_bounds_x(48.0)
}

/// Shared lifecycle and font/wheel sync state for each independent secondary window
/// (`add-account`, `batch-rename`, `rule-editor`, `sync-picker`).
#[derive(Default)]
pub(crate) struct AuxWindow {
    pub(crate) win: Option<rune::AppHandle<State>>,
    pub(crate) closes: u32,
    pub(crate) place_on_open: bool,
    synced_font: Option<settings::TextFont>,
    synced_render: Option<settings::TextRender>,
    synced_wheel: Option<settings::WheelScroll>,
}

impl AuxWindow {
    pub(crate) fn open(&mut self, shown: &mut bool, dirty: &mut bool, place: bool) {
        *dirty = true;
        if let Some(w) = &self.win {
            if place && !*shown {
                self.place_on_open = true;
            }
            *shown = true;
            w.open();
            w.wake();
        }
    }

    pub(crate) fn close(&mut self, shown: &mut bool, dirty: &mut bool) {
        *dirty = true;
        if let Some(w) = &self.win
            && std::mem::take(shown)
        {
            self.closes += 1;
            w.close();
        }
    }

    pub(crate) fn notify(&self, dirty: &mut bool) {
        *dirty = true;
        if let Some(w) = &self.win {
            w.wake();
        }
    }

    pub(crate) fn notify_if_shown(&self, shown: bool, dirty: &mut bool) {
        *dirty = true;
        if shown && let Some(w) = &self.win {
            w.wake();
        }
    }

    /// Returns `true` when the user closed the window; `false` when a programmatic close already handled it.
    pub(crate) fn on_closed(&mut self, shown: &mut bool) -> bool {
        if self.closes > 0 {
            self.closes -= 1;
            return false;
        }
        *shown = false;
        true
    }

    pub(crate) fn sync(&mut self, settings: &settings::Settings, tx: &mut Tx) {
        if self.synced_font != Some(settings.font) {
            self.synced_font = Some(settings.font);
            let (sans, mono) = settings.font.families();
            tx.set_font_families(sans, mono);
        }
        if self.synced_render != Some(settings.text_render) {
            self.synced_render = Some(settings.text_render);
            tx.set_font_smoothing(settings.text_render.smoothing());
        }
        if self.synced_wheel != Some(settings.wheel_scroll) {
            self.synced_wheel = Some(settings.wheel_scroll);
            settings.wheel_scroll.apply(tx);
        }
    }
}

/// Seconds Mica stays behind the window after being turned off in Opções, so the window's own
/// background can fade in over it before the backdrop goes away. Slightly longer than the colour
/// spring takes to settle.
pub(crate) const MICA_FADE: f64 = 0.4;
thread_local! {
    /// When Mica, turned off in Opções, leaves the main window.
    pub(crate) static MICA_OFF_AT: std::cell::Cell<Option<f64>> = const { std::cell::Cell::new(None) };
    /// The material last asked for on the main window, so `poll` asks again only when Opções
    /// changes it.
    pub(crate) static MICA_ASKED: std::cell::Cell<Option<settings::Material>> = const { std::cell::Cell::new(None) };
}
pub(crate) static ACCOUNT_WAKER: std::sync::LazyLock<std::sync::Mutex<Option<Waker>>> = std::sync::LazyLock::new(|| std::sync::Mutex::new(None));
pub(crate) static BATCH_RENAME_WAKER: std::sync::LazyLock<std::sync::Mutex<Option<Waker>>> = std::sync::LazyLock::new(|| std::sync::Mutex::new(None));
pub(crate) static RULE_EDITOR_WAKER: std::sync::LazyLock<std::sync::Mutex<Option<Waker>>> = std::sync::LazyLock::new(|| std::sync::Mutex::new(None));

thread_local! {
    pub(crate) static SHARED_STATE: std::cell::RefCell<Option<State>> = const { std::cell::RefCell::new(None) };
    pub(crate) static PENDING_MAIN_FOCUS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// Sleep, wake, lock and user switch events that came before the window's state was made.
    pub(crate) static PENDING_POWER: std::cell::RefCell<Vec<rune::PowerEvent>> = const { std::cell::RefCell::new(Vec::new()) };
    /// Network connectivity changes that came before the window's state was made.
    pub(crate) static PENDING_NETWORK: std::cell::RefCell<Vec<rune::NetworkStatus>> = const { std::cell::RefCell::new(Vec::new()) };
    static RULE_EDITOR_NATIVE: std::cell::RefCell<Option<rune::WindowHandle>> = const { std::cell::RefCell::new(None) };
    static RULE_EDITOR_LAST_SIZE: std::cell::Cell<Option<(u32, u32)>> = const { std::cell::Cell::new(None) };
    static PICKER_NATIVE: std::cell::RefCell<Option<rune::WindowHandle>> = const { std::cell::RefCell::new(None) };
    /// Procurar pasta's window size as last laid out, in points, kept as it closes.
    static PICKER_LAST_SIZE: std::cell::Cell<Option<[f32; 2]>> = const { std::cell::Cell::new(None) };
    /// Whether `State::dialog` was open as the turn started: one opened during a turn belongs to
    /// that turn's window (see [`note_dialog_host`]).
    pub(crate) static DIALOG_BEFORE_TURN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Procurar pasta's window: choosing a folder for a plugin, a scheduled task, or a pair of Sincronizar.
pub(crate) fn picker_window_view(s: &State, cx: &mut rune::Cx<State>) -> rune::El {
    if s.plugin_browse.is_some() {
        crate::plugins::picker_window_view(s, cx)
    } else if s.tasks.browse.is_some() {
        tasks_ui::picker_window_view(s, cx)
    } else {
        sync_ui::picker_window_view(s, cx)
    }
}

fn logical_window_size(window: &rune::WindowHandle) -> Option<[f32; 2]> {
    let p = window.placement()?;
    let size = if p.maximized || p.minimized {
        p.restore.map(|(_, s)| s)
    } else if p.full_screen {
        None
    } else {
        Some(p.content_size)
    };
    let (pw, ph) = size?;
    (pw > 0 && ph > 0 && p.scale > 0.0).then(|| {
        let scale = p.scale as f32;
        [(pw as f32 / scale).round(), (ph as f32 / scale).round()]
    })
}

fn picker_window_created(window: &rune::WindowHandle) {
    PICKER_NATIVE.with(|cell| *cell.borrow_mut() = Some(window.clone()));
}

fn picker_geometry_changed() {
    if let Some(size) = PICKER_NATIVE.with(|cell| cell.borrow().as_ref().and_then(logical_window_size)) {
        PICKER_LAST_SIZE.with(|c| c.set(Some(size)));
    }
}

fn rule_editor_window_created(window: &rune::WindowHandle) {
    RULE_EDITOR_NATIVE.with(|cell| *cell.borrow_mut() = Some(window.clone()));
}

fn rule_editor_geometry_changed() {
    if let Some([w, h]) = RULE_EDITOR_NATIVE.with(|cell| cell.borrow().as_ref().and_then(logical_window_size)) {
        RULE_EDITOR_LAST_SIZE.with(|c| c.set(Some((w.max(700.0) as u32, h.max(440.0) as u32))));
    }
}

impl State {
    /// Zero-IO stand-in swapped into the idle window host between turns (`App::turn_scope`).
    pub(crate) fn placeholder() -> State {
        let (outbox, inbox) = channel();
        let loc = Location::Mock(Vec::new());
        State {
            main_tab: MainTab::Explore,
            view_menu_open: false,
            more_menu_open: false,
            view_mode_menu: None,
            pane_new_menu: None,
            pane_sort_menu: None,
            search_scope_menu: None,
            search_scope: [model::DriveSearchScope::Here; MAX_PANES],
            drive_search_warnings: Default::default(),
            shared_drive_names: HashMap::new(),
            shared_drive_roles: HashMap::new(),
            grid_cols: [1; MAX_PANES],
            list_rows: [1; MAX_PANES],
            accounts_filter: None,
            accounts_hovered: None,
            accounts_search: rune::TextEdit::new(""),
            sync: sync::SyncState::empty(),
            tasks: Box::default(),
            panes: std::array::from_fn(|_| Pane::new(loc.clone())),
            tabs: std::array::from_fn(|_| tabs::PaneTabs::initial()),
            show_tree: [true; MAX_PANES],
            menu: None,
            menu_sub: None,
            menu_extract_disabled_reason: None,
            shell_new_templates: Vec::new(),
            tree_menu: None,
            sidebar_customize: None,
            sidebar_section_menu: None,
            place_drag: None,
            section_drag: None,
            sidebar_section_drag: None,
            sidebar_drag_rects: HashMap::new(),
            renamed: Vec::new(),
            lasso: None,
            views: Default::default(),
            settled: Vec::new(),
            relist: Vec::new(),
            pending_reveals: Vec::new(),
            pane_rects: Default::default(),
            zoom: Default::default(),
            kbd_sel: Default::default(),
            lasso_fade: None,
            row_reorder: Default::default(),
            col_drag: None,
            tab_drag: None,
            tab_rects: HashMap::new(),
            strip_rects: Default::default(),
            plus_rects: Default::default(),
            title_clear: Default::default(),
            closed_tabs: Vec::new(),
            tab_menu: None,
            tab_rename: None,
            tab_armed: None,
            dialog: None,
            quit_asked: false,
            quit_app: false,
            popup: None,
            account_popup: None,
            acrylic: false,
            conflict_waiting: Default::default(),
            plugin_move_waiting: Default::default(),
            plugin_transfer_waiting: Default::default(),
            plugin_browse: None,
            name_edit: rune::TextEdit::new(""),
            renaming: None,
            renaming_loc: None,
            renaming_key: None,
            search: std::array::from_fn(|_| rune::TextEdit::new("")),
            address: Default::default(),
            history: Default::default(),
            layouts: Default::default(),
            size_from: None,
            address_menu: None,
            address_field_menu: None,
            typed: Default::default(),
            searched: Default::default(),
            found: Default::default(),
            installing_finder: false,
            found_again: [0.0; MAX_PANES],
            props_seq: 0,
            clip: None,
            clip_extra: Vec::new(),
            undo: Default::default(),
            local_drives: Vec::new(),
            drive_names: HashMap::new(),
            names_asking: false,
            names_again: false,
            disk_space: HashMap::new(),
            space_asking: HashSet::new(),
            drives_shown: Default::default(),
            places: Default::default(),
            tree: tree::Tree::new(std::iter::empty()),
            layout: Default::default(),
            live: Default::default(),
            expand_req: std::sync::atomic::AtomicU64::new(0),
            miller_req: std::sync::atomic::AtomicU64::new(0),
            spring_load: None,
            cache: cache::Cache::memory_only(),
            mock: MockDrive::empty(),
            accounts: Vec::new(),
            servers: servers::Servers::empty(),
            drives: HashMap::new(),
            quotas: HashMap::new(),
            watch: HashMap::new(),
            login: None,
            logins: 0,
            active: 0,
            typeahead: Default::default(),
            page_rows: [0; MAX_PANES],
            last_drag: None,
            drag_left: None,
            drop_note: None,
            drop_row: None,
            drag_under: None,
            drive_map: Default::default(),
            autoscroll: None,
            edges: Default::default(),
            power: Default::default(),
            status: String::new(),
            status_seen: String::new(),
            notices: crate::runtime::Notices::default(),
            status_alert: String::new(),
            now: 0.0,
            temp: PathBuf::new(),
            inbox,
            outbox,
            waker: None,
            settings: Default::default(),
            upload_slots: Arc::new(work::Slots::new(usize::from(settings::Settings::default().uploads))),
            download_slots: Arc::new(work::Slots::new(usize::from(settings::Settings::default().downloads))),
            transfer_lanes: Default::default(),
            local_transfers_cap: None,
            headless: false,
            transfers: Vec::new(),
            moving: Vec::new(),
            moving_version: 0,
            transfer_menu: None,
            transfers_live: 0,
            queue_looks: Vec::new(),
            queue_version: 0,
            queue_totals: Default::default(),
            icons: Default::default(),
            posters: Default::default(),
            icons_for: [u64::MAX; MAX_PANES],
            local_check_at: 0.0,
            local_watch: crate::local_watch::LocalWatch::default(),
            account_form: None,
            main_win: None,
            tray: None,
            login_item: None,
            login_item_error: false,
            main_dirty: false,
            account_aux: AuxWindow::default(),
            account_dirty: false,
            account_shown: false,
            account_titled: None,
            batch_rename: None,
            rules_sortable: new_rules_sortable(),
            batch_rename_aux: AuxWindow::default(),
            batch_rename_dirty: false,
            batch_rename_shown: false,
            rule_editor_aux: AuxWindow::default(),
            rule_editor_dirty: false,
            rule_editor_shown: false,
            picker_aux: AuxWindow::default(),
            picker_dirty: false,
            picker_shown: false,
            picker_title: None,
            main_active: 0,
            dialog_in_picker: false,
            is_placeholder: true,
            updater: updater::UpdateState::idle(),
            preview: None,
            preview_zoom: Default::default(),
            previews: Default::default(),
            notify: Default::default(),
            thumbs: Default::default(),
            compare: None,
            licenses: None,
            plugins: Default::default(),
            plugin_catalog: Default::default(),
            tray_memory: tray_memory::TrayMemoryState::new(),
            bookmarks: tree_bookmarks::TreeBookmarks::default(),
            missing_bookmarks: std::collections::HashSet::new(),
            #[cfg(test)]
            last_copied: None,
        }
    }

    /// Shows `form` in the account window, unless a login or check is under way there: its answer
    /// is matched to that form, so the window only comes to the front.
    pub fn open_account_form(&mut self, form: servers::Form) {
        if !self.account_form.as_ref().is_some_and(|f| f.checking.is_some()) {
            self.account_form = Some(Box::new(form));
        }
        self.show_account_form();
    }

    /// Brings the account window to the front with the form it holds.
    pub fn show_account_form(&mut self) {
        self.account_aux.open(&mut self.account_shown, &mut self.account_dirty, false);
    }

    /// Drops the form and closes the account window. The window's `on_close` runs later, maybe
    /// after Adicionar conta opened a new form, so it's told this close was already handled.
    pub fn close_account_form(&mut self) {
        self.account_form = None;
        self.account_aux.close(&mut self.account_shown, &mut self.account_dirty);
    }

    /// The account window's `on_close`: a close the window's own button asked for drops the
    /// form (and a Telegram login waiting on it); one [`State::close_account_form`] asked for
    /// already did, and a form opened since is kept.
    pub(crate) fn account_window_closed(&mut self) {
        if self.account_aux.on_closed(&mut self.account_shown) {
            telegram::abort_pending();
            self.account_form = None;
        }
    }

    pub fn notify_main(&mut self) {
        self.main_dirty = true;
        if let Some(w) = &self.main_win {
            w.wake();
        }
    }

    pub fn notify_account(&mut self) {
        self.account_aux.notify(&mut self.account_dirty);
    }

    /// Shows `br` in the independent "Renomear em massa" window (movable and resizable).
    pub fn open_batch_rename(&mut self, br: batch_rename::BatchRename) {
        // The meta tags read for the batch shown before are of other files.
        rules_meta::forget();
        self.rules_sortable = new_rules_sortable();
        self.batch_rename = Some(Box::new(br));
        self.batch_rename_aux.open(&mut self.batch_rename_shown, &mut self.batch_rename_dirty, false);
    }

    /// Drops the batch rename state and closes its window (plus any open rule editor window).
    pub fn close_batch_rename(&mut self) {
        self.close_rule_editor();
        rules_meta::forget();
        self.rules_sortable = new_rules_sortable();
        self.batch_rename = None;
        self.batch_rename_aux.close(&mut self.batch_rename_shown, &mut self.batch_rename_dirty);
    }

    pub fn notify_batch_rename(&mut self) {
        self.batch_rename_aux.notify(&mut self.batch_rename_dirty);
    }

    pub(crate) fn batch_rename_window_closed(&mut self) {
        if self.batch_rename_aux.on_closed(&mut self.batch_rename_shown) {
            self.close_rule_editor();
            rules_meta::forget();
            self.rules_sortable = new_rules_sortable();
            self.batch_rename = None;
        }
    }

    /// Opens the independent, resizable "Adicionar Regra" / "Editar Regra" window.
    pub fn open_rule_editor(&mut self, edit_index: Option<usize>) {
        self.open_rule_editor_at(edit_index, None);
    }

    /// Opens the independent Rule Editor window, optionally inserting a new rule at `insert_at`.
    pub fn open_rule_editor_at(&mut self, edit_index: Option<usize>, insert_at: Option<usize>) {
        self.rules_sortable = new_rules_sortable();
        if let Some(br) = &mut self.batch_rename {
            match edit_index {
                Some(i) => br.rules.open_edit(i),
                None => br.rules.open_add_at(insert_at),
            }
        } else {
            return;
        }
        self.rule_editor_aux.open(&mut self.rule_editor_shown, &mut self.rule_editor_dirty, true);
    }

    fn save_rule_editor_size(&mut self) {
        rule_editor_geometry_changed();
        if let Some(sz) = RULE_EDITOR_LAST_SIZE.with(std::cell::Cell::get)
            && self.settings.rule_editor_size != Some(sz)
        {
            self.settings.rule_editor_size = Some(sz);
            self.settings.save();
        }
    }

    /// Closes the independent Rule Editor window without discarding `batch_rename`.
    pub fn close_rule_editor(&mut self) {
        self.save_rule_editor_size();
        if let Some(br) = &mut self.batch_rename {
            br.rules.editor.meta_target = None;
            br.rules.tag_cat_open = false;
        }
        self.rule_editor_aux.close(&mut self.rule_editor_shown, &mut self.rule_editor_dirty);
    }

    pub(crate) fn rule_editor_window_closed(&mut self) {
        self.save_rule_editor_size();
        if self.rule_editor_aux.on_closed(&mut self.rule_editor_shown)
            && let Some(br) = &mut self.batch_rename
        {
            br.rules.editor.meta_target = None;
            br.rules.tag_cat_open = false;
        }
    }

    /// Shows Sincronizar's Procurar pasta window, its pane (a pane like the main window's) at
    /// `loc` with no history behind it.
    pub fn open_picker(&mut self, loc: Location) {
        let p = PICKER_PANE;
        if self.active != p {
            self.main_active = self.active;
        }
        let pane = &mut self.panes[p];
        pane.back.clear();
        pane.forward.clear();
        self.search[p] = rune::TextEdit::new("");
        self.typed[p] = Default::default();
        self.searched[p].clear();
        switch(self, p, loc);
        // The main window's pane stays the active one until the picker's window is in front
        // (its `on_focus`): its toolbar and keys still act there.
        self.active = self.main_active;
        self.picker_aux.open(&mut self.picker_shown, &mut self.picker_dirty, true);
    }

    pub fn notify_picker(&mut self) {
        self.picker_aux.notify_if_shown(self.picker_shown, &mut self.picker_dirty);
    }

    /// Closes Procurar pasta's window from the app (Selecionar, Cancelar).
    pub fn close_picker(&mut self) {
        self.picker_left();
        self.picker_aux.close(&mut self.picker_shown, &mut self.picker_dirty);
    }

    /// The picker window's `on_close`: its own close button, or a close [`State::close_picker`]
    /// already handled.
    pub(crate) fn picker_window_closed(&mut self) {
        if self.picker_aux.on_closed(&mut self.picker_shown) {
            self.picker_left();
        }
    }

    /// What Procurar pasta leaves as it closes: nothing of its own that no window would draw
    /// (its menus, a dialog opened there, a rename), its pane parked on Este Computador so no
    /// account is watched for it, the main window's pane active again, and its size kept.
    fn picker_left(&mut self) {
        let p = PICKER_PANE;
        if self.notices.clear_window(crate::runtime::NoticeWindow::Picker, self.now) {
            self.main_dirty = true;
        }
        self.sync.browse = None;
        self.tasks.browse = None;
        self.plugin_browse = None;
        if self.menu.as_ref().is_some_and(|(mp, _)| *mp == p) {
            self.menu = None;
        }
        if self.tree_menu.as_ref().is_some_and(|m| m.0 == p) {
            self.tree_menu = None;
        }
        if self.sidebar_customize.as_ref().is_some_and(|c| c.pane == p) {
            self.sidebar_customize = None;
            self.section_drag = None;
        }
        if self.sidebar_section_menu.as_ref().is_some_and(|(sp, _, _)| *sp == p) {
            self.sidebar_section_menu = None;
        }
        if self.place_drag.as_ref().is_some_and(|d| d.pane == p) {
            self.place_drag = None;
        }
        if self.sidebar_section_drag.as_ref().is_some_and(|d| d.pane == p) {
            self.sidebar_section_drag = None;
        }
        if self.address_menu.as_ref().is_some_and(|(ap, _)| *ap == p) {
            self.address_menu = None;
        }
        if self.address_field_menu.as_ref().is_some_and(|(ap, _)| *ap == p) {
            self.address_field_menu = None;
        }
        if self.view_mode_menu == Some(p) {
            self.view_mode_menu = None;
        }
        if self.pane_new_menu == Some(p) {
            self.pane_new_menu = None;
        }
        if self.pane_sort_menu == Some(p) {
            self.pane_sort_menu = None;
        }
        if self.search_scope_menu == Some(p) {
            self.search_scope_menu = None;
        }
        if self.renaming.as_ref().is_some_and(|(rp, _)| *rp == p) {
            actions::cancel_rename(self);
        }
        if std::mem::take(&mut self.dialog_in_picker) {
            if matches!(self.dialog, Some(actions::Dialog::Properties(_))) {
                actions::close_properties(self);
            }
            self.dialog = None;
        }
        self.address[p] = None;
        // A search typed and not run yet (the keys' pause) would run on the hidden pane and
        // make it the active one again: it goes, with what it searched.
        self.search[p] = rune::TextEdit::new("");
        self.typed[p] = Default::default();
        self.searched[p].clear();
        self.found_again[p] = 0.0;
        // A listing still on its way is of the folder left: it no longer counts.
        self.live[p].fetch_add(1, Ordering::Relaxed);
        self.panes[p].go(Location::Computer);
        if self.active == p {
            self.active = self.main_active;
        }
        if let Some(size) = PICKER_LAST_SIZE.with(std::cell::Cell::take)
            && self.layout.picker != size
        {
            self.layout.picker = size;
            self.layout.save();
        }
        self.notify_main();
    }
}

thread_local! {
    /// The stand-in the window whose turn it is gave up, handed to the next `leave_turn`. Rune
    /// runs a turn for every event-loop callback of each window, so building a fresh stand-in
    /// each time cost more than a frame.
    static SPARE_PLACEHOLDER: std::cell::RefCell<Option<State>> = const { std::cell::RefCell::new(None) };
}

pub(crate) fn enter_turn(s: &mut State) {
    SHARED_STATE.with(|cell| {
        if let Some(shared) = cell.borrow_mut().take() {
            let stand_in = std::mem::replace(s, shared);
            SPARE_PLACEHOLDER.with(|spare| *spare.borrow_mut() = Some(stand_in));
        }
    });
}

/// The main window's turns: [`enter_turn`], noting whether a dialog was open.
pub(crate) fn enter_main_turn(s: &mut State) {
    enter_turn(s);
    DIALOG_BEFORE_TURN.with(|c| c.set(s.dialog.is_some()));
}

pub(crate) fn leave_main_turn(s: &mut State) {
    note_dialog_host(s, false);
    leave_turn(s);
}

/// Procurar pasta's turns, as the main window's.
pub(crate) fn enter_picker_turn(s: &mut State) {
    enter_turn(s);
    DIALOG_BEFORE_TURN.with(|c| c.set(s.dialog.is_some()));
}

pub(crate) fn leave_picker_turn(s: &mut State) {
    note_dialog_host(s, true);
    leave_turn(s);
}

/// A dialog opened during a turn is drawn by that turn's window: Procurar pasta's for one its
/// pane opened (Nova pasta, Propriedades…), the main window's for any other.
pub(crate) fn note_dialog_host(s: &mut State, picker: bool) {
    if s.is_placeholder {
        return;
    }
    if s.dialog.is_none() {
        s.dialog_in_picker = false;
    } else if !DIALOG_BEFORE_TURN.with(std::cell::Cell::get) {
        s.dialog_in_picker = picker;
        // Rune runs a press's handler and draws the window in the same turn, so Procurar pasta
        // drew this turn's frame before the dialog was known to be its own: it draws again now,
        // not at whatever next wakes it.
        if picker {
            s.notify_picker();
        }
    }
}

pub(crate) fn leave_turn(s: &mut State) {
    if !s.is_placeholder {
        let stand_in = SPARE_PLACEHOLDER.with(|spare| spare.borrow_mut().take()).unwrap_or_else(State::placeholder);
        SHARED_STATE.with(|cell| {
            *cell.borrow_mut() = Some(std::mem::replace(s, stand_in));
        });
    }
}

/// Lightweight state for headless CLI commands: skips Shell32 known-folder queries, Desktop
/// listing, mount scans, UI layout/history/sync/tasks loads, and SQLite disk cache creation.
pub(crate) fn init_cli() -> State {
    let mut s = State::placeholder();
    s.is_placeholder = false;
    s.headless = true;
    let mut settings = settings::Settings::load();
    if !cfg!(test) {
        openexplorer_i18n::set_locale(openexplorer_i18n::system_locale());
    }
    settings.clear_completed = false;
    settings.show_hidden = true;
    s.upload_slots = Arc::new(work::Slots::new(usize::from(settings.uploads)));
    s.download_slots = Arc::new(work::Slots::new(usize::from(settings.downloads)));
    s.settings = settings;
    s.accounts = if cfg!(test) { Vec::new() } else { store::accounts() };
    s.servers = servers::Servers::load();
    s.temp = std::env::temp_dir().join("OpenExplorer-drag");
    s
}

pub(crate) fn init() -> State {
    let settings = settings::Settings::load();
    // Tests read the Portuguese words, whatever the machine's language.
    if !cfg!(test) {
        settings.language.apply();
    }
    let mock = MockDrive::new();
    // Both panes open on the Desktop, at the top, as a first run does: nothing of where the last
    // run was is kept. The simulated drive stays in the tree, for trying things out.
    let places = places::places();
    let start = places.desktop.as_ref().map_or_else(Location::home, |(dir, _)| Location::Local(dir.clone()));
    // The folder is read once: every pane, shown or not, starts with that listing.
    let mut first = Pane::new(start.clone());
    first.load_now(&mock, settings.show_hidden);
    let mut panes: [Pane; MAX_PANES] = std::array::from_fn(|_| {
        let mut pane = Pane::new(start.clone());
        pane.free = first.free;
        pane.folder_time = first.folder_time.clone();
        pane.set_entries(first.error.clone().map_or_else(|| Ok(first.entries.clone()), Err));
        pane
    });
    panes[0] = first;
    // Tests see none of the Google accounts of whoever runs them (nor their servers, settings,
    // layout or syncs: see each `load`), so the tree they lay out is the same on every machine.
    let accounts = if cfg!(test) { Vec::new() } else { store::accounts() };
    let tree = tree::Tree::new(accounts.iter().map(|a| a.email.clone()));
    let mut state = State::placeholder();
    state.is_placeholder = false;
    state.sync = sync::SyncState::load();
    // Opened at login, the app runs the tasks at login only where no job of the system's
    // scheduler does (a build of the source; on macOS, where the app isn't told it opened at
    // login, only that job runs them); where one does, that job hands them to the app when
    // the app holds the lock. Asked only when opened at login: a scene sets what `registers`
    // says, once.
    state.tasks = Box::new(tasks_ui::TasksUi::load(
        AUTOSTARTED.load(Ordering::Relaxed),
        AUTOSTARTED.load(Ordering::Relaxed) && tasks_os::registers(),
    ));
    state.panes = panes;
    state.shell_new_templates = vec![shell_new::fallback_text_template(t!("shell_new.text_document"))];
    state.acrylic = settings.acrylic_window();
    state.history = history::History::load();
    state.layouts = layouts::Layouts::load();
    state.local_drives = mounts::list();
    state.drives_shown = tree::DrivesShown::load();
    state.places = places;
    state.tree = tree;
    state.layout = layout::Layout::load();
    state.cache = Default::default();
    state.mock = mock;
    state.accounts = accounts;
    state.servers = servers::Servers::load();
    state.temp = std::env::temp_dir().join("OpenExplorer-drag");
    state.upload_slots = Arc::new(work::Slots::new(usize::from(settings.uploads)));
    state.download_slots = Arc::new(work::Slots::new(usize::from(settings.downloads)));
    state.settings = settings;
    state.updater = updater::UpdateState::new();
    state.bookmarks = tree_bookmarks::TreeBookmarks::load();
    if let Some(notice) = STARTUP_UPDATE_NOTICE.lock().unwrap_or_else(|e| e.into_inner()).take() {
        match notice {
            Ok(ver) => {
                updater::clear_staged();
                openexplorer_gdrive::log(&format!("atualização concluída: v{ver}"));
                state.status = tr!("main.open_explorer_updated_to_version", version = ver);
            }
            Err(code) => {
                openexplorer_gdrive::log(&format!("erro atualização: {code}"));
                fail(&mut state, updater::error_text(&code));
            }
        }
    }
    if state.settings.adaptive_layout {
        adapt_shown(&mut state);
    }
    state
}

pub(crate) fn shell_new_icon_keys(templates: &[shell_new::NewTemplate]) -> impl Iterator<Item = sysicons::IconKey> + '_ {
    templates.iter().filter(|t| !t.ext.is_empty()).map(|t| sysicons::IconKey::Ext(t.ext.clone()))
}

pub(crate) fn setup(s: &mut State, waker: Waker) {
    #[cfg(windows)]
    preview_office::register_windows_backend(win_preview::attach_office_host);
    let fixed = tree::fixed_icons(&s.places, &s.local_drives)
        .into_iter()
        .chain(sysicons::home_key())
        .chain(shell_new_icon_keys(&s.shell_new_templates));
    s.icons.start(rune::ImageCache::new(waker.clone()), s.outbox.clone(), waker.clone(), fixed);
    s.previews.start(rune::ImageCache::new(waker.clone()));
    s.previews.set_math_waker(waker.clone());
    s.thumbs.start(rune::ImageCache::new(waker.clone()), waker.clone());
    let combined: Waker = Arc::new(move || {
        waker();
        if let Some(aw) = ACCOUNT_WAKER.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            aw();
        }
        if let Some(bw) = BATCH_RENAME_WAKER.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            bw();
        }
        if let Some(rw) = RULE_EDITOR_WAKER.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            rw();
        }
    });
    s.posters.start(rune::ImageCache::new(combined.clone()));
    s.waker = Some(combined.clone());
    #[cfg(not(windows))]
    {
        let (out, wake) = (s.outbox.clone(), combined.clone());
        crate::ops::on_open_failed(move |e| {
            let _ = out.send(Msg::Done { reload: Vec::new(), result: Err(e) });
            wake();
        });
    }
    if !rune::is_headless() || s.plugins.has_pending_dir() {
        let plugin_images = std::rc::Rc::new(rune::ImageCache::new(combined.clone()));
        s.plugins.start_with_default(
            openexplorer_gdrive::config_dir().join("plugins"),
            plugin_images,
            combined.clone(),
            Some(s.outbox.clone()),
        );
        let requested_scene = s.plugins.take_scene_plugin();
        let scene_plugin = requested_scene.unwrap_or("games");
        if s.panes[0].has_active_plugin_view() {
            if let Some(pi) = s.plugins.index_of(scene_plugin) {
                s.panes[0].plugin_view = Some((pi, 0, s.panes[0].moves));
            } else if requested_scene.is_some() {
                s.panes[0].plugin_view = None;
            }
        }
        s.plugins.apply_saved_views(&mut s.panes, &mut s.tabs);
        sync_plugin_roots(s);
    }
    // A preview a scene opened, before there was a decoder.
    if s.preview.is_some() {
        preview::start(s);
    }
    if let Some(cmp) = &mut s.compare
        && cmp.kind == compare::CompareKind::Image
        && cmp.left.image.is_none()
        && let compare::CompareRef::Mock { bytes: left_bytes } = cmp.left.target.clone()
        && let compare::CompareRef::Mock { bytes: right_bytes } = cmp.right.target.clone()
        && let Some(images) = s.previews.images()
    {
        cmp.apply_images(images, left_bytes, right_bytes);
    }
    // Disks mounted or removed while the app runs show in Este Computador at once.
    if !rune::is_headless() {
        if !cfg!(test) && !in_scene() {
            let default_text_label = t!("shell_new.text_document").to_string();
            background(s, move |emit| {
                let templates = shell_new::discover_templates(&default_text_label);
                emit(Msg::ShellNewLoaded(templates));
            });
        }
        tree::read_drive_names(s);
        crate::jump_list::sync(s);
        tree::read_space(s);
        // The bars of the cloud accounts in the tree.
        ensure_all_quotas(s);
        let (out, wake) = (s.outbox.clone(), s.waker.clone());
        mounts::watch(move || {
            if out.send(Msg::DrivesMoved).is_ok()
                && let Some(wake) = &wake
            {
                wake();
            }
        });
        if !in_scene() {
            s.local_watch.start(Some(combined.clone()));
            crate::local_watch::sync(s);
        }
    }
    // A window Ctrl+N opened shows its folder, once the window shows (a network folder may
    // take a while to list).
    if let Some(Some(dir)) = crate::NEW_WINDOW_AT.get() {
        open_panes_on(s, dir);
    }
    // Each tree opens down to the folder its pane starts in.
    for p in 0..MAX_PANES {
        tree::follow(s, p);
    }
    // Check for updates in the background (at most once per 24 h automatically).
    if !rune::is_headless() && s.updater.should_auto_check(updater::now_unix()) {
        actions::check_updates(s, false);
    }
    // Whether the system opens the app at login, for Opções › Geral.
    settings::read_login_item(s);
}

fn init_account_window() -> State {
    if rune::is_headless() {
        let mut s = init();
        servers::ask_add(&mut s);
        s
    } else {
        State::placeholder()
    }
}

fn setup_account_window(_: &mut State, waker: Waker) {
    *ACCOUNT_WAKER.lock().unwrap_or_else(|e| e.into_inner()) = Some(waker);
}

pub(crate) fn poll_account_window(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    if s.is_placeholder {
        return false;
    }
    s.account_aux.sync(&s.settings, tx);
    // The title the taskbar and Alt+Tab show follows the one drawn in the window.
    let editing = s.account_form.as_ref().is_some_and(|f| f.editing.is_some());
    if s.account_titled != Some(editing) {
        s.account_titled = Some(editing);
        tx.set_title(ui::account_window_title(editing));
    }
    let form_tick = s
        .account_form
        .as_mut()
        .is_some_and(|f| tips::poll(&mut f.tip, now, tx) | f.cert_copy.poll(now));
    std::mem::take(&mut s.account_dirty) || form_tick
}

pub(crate) fn account_window_key(s: &mut State, ev: &KeyEvent, _: &mut Tx) -> bool {
    if s.is_placeholder {
        return false;
    }
    if ev.key == Key::Escape && ev.mods == Mods::default() {
        if let Some(f) = &mut s.account_form {
            // An open tip goes first, pinned or not.
            if f.tip.is_some() {
                f.tip = None;
                return true;
            }
            if f.open_group.is_some() {
                f.open_group = None;
                return true;
            }
            if f.step == servers::Step::Configure && f.editing.is_none() && f.checking.is_none() {
                servers::back_to_pick(s);
                return true;
            }
        }
        telegram::abort_pending();
        s.close_account_form();
        return true;
    }
    false
}

fn setup_batch_rename_window(_: &mut State, waker: Waker) {
    rules_meta::set_waker(waker.clone());
    *BATCH_RENAME_WAKER.lock().unwrap_or_else(|e| e.into_inner()) = Some(waker);
}

fn poll_batch_rename_window(s: &mut State, _now: f64, tx: &mut Tx) -> bool {
    if s.is_placeholder {
        return false;
    }
    s.batch_rename_aux.sync(&s.settings, tx);
    // Posters decode for this window's screen.
    s.posters.set_scale(tx.scale());
    // A meta tag computed in the background changes the preview.
    let tags = rules_meta::take_changed();
    std::mem::take(&mut s.batch_rename_dirty) || tags
}

pub(crate) fn batch_rename_window_key(s: &mut State, ev: &KeyEvent, _: &mut Tx) -> bool {
    if s.is_placeholder {
        return false;
    }
    if ev.key == Key::Escape && ev.mods == Mods::default() {
        if let Some(br) = &mut s.batch_rename {
            if br.simple_analyze_open {
                br.simple_analyze_open = false;
                return true;
            }
            if br.media.open_dropdown.is_some() {
                br.media.open_dropdown = None;
                return true;
            }
            if br.media.popup.is_some() {
                // As the popup's own Cancel does.
                batch_rename::close_popup(s);
                return true;
            }
            if br.rules.stack_menu.is_some() {
                br.rules.stack_menu = None;
                return true;
            }
            if br.rules.popup.is_some() {
                br.rules.popup = None;
                return true;
            }
        }
        if !matches!(s.rules_sortable.phase(), rune_kit::SortablePhase::Idle) {
            let _ = s.rules_sortable.cancel();
            return true;
        }
        s.close_batch_rename();
        return true;
    }
    if matches!(s.rules_sortable.phase(), rune_kit::SortablePhase::Idle)
        && let Some(br) = &mut s.batch_rename
        && br.mode == batch_rename::Mode::Rules
        && br.rules.popup.is_none()
        && br.rules.stack_menu.is_none()
    {
        let plain = ev.mods == Mods::default();
        let shift_only = ev.mods.shift && !ev.mods.ctrl && !ev.mods.cmd && !ev.mods.alt;
        let cmd_only = (ev.mods.ctrl || ev.mods.cmd) && !ev.mods.shift && !ev.mods.alt;
        let sel = br.rules.selected.filter(|&i| i < br.rules.rules.len());
        match &ev.key {
            Key::Insert if plain => {
                s.open_rule_editor(None);
                return true;
            }
            Key::Insert if shift_only => {
                br.rules.duplicate_selected();
                return true;
            }
            Key::Enter if plain => {
                if let Some(i) = sel {
                    s.open_rule_editor(Some(i));
                    return true;
                }
            }
            Key::Enter if shift_only => {
                if let Some(i) = sel {
                    br.rules.open_comment(i);
                    return true;
                }
            }
            Key::Delete if plain => {
                br.rules.remove_selected();
                return true;
            }
            Key::Delete if shift_only => {
                br.rules.clear_all();
                return true;
            }
            Key::Up if cmd_only => {
                br.rules.move_selected(-1);
                return true;
            }
            Key::Down if cmd_only => {
                br.rules.move_selected(1);
                return true;
            }
            _ if ev.is_command('a') => {
                br.rules.select_all();
                return true;
            }
            Key::Text(ch) if shift_only && ch.eq_ignore_ascii_case("m") => {
                br.rules.set_all_enabled(true);
                return true;
            }
            Key::Text(ch) if shift_only && ch.eq_ignore_ascii_case("u") => {
                br.rules.set_all_enabled(false);
                return true;
            }
            _ => {}
        }
    }
    false
}

fn setup_rule_editor_window(_: &mut State, waker: Waker) {
    *RULE_EDITOR_WAKER.lock().unwrap_or_else(|e| e.into_inner()) = Some(waker);
}

fn poll_rule_editor_window(s: &mut State, _now: f64, tx: &mut Tx) -> bool {
    if s.is_placeholder {
        return false;
    }
    if std::mem::take(&mut s.rule_editor_aux.place_on_open) {
        if let Some((rw, rh)) = s.settings.rule_editor_size {
            tx.resize_window_instant(((rw as f32).max(720.0), (rh as f32).max(460.0)));
        }
        tx.center_window();
    }
    s.rule_editor_aux.sync(&s.settings, tx);
    std::mem::take(&mut s.rule_editor_dirty)
}

pub(crate) fn rule_editor_window_key(s: &mut State, ev: &KeyEvent, _: &mut Tx) -> bool {
    if s.is_placeholder {
        return false;
    }
    if ev.key == Key::Escape && ev.mods == Mods::default() {
        if let Some(br) = &mut s.batch_rename {
            if br.rules.tag_cat_open {
                br.rules.tag_cat_open = false;
                return true;
            }
            if br.rules.editor.show_scripts_menu || br.rules.editor.show_date_find_dd || br.rules.editor.show_date_rep_dd || br.rules.editor.menu.is_some() {
                br.rules.editor.show_scripts_menu = false;
                br.rules.editor.show_date_find_dd = false;
                br.rules.editor.show_date_rep_dd = false;
                br.rules.editor.menu = None;
                return true;
            }
            if br.rules.editor.meta_target.is_some() {
                br.rules.editor.meta_target = None;
                return true;
            }
        }
        s.close_rule_editor();
        return true;
    }
    false
}


/// Sincronizar's Procurar pasta window: placed and sized as it opens, its pane's views kept in
/// view as the main window's are, and drawn again when something came for it.
pub(crate) fn poll_picker_window(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    if s.is_placeholder {
        return false;
    }
    if std::mem::take(&mut s.picker_aux.place_on_open) {
        let [w, h] = s.layout.picker;
        tx.resize_window_instant((w.max(layout::BROWSE_MIN[0]), h.max(layout::BROWSE_MIN[1])));
        tx.center_window();
    }
    let title = if s.plugin_browse.is_some() {
        crate::plugins::picker_title(s)
    } else if s.tasks.browse.is_some() {
        tasks_ui::picker_title(s)
    } else {
        sync_ui::picker_title(s)
    };
    if s.picker_title.as_deref() != Some(title) {
        let owned = title.to_string();
        tx.set_title(&owned);
        s.picker_title = Some(owned);
    }
    s.picker_aux.sync(&s.settings, tx);
    let mut changed = std::mem::take(&mut s.picker_dirty);
    changed |= crate::local_watch::poll_picker(s, tx);
    // What its actions say shows here too, and goes when its time is up.
    let (notice_changed, notice_now) = crate::runtime::notice_picker(s, now, &mut |text, how| tx.announce(text, how));
    changed |= notice_changed;
    if notice_changed {
        s.notify_main();
    }
    s.notices.schedule_wake(notice_now, tx);
    changed |= bring_into_view(s, PICKER_PANE, tx);
    if s.dialog_in_picker
        && let Some(actions::Dialog::Share(sh)) = &mut s.dialog
    {
        changed |= sh.link_copy.poll(now);
    }
    if s.lasso.as_ref().is_some_and(|l| l.pane == PICKER_PANE) {
        changed |= lasso::step(s, now, tx);
    }
    changed
}

/// Procurar pasta's keys the pane leaves: F5 lists its folder again, Esc closes the window.
pub(crate) fn picker_window_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if s.is_placeholder || ev.mods != Mods::default() {
        return false;
    }
    match ev.key {
        Key::Function(5) => {
            refresh_with_scroll(s, PICKER_PANE, tx);
            true
        }
        // A menu of the view mode, sidebar customize, or search scope closes first.
        Key::Escape
            if s.view_mode_menu.is_some()
                || s.pane_new_menu.is_some()
                || s.pane_sort_menu.is_some()
                || s.search_scope_menu.is_some()
                || s.sidebar_customize.is_some()
                || s.sidebar_section_menu.is_some() =>
        {
            s.view_mode_menu = None;
            s.pane_new_menu = None;
            s.pane_sort_menu = None;
            s.search_scope_menu = None;
            s.sidebar_customize = None;
            s.sidebar_section_menu = None;
            s.section_drag = None;
            true
        }
        Key::Escape
            if s.dialog.is_none()
                && s.menu.is_none()
                && s.tree_menu.is_none()
                && s.sidebar_customize.is_none()
                && s.sidebar_section_menu.is_none()
                && s.address_menu.is_none()
                && s.address_field_menu.is_none()
                && s.renaming.is_none() =>
        {
            crate::sync::browse_close(s);
            true
        }
        _ => false,
    }
}

pub(crate) fn account_window_options() -> rune::WindowOptions {
    rune::WindowOptions::default().resizable(false)
}

fn configure_aux_app(
    app: rune::App<State>,
    initial: &settings::Settings,
    enter: fn(&mut State),
    leave: fn(&mut State),
) -> rune::App<State> {
    app.windowless()
        .release_gpu_when_closed()
        .release_gpu_when_minimized(tray_memory::TRAY_GPU_RELEASE_TIMEOUT)
        .titlebar(rune::Titlebar::new(36.0))
        .wheel_glide(initial.wheel_scroll.glides())
        .wheel_curve(initial.wheel_scroll.curve())
        .font_smoothing(initial.text_render.smoothing())
        .turn_scope(enter, leave)
}

pub(crate) struct AuxHandles {
    pub(crate) account: rune::AppHandle<State>,
    pub(crate) batch_rename: rune::AppHandle<State>,
    pub(crate) rule_editor: rune::AppHandle<State>,
    pub(crate) picker: rune::AppHandle<State>,
}

/// Attaches the 4 secondary windows (`add-account`, `batch-rename`, `rule-editor`, `sync-picker`)
/// to `main_app` and returns their handles.
pub(crate) fn attach_aux_windows(main_app: &mut rune::App<State>, initial: &settings::Settings) -> AuxHandles {
    let account_app = configure_aux_app(
        rune::App::new(AppSpec::<State> {
            min_size: Some((680.0, 440.0)),
            families: initial.font.families(),
            setup: Some(setup_account_window),
            poll: Some(poll_account_window),
            on_key: Some(account_window_key),
            scenes: scenes::ACCOUNT,
            ..AppSpec::new("Registrar conta", (980.0, 640.0), init_account_window, ui::account_window_view)
        }),
        initial,
        enter_turn,
        leave_turn,
    )
    .window_options(account_window_options())
    // Linux has no system pop-up menu: the fields' menu is drawn in the window, as in the main
    // one. Rune dismisses it when the window loses focus: it goes.
    .on_popup_menu(|s, request, tx| {
        if s.is_placeholder {
            tx.resolve_popup_menu(None);
        } else {
            s.account_popup = Some(request);
        }
    })
    .on_focus(|s, focused, _| {
        if !focused && !s.is_placeholder {
            s.account_popup = None;
        }
    })
    .on_close(|s, _| {
        if !s.is_placeholder {
            s.account_popup = None;
            s.account_window_closed();
        }
    });

    let batch_rename_app = configure_aux_app(
        rune::App::new(AppSpec::<State> {
            min_size: Some((600.0, 440.0)),
            families: initial.font.families(),
            setup: Some(setup_batch_rename_window),
            poll: Some(poll_batch_rename_window),
            on_key: Some(batch_rename_window_key),
            scenes: scenes::BATCH_RENAME,
            ..AppSpec::new(batch_rename::window_title(), (860.0, 620.0), State::placeholder, batch_rename::batch_rename_window_view)
        }),
        initial,
        enter_turn,
        leave_turn,
    )
    .on_close(|s, _| {
        if !s.is_placeholder {
            s.batch_rename_window_closed();
        }
    });

    let ed_init_size = initial
        .rule_editor_size
        .map(|(w, h)| ((w as f32).max(720.0), (h as f32).max(460.0)))
        .unwrap_or((900.0, 620.0));
    let rule_editor_app = configure_aux_app(
        rune::App::new(AppSpec::<State> {
            min_size: Some((720.0, 460.0)),
            families: initial.font.families(),
            setup: Some(setup_rule_editor_window),
            poll: Some(poll_rule_editor_window),
            on_key: Some(rule_editor_window_key),
            scenes: scenes::RULE_EDITOR,
            ..AppSpec::new(rule_editor::editor_window_title(None), ed_init_size, State::placeholder, rule_editor::rule_editor_window_view)
        }),
        initial,
        enter_turn,
        leave_turn,
    )
    .on_window(rule_editor_window_created)
    .on_window_geometry(|_, _, _| {
        rule_editor_geometry_changed();
        false
    })
    .on_close(|s, _| {
        if !s.is_placeholder {
            s.rule_editor_window_closed();
        }
    });

    // Sincronizar's Procurar pasta: a pane of the explorer in a window of its own.
    let picker_app = configure_aux_app(
        rune::App::new(AppSpec::<State> {
            min_size: Some((layout::BROWSE_MIN[0], layout::BROWSE_MIN[1])),
            families: initial.font.families(),
            poll: Some(poll_picker_window),
            on_key: Some(picker_window_key),
            ..AppSpec::new(t!("sync_ui.select_folder"), (layout::BROWSE[0], layout::BROWSE[1]), State::placeholder, picker_window_view)
        }),
        initial,
        enter_picker_turn,
        leave_picker_turn,
    )
    .on_window(picker_window_created)
    .on_window_geometry(|_, _, _| {
        picker_geometry_changed();
        false
    })
    .on_focus(|s, focused, _| {
        // Its pane is the active one while the window is in front.
        if focused && !s.is_placeholder && s.picker_shown && s.active != PICKER_PANE {
            s.main_active = s.active;
            s.active = PICKER_PANE;
        }
    })
    .on_close(|s, _| {
        if !s.is_placeholder {
            s.picker_window_closed();
        }
    });

    let (account, _) = main_app.window(rune::windows::WindowSpec::from_app("add-account", account_app));
    let (batch_rename, _) = main_app.window(rune::windows::WindowSpec::from_app("batch-rename", batch_rename_app));
    let (rule_editor, _) = main_app.window(rune::windows::WindowSpec::from_app("rule-editor", rule_editor_app));
    let (picker, _) = main_app.window(rune::windows::WindowSpec::from_app("sync-picker", picker_app));
    AuxHandles { account, batch_rename, rule_editor, picker }
}
