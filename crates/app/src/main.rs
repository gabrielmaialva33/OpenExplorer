//! Open Explorer: two panes side by side, each showing the local disk, a simulated drive or a
//! connected Google Drive account.
//!
//! Drive calls block, so they run on background threads that send a [`Msg`] back and wake the
//! window; `poll` applies it.

// A release build opens as a window alone on Windows, with no console behind it; a debug build
// keeps the console, for what it prints.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod accounts;
mod actions;
mod address;
mod anim;
mod archive;
mod autoscroll;
mod b2;
mod batch_rename;
mod box_cloud;
mod cache;
mod caches;
mod cli;
mod compare;
mod compare_zoom;
mod conflict;
mod downloads;
mod dropbox;
mod encrypted;
#[cfg(windows)]
mod dragout;
mod dnd;
#[cfg(windows)]
mod dragwheel;
mod expand;
mod finder;
mod history;
mod icons;
mod jump_list;
mod keyboard;
mod keystore;
mod lasso;
mod layout;
mod layouts;
mod licenses;
mod local_watch;
mod media_probe;
mod media_rename;
mod mega;
mod miller;
mod model;
mod mounts;
mod network;
mod notify_badge;
mod onedrive;
mod open_with;
mod opened;
mod ops;
mod pane;
mod pane_keys;
mod pascal_editor;
mod settings;
mod showcase;
mod sharing;
mod places;
mod plugin_catalog;
mod plugins;
mod power;
mod preview;
mod preview_office;
mod preview_pdf;
mod preview_svg;
mod preview_text;
mod preview_webp;
mod relay;
mod rule_editor;
mod runtime;
mod rules_meta;
mod rules_rename;
mod rules_script;
mod rules_ui;
mod s3;
mod scenes;
mod scroll_anchor;
mod scrollbars;
mod seafile;
mod servers;
mod services;
mod shell_new;
mod sidebar;
mod sync;
mod sync_ui;
mod sysicons;
mod tabs;
mod tasks;
mod tasks_os;
mod tasks_ui;
mod tips;
mod telegram;
mod thumbnails;
mod transfers;
mod tray;
mod tray_memory;
mod tree;
mod tree_bookmarks;
mod undo;
mod updater;
mod uploads;
mod uri_scheme;
mod ui;
mod watch;
#[cfg(windows)]
mod win_preview;
mod window_place;
mod windows;
mod work;

#[cfg(test)]
mod tests;

#[cfg(windows)]
pub(crate) use dnd::{drive_drag_at, drive_drag_ended};
pub(crate) use dnd::{
    DropPlan, DropRow, DriveMap, drag_item, drag_scrolled, dragged_away, dragged_ids,
    drop_feedback, drop_note, drop_plan, drop_row_of, dropped, dropped_into, folder_drop_feedback,
    folder_drop_hover, landing_plan, paths_for, refresh_drive_map, silent_drop_refuse,
    watch_dragged,
};
#[cfg(test)]
pub(crate) use dnd::{Landing, Spot, drop_map, folder_drop_plan};
pub(crate) use pane::{
    AccountRef, adapt, adapt_shown, ask_quota, browser_key_in_window, cancel_picker_with_scroll,
    changed_here, click, close_active_tab_with_scroll, close_tab_with_scroll, computer_changed,
    connect_with, disconnect, drop_stale_rename, drop_tab_with_scroll, drive_task, drive_task_two,
    entry_of, folder_in, go_back, go_forward, go_up, handle_plugin_action, is_sync_listing,
    keep_drive, list, load, local_changed, move_tab_to_pane_with_scroll, name_shared_drives,
    navigate, new_tab_with_scroll, open, open_account_in_pane, open_behind, open_drive, pane_key,
    placed, refresh, refresh_all_quotas, refresh_with_scroll, rename_focused, row_key,
    select_tab_with_scroll, set_main_tab, set_pane_layout, set_sort, set_sort_exact,
    set_view_mode, set_view_size, side_button, side_button_in_window, step_tab_with_scroll, switch,
    sync_plugin_roots,
};
#[cfg(test)]
pub(crate) use pane::{checks, make_drive_origin};
pub(crate) use pane_keys::{key, main_key_capture, reveal};
#[cfg(test)]
pub(crate) use pane_keys::pane_keys_anywhere;
pub(crate) use runtime::{
    background, bring_into_view, catch_panic, fail, main_focus, main_image_gpu_budget,
    main_memory_warning, main_network, main_power, poll, poll_wait,
};
#[cfg(test)]
pub(crate) use scenes::{
    plugins_flatten_confirm_scene, plugins_options_scene, plugins_permissions_scene,
    plugins_settings_scene, plugins_transfer_confirm_scene, tone_wav,
};
pub(crate) use windows::{
    AuxWindow, enter_main_turn, init, init_cli, leave_main_turn, setup, shell_new_icon_keys,
};
#[cfg(test)]
pub(crate) use windows::{account_window_options, enter_turn, leave_turn, poll_picker_window};

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender};

use openexplorer_gdrive::store::StoredAccount;
use openexplorer_gdrive::{Drive, Quota};
use openexplorer_i18n::tr;
#[cfg(test)]
use rune::Mods;
use rune::{AppSpec, Waker};

use layout::{MAX_PANES, PICKER_PANE};
use model::{Entry, Location, MockDrive, Pane};

const ROW_H: f32 = 22.0;

/// An item created or renamed by a background job, waiting to be selected and scrolled into view
/// on `pane` when its [`Msg::Done`] arrives.
pub(crate) struct PendingReveal {
    pub(crate) pane: usize,
    pub(crate) loc: Location,
    pub(crate) id: String,
    pub(crate) name: String,
}

enum Msg {
    /// Part of a folder listing. `at`, on a Drive listing's last part: where in the change log
    /// it's valid (see [`cache::Pos`]).
    Listed { pane: usize, request: u64, part: Part, result: Result<Vec<Entry>, String>, at: Option<cache::Pos> },
    /// Part of an inline-expanded subfolder listing in Details view.
    ExpandListed { pane: usize, moves: u64, key: String, request: u64, part: Part, result: Result<Vec<Entry>, String> },
    /// Part of a Miller column listing in Columns view.
    MillerListed { pane: usize, moves: u64, col: usize, request: u64, part: Part, result: Result<Vec<Entry>, String> },
    /// The change log proved the cached listing pane `pane` shows still stands: no need to read
    /// the folder again. It's kept as `listing`, valid at its new position.
    Unchanged { pane: usize, request: u64, listing: cache::Listing },
    LoggedIn { pane: usize, attempt: u64, result: Result<(StoredAccount, Arc<Drive>), String> },
    /// An account a background job had to open, for `poll` to keep (see [`AccountRef::open`]).
    Opened { email: String, drive: Arc<Drive> },
    /// The folders of tree node `id`, read on a thread or from Drive.
    /// `hidden`: the Exibir arquivos ocultos the folders were read with, where it matters.
    TreeKids { id: tree::NodeId, hidden: Option<bool>, result: Result<Vec<tree::Node>, String> },
    /// The Adicionar servidor dialog's login check `attempt` ended; `secret` is the password to
    /// keep with the server (`None`: the one stored).
    ServerChecked { attempt: u64, result: Result<openexplorer_remote::Server, openexplorer_remote::Refusal>, secret: Option<String> },
    /// Computers for Rede; `done` once the network search ended.
    Servers { found: Vec<String>, done: bool },
    /// The system says a disk was mounted or removed (see [`mounts::watch`]).
    DrivesMoved,
    /// The disks' names, as the system shows them (see [`mounts::names`]).
    DriveNames(Vec<(PathBuf, String)>),
    /// A disk's size and free space, or `None` when it didn't say (see [`tree::read_space`]).
    DiskSpace(PathBuf, Option<mounts::DiskSpace>),
    /// A file operation finished: reload the panes showing `reload`, and say how it went.
    Done { reload: Vec<Location>, result: Result<String, String> },
    /// A Drive job moved, copied, replaced or renamed one item, as Google just answered: the panes
    /// showing those folders, and the listings kept of them, take it at once (see [`placed`]).
    Placed(Box<actions::Placed>),
    /// Source items removed together at the end of a Drive move batch (see [`pane::remove_many`]).
    LeftMany(Vec<(Location, String)>),
    /// A Drive job's folders, every change of which the panes took as it happened (see
    /// [`placed`]): the [`Msg::Done`] that follows doesn't read them again.
    Settled(Vec<Location>),
    /// An item created or renamed by a background job, to select and scroll into view on
    /// `pane` when its [`Msg::Done`] arrives (so `bring_into_view` never drops it while the
    /// job is still finishing or before the reload starts).
    RevealOnDone(PendingReveal),
    /// Something Propriedades number `id` was waiting for.
    Prop { id: u64, update: actions::PropUpdate },
    /// Windows' icon for a file type, a folder or a drive.
    Icon { key: sysicons::IconKey, rgba: Option<sysicons::IconBitmaps> },
    /// A transfer worker hit an existing destination item and is waiting for the user's choice.
    Conflict(Box<conflict::Prompt>),
    /// A community plugin requested a local move confirmation dialog.
    PluginMove(Box<plugins::MovePrompt>),
    /// A community plugin requested a Google Drive upload/move confirmation dialog.
    PluginTransfer(Box<plugins::TransferPrompt>),
    /// An account's storage, for the status bar.
    Quota { email: String, result: Result<Quota, String> },
    /// What changed in `email`'s Drive since it was last asked (see [`watch`]).
    Changes { email: String, result: Result<watch::Fetched, String> },
    /// Something the Compartilhar dialog for Drive item `item` was waiting for.
    Share { item: String, update: sharing::Update },
    /// What Copiar link found out about an item's access.
    Link(sharing::LinkAnswer),
    /// The answer of a search of the computer for pane `pane`.
    Found { pane: usize, request: u64, result: Result<Vec<Entry>, String>, info: finder::Info },
    /// Where pane `pane` goes (Mostrar na pasta, the address), looked up when it had made
    /// `moves` moves (see [`model::Pane::moves`]).
    Reached { pane: usize, moves: u64, result: Result<address::Reached, String> },
    /// An action that can be undone ended, or an undo did (see [`undo::arrived`]).
    Undo(undo::Answer),
    /// The mouse wheel turned during a drag of files over a pane, 120 a notch, positive away
    /// from the user (see `dragwheel`).
    #[cfg(windows)]
    DragWheel { delta: i32 },
    /// Something background work on a MEGA account brought back.
    Mega(mega::Answer),
    Dropbox(dropbox::Answer),
    /// Something background work on a B2 key brought back.
    B2(b2::Answer),
    /// Something background work on a Box account brought back.
    Box(box_cloud::Answer),
    /// Something background work on a OneDrive account brought back.
    OneDrive(onedrive::Answer),
    /// Something background work on a Telegram account brought back.
    Telegram(telegram::Answer),
    /// Something background work on an S3 account brought back.
    S3(s3::Answer),
    /// Something background work on a Seafile account brought back.
    Seafile(seafile::Answer),
    /// Something background work on an encrypted folder brought back.
    Encrypted(encrypted::Answer),
    /// What the caches take, measured or cleared for Opções › Cache.
    Caches(caches::Answer),
    /// Background progress or result from folder synchronization.
    Sync(sync::Answer),
    /// Executar agora on a scheduled task (see [`tasks::run_now`]).
    RunTask { id: String },
    /// Parar on a scheduled task's run under way (see [`tasks::stop`]).
    StopTask { id: String },
    /// Progress or the end of a scheduled task's run.
    Task(tasks::Answer),
    /// Background TMDB / TVDB search, episode list or poster cover for batch rename.
    Media(media_rename::Answer),
    /// What the system said of opening the app at login, after Abrir com o sistema changed
    /// (`error` when the change failed) or as the app started.
    LoginItem { status: rune::LoginItemStatus, error: Option<String> },
    /// Installing the search service ended: search again in the panes `reload` shows.
    Installed { reload: Vec<Location>, result: Result<String, String> },
    /// A drag of Drive items `ids` out of pane `from` ended.
    #[cfg(windows)]
    DragEnded { from: usize, groups: Vec<(Location, Vec<Entry>)>, ended: dragout::Ended },
    /// A drag of Drive or server items moved over the main window to `at` (window points), or
    /// off it (`None`): what's under it scrolls with the wheel and near the edges.
    #[cfg(windows)]
    DriveDragAt { at: Option<(f32, f32)> },
    /// Built-in updater check, download progress or completion.
    Update(updater::Answer),
    /// Remote plugin catalog fetch or verified plugin install finished.
    PluginCatalog(plugin_catalog::Answer),
    /// Host navigate / open request emitted by `@openexplorer.navigate` or `@openexplorer.open`.
    PluginAction(Box<plugins::PluginAction>),
    /// Shared drive id -> name map learned when listing or searching a Drive account.
    /// An account's shared drives by id: their names, and what its role lets it do there.
    SharedDrives { email: String, names: HashMap<String, String>, roles: HashMap<String, openexplorer_gdrive::DriveCapabilities> },
    /// Partial account failures during a multi-account Google Drive search.
    DriveSearchWarnings { pane: usize, request: u64, warnings: Vec<(String, String)> },
    /// The bytes of image number `seq` for the preview (see [`preview::arrived`]), or why not.
    Preview { seq: u64, result: Result<Vec<u8>, String> },
    /// Text file number `seq` for the preview, read and ready (see [`preview::arrived_doc`]),
    /// or why not.
    PreviewDoc { seq: u64, result: Result<preview_text::Doc, String> },
    /// Search results for text, Markdown or PDF preview `seq` under `search_id`.
    PreviewFind { seq: u64, search_id: u64, result: preview::FindResult },
    /// A background bookmark probe failed: mark bookmark missing and show `message`.
    #[allow(dead_code)]
    BookmarkMissing { id: String, message: String },
    /// A background bookmark probe succeeded: clear any missing state.
    #[allow(dead_code)]
    BookmarkOk { id: String },
    /// A background new-file creation finished (`entry_id` empty falls back to `name` for reveal).
    #[allow(dead_code)]
    NewFileDone { pane: usize, loc: Location, entry_id: String, name: String, res: Result<(), String> },
    /// What PDF number `seq`'s thread brought for the preview: its pages, or one drawn (see
    /// [`preview::arrived_pdf`]).
    PreviewPdf { seq: u64, got: preview_pdf::Got },
    /// The bytes of video or audio file number `seq` for the preview, ready for the player (see
    /// [`preview::arrived_media`]), or why not.
    PreviewMedia { seq: u64, result: Result<Arc<[u8]>, String> },
    /// Container metadata probed off the UI thread for preview item `seq`.
    PreviewMediaInfo { seq: u64, info: Option<media_probe::MediaMetadata> },
    /// Background `WaveformBuilder` job started for audio preview `seq`.
    PreviewWaveform { seq: u64, result: Result<rune::WaveformJob, ()> },
    /// A streaming media source opened for video or audio file number `seq` (see
    /// [`preview::arrived_stream`]), or why not.
    PreviewStream { seq: u64, result: Result<rune::MediaStream, String> },
    /// An Office document downloaded to a temporary file for Quick Look preview.
    PreviewOffice { seq: u64, result: Result<preview_office::TempOfficeFile, String> },
    /// Background file fetch / diff result for the Compare modal.
    CompareLoaded { seq: u64, result: Result<compare::CompareLoaded, String> },
    /// Background WebP file export completed.
    WebpSaved { seq: u64, path: PathBuf, result: Result<(), String> },
    /// Background WebP (+ optional PNG fallback) encoding completed for clipboard copy.
    WebpReadyForCopy { seq: u64, result: Result<(Vec<u8>, Option<Vec<u8>>), String> },
    /// Native print job started from Quick Preview finished.
    #[cfg(not(target_os = "macos"))]
    PreviewPrinted { seq: u64, result: Result<rune::PrintOutcome, String> },
    /// OS-registered "New" file templates discovered off the UI thread at startup.
    ShellNewLoaded(Vec<shell_new::NewTemplate>),
    /// Background creation of a local file from an OS-registered template finished.
    TemplateCreated { pane: usize, loc: Location, result: Result<shell_new::CreatedTemplate, String> },
}

/// Which submenu inside the pane right-click context menu is currently open, if any.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextSub {
    New,
    Sort,
    Extract,
    More,
    MoreNew,
}

/// Which part of a listing a [`Msg::Listed`] is.
#[derive(Clone, Copy, PartialEq)]
enum Part {
    /// A listing saved by an earlier run, shown while the fresh one loads.
    Cached,
    /// Fresh entries. `first` replaces what the pane shows, later pages add to it; `more` says
    /// another page is on its way.
    Page { first: bool, more: bool },
}

impl Part {
    const WHOLE: Part = Part::Page { first: true, more: false };
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MainTab {
    #[default]
    Explore,
    Accounts,
    Sync,
    Tasks,
}

struct State {
    main_tab: MainTab,
    view_menu_open: bool,
    /// The title bar's ⋯ menu (Opções › Experimental › File explorer mode) is open.
    more_menu_open: bool,
    /// Which pane's view-mode dropdown menu is currently open, if any.
    view_mode_menu: Option<usize>,
    /// Which pane's `+ New` toolbar dropdown menu is currently open, if any.
    pane_new_menu: Option<usize>,
    /// Which pane's `Sort` toolbar dropdown menu is currently open, if any.
    pane_sort_menu: Option<usize>,
    /// Which pane's Drive search scope dropdown is currently open, if any.
    search_scope_menu: Option<usize>,
    /// Selected Drive search scope per pane.
    search_scope: [model::DriveSearchScope; MAX_PANES],
    /// Partial account errors for a multi-account Drive search, per pane.
    drive_search_warnings: [Vec<(String, String)>; MAX_PANES],
    /// Cached shared drive `id -> name` per connected Google Drive account.
    shared_drive_names: HashMap<String, HashMap<String, String>>,
    /// What each account's role lets it do in each of its shared drives, for copies and moves
    /// between accounts done on Google's side (see `actions::drive_acting`).
    shared_drive_roles: HashMap<String, HashMap<String, openexplorer_gdrive::DriveCapabilities>>,
    /// Number of columns per pane in icon-grid view modes (updated from viewport width).
    grid_cols: [usize; MAX_PANES],
    /// Number of rows per column in multi-column List view mode (updated from viewport height).
    list_rows: [usize; MAX_PANES],
    accounts_filter: Option<servers::Provider>,
    /// The account card under the pointer in Contas, which shows its edit and remove buttons.
    accounts_hovered: Option<String>,
    accounts_search: rune::TextEdit,
    sync: sync::SyncState,
    /// Agendar: the scheduled tasks and the editor of one. Boxed: its fields' states are large,
    /// and the state is moved on the stack.
    tasks: Box<tasks_ui::TasksUi>,
    panes: [Pane; MAX_PANES],
    tabs: [tabs::PaneTabs; MAX_PANES],
    /// Whether each pane's left folder tree is shown.
    show_tree: [bool; MAX_PANES],
    /// The context menu: the pane it was opened in and where.
    menu: Option<(usize, rune::PointerPress)>,
    /// Which submenu inside `menu` is currently open, if any.
    menu_sub: Option<ContextSub>,
    /// Cached disabled reason for archive extraction when `menu` opened on a local archive.
    menu_extract_disabled_reason: Option<String>,
    /// OS-registered "New" file templates (seeded with a `.txt` fallback, refreshed off-thread).
    shell_new_templates: Vec<shell_new::NewTemplate>,
    /// The tree's right-click menu: pane, node, whether it's open, whether it's empty, and where.
    tree_menu: Option<(usize, tree::Node, bool, bool, rune::PointerPress)>,
    /// Floating modeless "Customize sidebar" panel state: pane, position, and active header drag.
    sidebar_customize: Option<sidebar::CustomizePanel>,
    /// Right-click menu on a sidebar section header: pane, section, and pointer position.
    sidebar_section_menu: Option<(usize, sidebar::SidebarSection, rune::PointerPress)>,
    /// Active drag-to-reorder state for an item in `Places` (`NodeId::Pinned` or `NodeId::Place`).
    place_drag: Option<sidebar::PlaceDrag>,
    /// Active drag-to-reorder state for a section row inside `Customize sidebar`.
    section_drag: Option<sidebar::SectionDrag>,
    /// Active drag-to-reorder state for a section header directly in the sidebar tree.
    sidebar_section_drag: Option<sidebar::SidebarSectionDrag>,
    /// Last laid-out rects of draggable sidebar `Places` items and section headers (`(pane, key)`).
    sidebar_drag_rects: HashMap<(usize, String), [f32; 4]>,
    /// Folders being renamed that a pane or a tab is in: the folder they're in, the folder and
    /// its new place. When the rename's reload of that folder comes back done, the panes and
    /// tabs inside move with it.
    renamed: Vec<(Location, Location, Location)>,
    /// A rectangle selection being dragged out in a file list.
    lasso: Option<lasso::Lasso>,
    /// Where each pane's file list viewport is and how far it's scrolled, for the rectangle
    /// selection and the menu the keyboard opens.
    views: [lasso::Viewport; MAX_PANES],
    /// Folders whose panes already show a Drive job's every change ([`Msg::Settled`]), until
    /// that job's [`Msg::Done`].
    settled: Vec<Location>,
    /// Folders a pane was still reading when a Drive job's change arrived ([`Msg::Placed`]):
    /// that reading may predate the change, so the next [`Msg::Done`] reads them again.
    relist: Vec<Location>,
    /// Items created or renamed by background jobs, promoted to `Pane::reveal` on [`Msg::Done`].
    pub(crate) pending_reveals: Vec<PendingReveal>,
    /// Where each pane is in the window, in points: a drag of Drive or server items, which
    /// Rune's drop routing doesn't see, is let go over the one it lands in.
    #[cfg_attr(not(windows), allow(dead_code))]
    pane_rects: [[f32; 4]; MAX_PANES],
    /// Smooth Ctrl+wheel / pinch zoom state for each pane's file list.
    zoom: [anim::ZoomState; MAX_PANES],
    /// Gliding keyboard selection highlight for each pane.
    kbd_sel: [anim::KeyboardSel; MAX_PANES],
    /// Fading marquee/lasso rectangle after mouse release.
    lasso_fade: Option<anim::LassoFade>,
    /// Smooth row reorder glide when sorting a pane's file list.
    row_reorder: [anim::RowReorder; MAX_PANES],
    /// Active header column drag-to-reorder state.
    col_drag: Option<anim::ColDrag>,
    /// A tab being dragged along its strip or to another pane's (see `tabs::TabDrag`).
    tab_drag: Option<tabs::TabDrag>,
    /// Where each pane's tabs and tab strip are, by pane and tab id, as their strips last laid
    /// out: what a dragged tab is measured against.
    tab_rects: HashMap<(usize, u64), [f32; 4]>,
    strip_rects: [[f32; 4]; MAX_PANES],
    /// Each strip's "+", and in file explorer mode the title bar's ends a dragged tab keeps
    /// clear of (see `tabs::TabDrag`). Only a drag reads them.
    plus_rects: [[f32; 4]; MAX_PANES],
    title_clear: [[f32; 4]; 2],
    /// Tabs closed in this window, newest last, for Reopen closed tab (Ctrl+Shift+T).
    closed_tabs: Vec<tabs::ClosedTab>,
    /// A tab's right-click menu: its pane, its id and where it opened.
    tab_menu: Option<(usize, u64, rune::PointerPress)>,
    /// The tab whose name is being typed (Rename tab): its pane, its id and the field.
    tab_rename: Option<(usize, u64, rune::TextEdit)>,
    /// The tab pressed last, until a press in its pane's list or tree: F2 then renames it, not
    /// the selected file.
    tab_armed: Option<(usize, u64)>,
    dialog: Option<actions::Dialog>,
    /// The window was asked to close while transfers ran: Fechar o Open Explorer? shows over
    /// everything, the dialog under it untouched (see [`actions::close_requested`]).
    quit_asked: bool,
    /// The question came from quitting the whole app (macOS: ⌘Q, Encerrar in the Dock, logging
    /// out), not from closing the window: Fechar mesmo assim then quits it.
    quit_app: bool,
    /// Linux: a menu Rune asks for (a text field's Recortar, Copiar, Colar), drawn in the window
    /// as the system draws none there.
    popup: Option<rune::PopupMenuRequest>,
    /// The same for the account window (Registrar conta), which shares this state.
    account_popup: Option<rune::PopupMenuRequest>,
    /// The window opened with the Acrylic background (Opções > Experimental): its page and the
    /// panes' folder trees show the material. Set at start, as the window's transparency is.
    acrylic: bool,
    /// Transfer conflict prompts waiting for the active dialog to close.
    conflict_waiting: std::collections::VecDeque<conflict::Prompt>,
    /// Plugin move confirmations waiting for the active dialog to close.
    plugin_move_waiting: std::collections::VecDeque<plugins::MovePrompt>,
    /// Plugin Drive upload/move confirmations waiting for the active dialog to close.
    plugin_transfer_waiting: std::collections::VecDeque<plugins::TransferPrompt>,
    /// Active Google Drive folder picker opened by `@openexplorer.pickFolder`.
    plugin_browse: Option<Box<plugins::PluginBrowse>>,
    /// The name typed in Renomear or Nova pasta, or the e-mail typed in Compartilhar.
    name_edit: rune::TextEdit,
    /// The item being renamed in place, and its pane.
    renaming: Option<(usize, Entry)>,
    /// Parent folder of the item being renamed in place, when nested (expanded Details or Miller).
    pub(crate) renaming_loc: Option<Location>,
    /// Row key of the item being renamed in place when nested in expanded Details.
    pub(crate) renaming_key: Option<String>,
    /// Each pane's search field.
    search: [rune::TextEdit; MAX_PANES],
    /// Each pane's path bar while it's a field to type an address in.
    address: [Option<rune::TextEdit>; MAX_PANES],
    /// The addresses reached and searches run, which ↑ and ↓ bring back in those fields.
    history: history::History,
    /// Adaptive layout's memory: each folder's layout given by hand.
    layouts: layouts::Layouts,
    /// The pane and its layout as a drag of the Size slider began, so its release keeps a size
    /// only when the drag changed it (a press on the knob, or Esc, hands back the old one).
    size_from: Option<(usize, model::ViewMode)>,
    /// The path bar's right-click menu: the pane it was opened in and where.
    address_menu: Option<(usize, rune::PointerPress)>,
    /// The address field's right-click menu while it is edited (Recortar, Copiar, Colar…): the
    /// pane and where. The field stays open while it shows.
    address_field_menu: Option<(usize, rune::PointerPress)>,
    /// Each local pane's field as last seen, and when it may be searched: typing searches the
    /// computer once the keys stop for a moment.
    typed: [(String, f64); MAX_PANES],
    /// The words each pane last searched the computer for.
    searched: [String; MAX_PANES],
    /// What the index said with each pane's search results.
    found: [Option<finder::Info>; MAX_PANES],
    /// The search service is being installed.
    installing_finder: bool,
    /// When each pane's search of the computer is asked again, while a disk is still being read
    /// or the service is starting (0: not).
    found_again: [f64; MAX_PANES],
    /// Counts Propriedades dialogs, to tell their background answers apart.
    props_seq: u64,
    /// What Copiar or Recortar picked up.
    clip: Option<actions::Clip>,
    /// Extra `(parent, entries)` groups when Copy/Cut spans multiple expanded folders.
    pub(crate) clip_extra: Vec<(Location, Vec<Entry>)>,
    /// What Desfazer can take back, and Refazer do again.
    undo: undo::History,
    /// Each pane's tree width, which its splitter changes.
    layout: layout::Layout,
    /// The disks "Este Computador" lists, read at start and again when the system says one
    /// was mounted or removed, or the window gets the focus back.
    local_drives: Vec<(PathBuf, model::DriveKind)>,
    /// The disks' names as the system shows them ("AltMount (\\server) (X:)"), read in the
    /// background; a disk not in it shows by its kind (see [`mounts::names`]).
    drive_names: HashMap<PathBuf, String>,
    /// A names job runs, and another is due once it ends (see [`tree::read_drive_names`]).
    names_asking: bool,
    names_again: bool,
    /// Each disk's size and free space, read in the background (see [`tree::read_space`]); a
    /// disk not in it shows an empty bar.
    disk_space: HashMap<PathBuf, mounts::DiskSpace>,
    /// The disks whose space is being read: one at a time each, so a network disk whose server
    /// doesn't answer holds one thread, never more.
    space_asking: HashSet<PathBuf>,
    /// The cloud accounts the user left out of Este Computador's Clouds.
    drives_shown: tree::DrivesShown,
    /// The desktop and the user's folders, read at start.
    places: places::Places,
    /// What each pane's tree has open, and the folders read for it.
    tree: tree::Tree,
    /// Each pane's current listing request, bumped by every load: `poll` drops answers for an
    /// older one, and the listing thread stops fetching pages once the pane has moved on.
    live: [Arc<AtomicU64>; MAX_PANES],
    /// Monotonic request id counter for inline-expanded subfolder listings.
    pub(crate) expand_req: AtomicU64,
    /// Monotonic request id counter for Miller column listings.
    pub(crate) miller_req: AtomicU64,
    /// Pending spring-loaded folder expand during drag-and-drop hover.
    pub(crate) spring_load: Option<expand::SpringLoad>,
    cache: cache::Cache,
    mock: MockDrive,
    accounts: Vec<StoredAccount>,
    /// The FTP, SFTP and WebDAV servers added.
    servers: servers::Servers,
    /// Connected accounts by e-mail, made on first use.
    drives: HashMap<String, Arc<Drive>>,
    /// Each account's storage, asked for when its pane first opens and again after changes
    /// there: `None` while the first answer is on its way, or when it failed.
    quotas: HashMap<String, Option<Quota>>,
    /// Each account's place in its Drive change log, which keeps the panes current.
    watch: HashMap<String, watch::Watch>,
    /// The login waiting for the browser, numbered from `logins`. Clicking again starts a new
    /// one; an older attempt's error is then dropped, its success still kept.
    login: Option<u64>,
    logins: u64,
    active: usize,
    /// The start of a name typed in a list, to reach it.
    typeahead: keyboard::Typeahead,
    /// How many rows each pane's list shows, for Page Up and Page Down (0 before its layout).
    page_rows: [usize; MAX_PANES],
    /// The pane a drag started in and the files it carried, so a drop back on the same pane
    /// is ignored (the drop can arrive after the drag's end).
    last_drag: Option<(usize, Vec<PathBuf>)>,
    /// Files dragged out of a pane that another program may still take away (Explorer moves what
    /// it takes itself, often after the drag ended, and says nothing moved): the pane, the files
    /// and until when they're looked for. Nothing here watches a folder, so the pane is read
    /// again once one is gone.
    drag_left: Option<(usize, Vec<PathBuf>, f64)>,
    /// The reason a pane gave the status bar for refusing a drag over it, taken back as the drag
    /// leaves.
    drop_note: Option<String>,
    /// The folder row a file drag is over and would land in, lit as a pane is when the drag
    /// is over its folder.
    drop_row: Option<DropRow>,
    /// The folder row under a drag's pointer after the list or tree last scrolled under it (see
    /// `drag_scrolled`).
    drag_under: Option<DropRow>,
    /// A drag of Drive or server items under way: the map its pointer reads, shared with the
    /// drag's loop and made again when what the panes show changes (see `refresh_drive_map`).
    drive_map: std::rc::Rc<std::cell::RefCell<Option<DriveMap>>>,
    /// A drag of files over a pane, which scrolls its list or tree near their edges, and where
    /// each pane's list and tree are and how far they've scrolled.
    autoscroll: Option<autoscroll::Drag>,
    edges: [autoscroll::Pane; MAX_PANES],
    /// Sleep, wake and the screen lock, as the system tells them (see `power.rs`).
    power: power::Power,
    /// What the last action said ("Copiado: 3 itens.", an error...), shown for a few seconds
    /// in a notice at the bottom right.
    status: String,
    /// The message the notice was last started for, and the active stacked toasts.
    status_seen: String,
    notices: runtime::Notices,
    /// The error `status` shows, when it shows one: a screen reader says it at once rather
    /// than when it's idle. Kept as the text, so a later message isn't taken for an error.
    status_alert: String,
    /// The app clock at the last frame.
    now: f64,
    temp: PathBuf,
    inbox: Receiver<Msg>,
    outbox: Sender<Msg>,
    waker: Option<Waker>,
    /// What the user picked in Opções.
    settings: settings::Settings,
    /// Shared concurrency caps across all upload and download batches.
    upload_slots: Arc<work::Slots>,
    download_slots: Arc<work::Slots>,
    /// Separate single-job FIFO lanes for local, Drive, server, and relay transfers.
    transfer_lanes: work::Lanes,
    /// Optional cap on concurrent local copy threads (set by CLI `--transfers`).
    local_transfers_cap: Option<usize>,
    /// True in headless CLI mode: skips GUI-only `poll` work (icons, animations, transfer live
    /// refreshes) and pane reloads on `Msg::Done`.
    headless: bool,
    /// Copies and moves under way, each with its bar.
    transfers: Vec<transfers::Transfer>,
    /// Source items currently queued or moving, dimmed in their source pane until the move ends.
    moving: Vec<transfers::Moving>,
    /// Bumped whenever `moving` changes so virtualized file lists re-render dimmed state.
    moving_version: u64,
    /// The transfer queue's right-click menu: the row it was opened on, and where.
    transfer_menu: Option<(Option<Arc<ops::Progress>>, rune::PointerPress)>,
    /// How many rows were still waiting or running at the last frame.
    transfers_live: usize,
    /// The looks and row identities the transfer queue was last built with: while they stay, its
    /// live values are enough (see [`transfers::refresh`]).
    queue_looks: Vec<(usize, transfers::Look)>,
    /// Bumped whenever `queue_looks` changes so virtualized queue rows rebuild.
    queue_version: u64,
    /// The queue's foot, as live values.
    queue_totals: transfers::Totals,
    /// Windows' own icons, as Explorer shows them.
    icons: sysicons::SysIcons,
    /// Remote TMDB / TVDB poster covers decoded asynchronously for batch rename.
    posters: media_rename::PosterStore,
    /// The listing version each pane's icons were last asked for.
    icons_for: [u64; MAX_PANES],
    /// When the local folders the panes show are next checked for changes (see
    /// [`local_changed`]).
    local_check_at: f64,
    /// Native real-time watcher for visible local folders (see [`local_watch`]).
    local_watch: local_watch::LocalWatch,
    /// State of the independent "Registrar conta" window when open.
    account_form: Option<Box<servers::Form>>,
    main_win: Option<rune::AppHandle<State>>,
    tray: Option<rune::Tray>,
    /// What the system last said of opening the app at login (Opções › Geral › Abrir com o
    /// sistema); None before it answers.
    login_item: Option<rune::LoginItemStatus>,
    /// The last change of Abrir com o sistema failed (why is in the log).
    login_item_error: bool,
    main_dirty: bool,
    account_aux: AuxWindow,
    account_dirty: bool,
    /// Whether the account window was last asked to show (and not closed since).
    account_shown: bool,
    /// Whether the account window's title says Editar conta (`Some(true)`) or Registrar conta.
    account_titled: Option<bool>,
    /// State of the independent "Renomear em massa" window when open.
    batch_rename: Option<Box<batch_rename::BatchRename>>,
    pub(crate) rules_sortable: rune_kit::SortableState,
    batch_rename_aux: AuxWindow,
    batch_rename_dirty: bool,
    batch_rename_shown: bool,
    rule_editor_aux: AuxWindow,
    rule_editor_dirty: bool,
    rule_editor_shown: bool,
    /// Sincronizar's Procurar pasta window, which shows pane [`layout::PICKER_PANE`].
    picker_aux: AuxWindow,
    picker_dirty: bool,
    picker_shown: bool,
    /// The title Procurar pasta's window was given, which names the side it chooses for.
    picker_title: Option<String>,
    /// The main window's active pane, given back when Procurar pasta's stops being the active one.
    main_active: usize,
    /// `dialog` was opened from Procurar pasta's window, which draws it.
    dialog_in_picker: bool,
    is_placeholder: bool,
    /// Built-in updater state (latest release, download progress, staged file).
    updater: updater::UpdateState,
    /// The image preview, open with Space on an image (see [`preview`]).
    preview: Option<preview::Lightbox>,
    /// Its zoom, which Rune's preview reads and changes.
    preview_zoom: rune_kit::ImageZoom,
    /// What every preview shares: the decoder and which image was asked for last.
    previews: preview::Previews,
    /// Taskbar/Dock active transfer badge and desktop notification tracker.
    notify: notify_badge::Tracker,
    /// Grid view local photo and video thumbnail cache and demand tracker.
    thumbs: thumbnails::ThumbStore,
    /// Active visual image/text comparison modal (rendered above dialogs).
    compare: Option<compare::CompareModal>,
    /// Opções' Licenças de terceiros, open over it (see [`licenses`]).
    licenses: Option<licenses::Licenses>,
    /// Loaded community JS plugins (`plugins/<id>/init.js`).
    plugins: plugins::Plugins,
    plugin_catalog: plugin_catalog::CatalogStore,
    /// Tray / minimized GPU & cache trim idle timer (`R1.1`).
    tray_memory: tray_memory::TrayMemoryState,
    /// Left navigation tree pinned folders and recent files.
    #[allow(dead_code)]
    bookmarks: tree_bookmarks::TreeBookmarks,
    /// Bookmark IDs that failed to resolve during this session (missing/unavailable).
    #[allow(dead_code)]
    missing_bookmarks: std::collections::HashSet<String>,
    /// Last clipboard text set via `copy_and_say` (for deterministic tests).
    #[cfg(test)]
    #[allow(dead_code)]
    pub last_copied: Option<String>,
}

/// Receipt or error passed via `--update-receipt` / `--update-error` on relaunch after an update.
static STARTUP_UPDATE_NOTICE: std::sync::Mutex<Option<Result<String, String>>> = std::sync::Mutex::new(None);

/// Whether Windows has shown Mica behind the main window at least once: then a moment without it
/// is a request still on its way, not a refusal.
pub(crate) static MICA_SEEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The argument the system opens the app with at login (Opções › Geral › Abrir com o sistema).
pub(crate) const AUTOSTART: &str = "--autostart";
/// The system opened the app at login (`--autostart`): its tasks at login run once.
static AUTOSTARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The app shows a scene (`--scene NAME`), also opened in a window: its sample data stands in for
/// the user's, so nothing runs their tasks, takes the tasks' lock or registers the app at login.
static IN_SCENE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether the app shows a scene (see [`IN_SCENE`]).
pub(crate) fn in_scene() -> bool {
    IN_SCENE.load(Ordering::Relaxed)
}

/// The command line without [`AUTOSTART`], and whether it had it: Rune doesn't read it.
fn take_autostart(args: Vec<String>) -> (Vec<String>, bool) {
    let had = args.iter().any(|a| a == AUTOSTART);
    (args.into_iter().filter(|a| a != AUTOSTART).collect(), had)
}

/// The argument Ctrl+N opens another window of the app with, followed by the folder it shows
/// when that's one on this computer.
pub(crate) const NEW_WINDOW: &str = "--new-window";
/// This copy is a window Ctrl+N opened ([`NEW_WINDOW`]), on that folder if it had one: it is
/// another copy of the program, as opening it twice is, which leaves the first copy's own to
/// it: no tray icon, no update installed at its start (the installer would close the first
/// copy), its window's place not kept nor taken (it would land on the first window).
static NEW_WINDOW_AT: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();

/// Whether this copy is a window Ctrl+N opened (see [`NEW_WINDOW_AT`]).
pub(crate) fn new_window() -> bool {
    NEW_WINDOW_AT.get().is_some()
}

/// A window opened by Ctrl+N: every pane on the folder it was opened on, the active pane kept
/// (switch() makes each pane the active one, and the last may not be shown).
fn open_panes_on(s: &mut State, dir: &std::path::Path) {
    let active = s.active;
    for p in (0..MAX_PANES).filter(|&p| p != PICKER_PANE) {
        switch(s, p, Location::Local(dir.to_path_buf()));
    }
    s.active = active;
}

/// The command line without [`NEW_WINDOW`] and the folder after it, and, when it had it, that
/// folder if it is one: Rune doesn't read them.
fn take_new_window(args: Vec<String>) -> (Vec<String>, Option<Option<PathBuf>>) {
    let Some(at) = args.iter().position(|a| a == NEW_WINDOW) else { return (args, None) };
    let mut rest = args;
    rest.remove(at);
    let folder = (at < rest.len() && !rest[at].starts_with("--")).then(|| PathBuf::from(rest.remove(at)));
    (rest, Some(folder.filter(|dir| dir.is_dir())))
}

/// What Ctrl+N starts this program with, for a window on `loc`: on the folder when it's one on
/// this computer whose name the command line can carry, else where the app starts.
fn new_window_args(loc: &Location) -> Vec<std::ffi::OsString> {
    let mut args = vec![NEW_WINDOW.into()];
    if let Location::Local(dir) = loc
        && dir.to_str().is_some_and(|d| !d.starts_with("--"))
    {
        args.push(dir.clone().into_os_string());
    }
    args
}

#[cfg(test)]
thread_local! {
    /// The windows Ctrl+N opened in a test, by their arguments: a test starts no program.
    static OPENED_WINDOWS: std::cell::RefCell<Vec<Vec<std::ffi::OsString>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Ctrl+N: another window of the app on pane `p`'s folder, as Explorer's Ctrl+N opens one on
/// the folder in view (see [`NEW_WINDOW_AT`]). Couldn't it start, the window says why.
fn open_new_window(s: &mut State, p: usize) {
    let loc = s.panes[p].loc.clone();
    open_window_on(s, &loc);
}

/// Another window of the app on `loc` (Ctrl+N, a tab's Open in new window): on the folder when
/// it's one on this computer, else where the app starts.
pub(crate) fn open_window_on(s: &mut State, loc: &Location) {
    let args = new_window_args(loc);
    #[cfg(test)]
    let started: std::io::Result<()> = {
        OPENED_WINDOWS.with(|w| w.borrow_mut().push(args));
        Ok(())
    };
    #[cfg(not(test))]
    let started = std::env::current_exe().and_then(|exe| std::process::Command::new(exe).args(args).spawn()).map(drop);
    if let Err(e) = started {
        s.status = tr!("main.couldnt_open_a_new_window", error = e);
    }
}

/// Rune's own labels in the interface's language; English keeps Rune's. macOS writes its menu
/// items in title case ("Selecionar Tudo", "Ocultar Outros"), Windows and Linux in sentence case
/// ("Selecionar tudo"): each gets its system's, macOS from the `_mac` keys.
fn rune_labels(label: rune::Label<'_>) -> Option<String> {
    rune_labels_on(label, cfg!(target_os = "macos"))
}

fn rune_labels_on(label: rune::Label<'_>, mac: bool) -> Option<String> {
    use openexplorer_i18n::{Key, key, text, tn};
    use rune::Label as L;
    if openexplorer_i18n::source() {
        return None;
    }
    let word = |key: Key| text(key).to_string();
    let pick = |sentence: Key, title: Key| text(if mac { title } else { sentence }).to_string();
    Some(match label {
        L::Cut => word(key!("rune.cut")),
        L::Copy => word(key!("rune.copy")),
        L::Paste => word(key!("rune.paste")),
        L::SelectAll => pick(key!("rune.select_all"), key!("rune.select_all_mac")),
        L::Undo => word(key!("rune.undo")),
        L::Redo => word(key!("rune.redo")),
        L::LearnSpelling => pick(key!("rune.learn_spelling"), key!("rune.learn_spelling_mac")),
        L::NoGuesses => pick(key!("rune.no_guesses"), key!("rune.no_guesses_mac")),
        L::Spellcheck => pick(key!("rune.spellcheck"), key!("rune.spellcheck_mac")),
        L::SpellcheckLanguages => pick(key!("rune.spellcheck_languages"), key!("rune.spellcheck_languages_mac")),
        L::Minimize => word(key!("rune.minimize")),
        L::Maximize => word(key!("rune.maximize")),
        L::Restore => word(key!("rune.restore")),
        L::Zoom => word(key!("rune.zoom")),
        L::Close => word(key!("rune.close")),
        L::BringAllToFront => pick(key!("rune.bring_all_to_front"), key!("rune.bring_all_to_front_mac")),
        L::StartDictation => pick(key!("rune.start_dictation"), key!("rune.start_dictation_mac")),
        L::EmojiAndSymbols => pick(key!("rune.emoji_and_symbols"), key!("rune.emoji_and_symbols_mac")),
        L::About(app) => tr!("rune.about_app", app),
        L::Services => word(key!("rune.services")),
        L::Hide(app) => tr!("rune.hide_app", app),
        L::HideOthers => pick(key!("rune.hide_others"), key!("rune.hide_others_mac")),
        L::ShowAll => pick(key!("rune.show_all"), key!("rune.show_all_mac")),
        L::Quit(app) => tr!("rune.quit_app", app),
        L::MoreNestedLines(n) => tn!("rune.more_nested_lines", n),
        L::OpenLink => pick(key!("rune.open_link"), key!("rune.open_link_mac")),
        L::CopyLink => pick(key!("rune.copy_link"), key!("rune.copy_link_mac")),
        L::SaveImageAs => pick(key!("rune.save_image_as"), key!("rune.save_image_as_mac")),
        L::CopyImage => pick(key!("rune.copy_image"), key!("rune.copy_image_mac")),
        L::CopyImageAddress => pick(key!("rune.copy_image_address"), key!("rune.copy_image_address_mac")),
        // Keycap words in shortcuts. Ctrl, Shift, Alt, Tab, Esc, Delete, Home, Page Up and the
        // like are printed so on Brazilian keyboards too, and stay as Rune has them.
        L::Key("Space") => word(key!("rune.key_space")),
        L::Key("Return") => word(key!("rune.key_return")),
        L::Key("Left") => word(key!("rune.key_left")),
        L::Key("Right") => word(key!("rune.key_right")),
        L::Key("Up") => word(key!("rune.key_up")),
        L::Key("Down") => word(key!("rune.key_down")),
        // Names screen readers read for rune-kit's controls (a text field's clear button, a
        // drawn menu, a spinner).
        L::Clear => word(key!("rune.clear")),
        L::CloseTab => pick(key!("rune.close_tab"), key!("rune.close_tab_mac")),
        L::Working => word(key!("rune.working")),
        L::NeedsAttention => word(key!("rune.needs_attention")),
        L::Unread => word(key!("rune.unread")),
        L::Failed => word(key!("rune.failed")),
        L::Loading => word(key!("rune.loading")),
        L::Search(None) => word(key!("rune.search")),
        L::Search(Some(what)) => tr!("rune.search_in", what),
        L::PreviousMatch => word(key!("rune.previous_match")),
        L::NextMatch => word(key!("rune.next_match")),
        L::NoMatches => word(key!("rune.no_matches")),
        L::MatchCount(current, total) => tr!("rune.match_count", current, total),
        L::ZoomIn => word(key!("rune.zoom_in")),
        L::ZoomOut => word(key!("rune.zoom_out")),
        L::ZoomToFit => pick(key!("rune.zoom_to_fit"), key!("rune.zoom_to_fit_mac")),
        L::ContextMenu => pick(key!("rune.context_menu"), key!("rune.context_menu_mac")),
        // A dictionary's or a menu's own name, other keycap words, and labels Rune adds later:
        // as Rune has them.
        _ => return None,
    })
}

fn main() {
    // Exclude CWD and PATH from flagless LoadLibraryW calls (such as Rune's optional runtime
    // `libheif` probe), leaving System32 and the application directory.
    #[cfg(windows)]
    // SAFETY: valid process-wide DLL search flags, set before any dynamic library is loaded.
    unsafe {
        use windows_sys::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, SetDefaultDllDirectories};
        SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_DEFAULT_DIRS);
    }
    // Where the sign-in secrets live (on Linux), before anything reads one: the command line
    // below does too.
    keystore::install();
    #[cfg(windows)]
    rune_update::win_install::cli::run_if_asked_with_product(
        || {
            Some(
                rune_update::win_install::ProductSpec::new(
                    "Open Explorer",
                    "io.github.openexplorer.desktop",
                    "openexplorer.exe",
                    env!("CARGO_PKG_VERSION"),
                )
                .with_scheme(uri_scheme::SCHEME),
            )
        },
        || Some(openexplorer_gdrive::config_dir()),
    );
    // `openexplorer index …`: this executable as the search service (Windows starts it so), no
    // window at all.
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == openexplorer_index::cli::ARG) {
        std::process::exit(openexplorer_index::cli::run(&args[1..]));
    }
    if cli::handles(&args) {
        std::process::exit(cli::run(&args));
    }
    // `openexplorer --warm-gpu-cache`: the setup runs it once, hidden, as the person who
    // installs. Direct3D keeps the compiled pipelines per user and per exe path, so the first
    // launch reaches the GPU as fast as later ones (Rune: 1 to 2 s sooner). No window.
    if args.first().is_some_and(|a| a == "--warm-gpu-cache") {
        std::process::exit(match rune::warm_gpu_cache() {
            Ok(()) => 0,
            Err(e) => {
                openexplorer_gdrive::log(&format!("warm_gpu_cache: {e}"));
                1
            }
        });
    }
    // macOS: run the window's start on the fast cores (no-op on Windows and Linux).
    rune::promote_launch_qos();
    let (args, autostart) = take_autostart(args);
    AUTOSTARTED.store(autostart, Ordering::Relaxed);
    let (args, new_window_at) = take_new_window(args);
    if let Some(at) = new_window_at {
        let _ = NEW_WINDOW_AT.set(at);
    }
    IN_SCENE.store(args.iter().any(|a| a == "--scene"), Ordering::Relaxed);
    let cli = updater::intercept_cli(args);
    if let Some(notice) = cli.notice {
        *STARTUP_UPDATE_NOTICE.lock().unwrap_or_else(|e| e.into_inner()) = Some(notice);
    }
    let initial = settings::Settings::load();
    // The interface's language before anything is written in it; Rune's own words (a text
    // field's menu, the window buttons' names for screen readers) in it too.
    initial.language.apply();
    // `openexplorer --run-task due|login`: the system's scheduler runs the tasks with the app
    // closed (see `tasks_os`). No window, tray nor updater. `--remove-tasks`: the uninstaller
    // removes the user's jobs.
    match cli.args.first().map(String::as_str) {
        Some("--run-task") => std::process::exit(tasks::run_in_background(cli.args.get(1).is_some_and(|a| a == "login"))),
        Some("--remove-tasks") => {
            tasks_os::remove();
            std::process::exit(0);
        }
        _ => {}
    }
    rune::set_labels(rune_labels);
    // Must match the bundle `id` in Cargo.toml, which names the packages' desktop entry.
    #[cfg(target_os = "linux")]
    rune::set_app_id("io.github.openexplorer.desktop");
    if !rune::is_headless() {
        // Linux: fontconfig's font list is built on a thread of its own now, not the first
        // time a name needs a font the app doesn't carry (Chinese, an emoji), which held the
        // window 240 to 400 ms. Nothing on Windows and macOS.
        rune::text::prewarm_system_fonts();
        #[cfg(target_os = "windows")]
        rune::set_app_icon_resource(1);
        // macOS: the Dock and the app switcher. Linux: each window's icon (X11, and Wayland where
        // the compositor takes one), for title bars and switchers when no desktop entry matches.
        #[cfg(not(target_os = "windows"))]
        let _ = rune::set_app_icon(include_bytes!("../assets/icon.png").as_slice());
    }
    // Apply an update downloaded in an earlier run before opening the window. Not when this start
    // is the helper reporting that installing it failed: trying again at once would bring the
    // same refusal (a declined UAC prompt, a locked file) back at every start, the window never
    // opening. That update goes; the dialog can fetch and install it again.
    let install_failed = matches!(STARTUP_UPDATE_NOTICE.lock().unwrap_or_else(|e| e.into_inner()).as_ref(), Some(Err(_)));
    if install_failed {
        updater::clear_staged();
    } else if !rune::is_headless() && !new_window() && updater::install_kept(initial.auto_update) {
        std::process::exit(0);
    }
    if !rune::is_headless() && !new_window() {
        rune::url_schemes([uri_scheme::SCHEME]);
        if !rune::single_instance(uri_scheme::INSTANCE_ID) {
            return;
        }
    }
    accounts::start();
    let main_spec = AppSpec::<State> {
        min_size: Some((900.0, 420.0)),
        families: initial.font.families(),
        setup: Some(setup),
        poll: Some(poll),
        scenes: scenes::MAIN,
        ..AppSpec::new("Open Explorer", (1280.0, 760.0), init, ui::view)
    };
    let mut main_app = rune::App::new(main_spec)
        // A headless capture waits for the preview's picture to decode.
        .settle_ready(std::time::Duration::from_secs(5), |s: &State| {
            if s.is_placeholder {
                windows::SHARED_STATE.with(|c| {
                    c.borrow().as_ref().is_none_or(|st| {
                        let props_busy = matches!(&st.dialog, Some(actions::Dialog::Properties(p)) if p.media_loading);
                        !props_busy && preview::settled(st) && st.plugins.settled() && st.thumbs.settled() && compare::settled(st)
                    })
                })
            } else {
                let props_busy = matches!(&s.dialog, Some(actions::Dialog::Properties(p)) if p.media_loading);
                !props_busy && preview::settled(s) && s.plugins.settled() && s.thumbs.settled() && compare::settled(s)
            }
        })
        .release_gpu_when_minimized(tray_memory::TRAY_GPU_RELEASE_TIMEOUT)
        .tab_visits_controls(true)
        .on_open_url(uri_scheme::handle_open_url)
        .on_visibility(|s, visible, tx| {
            if s.is_placeholder {
                return;
            }
            let actually_hidden = s.main_win.as_ref().is_some_and(|w| !w.is_visible() || w.is_minimized() == Some(true));
            if visible && !actually_hidden {
                s.tray_memory.on_restored();
                local_watch::set_paused(s, false, tx);
            } else if !visible && actually_hidden {
                let now_inst = std::time::Instant::now();
                s.tray_memory.on_hidden_or_minimized(now_inst);
                local_watch::set_paused(s, true, tx);
                if let Some(delay) = s.tray_memory.next_poll_delay(now_inst) {
                    tx.wake_after(delay);
                }
            }
        })
        .titlebar(rune::Titlebar::new(34.0))
        .wheel_glide(initial.wheel_scroll.glides())
        .wheel_curve(initial.wheel_scroll.curve())
        .font_smoothing(initial.text_render.smoothing())
        .image_gpu_budget(main_image_gpu_budget())
        .args(rune_args(cli.args.into_iter()))
        .turn_scope(enter_main_turn, leave_main_turn)
        // B2 folders and Telegram accounts on screen look for changes only while the window is in
        // front.
        .on_focus(|s, focused, tx| {
            if s.is_placeholder {
                windows::PENDING_MAIN_FOCUS.with(|c| c.set(Some(focused)));
            } else {
                // Rune dismisses a Linux in-window menu when the window loses focus: it goes.
                if !focused {
                    s.popup = None;
                    if s.main_win.as_ref().is_some_and(|w| !w.is_visible() || w.is_minimized() == Some(true)) {
                        let now_inst = std::time::Instant::now();
                        s.tray_memory.on_hidden_or_minimized(now_inst);
                        local_watch::set_paused(s, true, tx);
                        if let Some(delay) = s.tray_memory.next_poll_delay(now_inst) {
                            tx.wake_after(delay);
                        }
                    }
                } else {
                    s.tray_memory.on_restored();
                    local_watch::set_paused(s, false, tx);
                }
                main_focus(s, focused, tx);
            }
        })
        // Sleep and wake: the connections that may not have come through it are made anew, and
        // the cloud folders on screen catch up; the screen locked pauses what B2 and Telegram
        // look for, as another window in front does.
        .on_power(main_power)
        .on_network_change(main_network)
        .on_memory_warning(main_memory_warning)
        // The app ends without returning from `run`: what the cloud accounts changed since their
        // trees and listings were last kept is kept here, so the next start has less to catch up on.
        .on_quit(|s, _| {
            // A video or audio file in the preview stops and lets go of the system's player
            // while the process still runs (see the end of `main`).
            preview::end(s);
            power::release_keep_awake(s);
            // Release all OS directory watches and join the watcher thread cleanly.
            s.local_watch.shutdown();
            // A scheduled task's run under way stops, and is recorded so.
            tasks::quit(s);
            accounts::save_caches();
            // Logging off, restarting or shutting down: nothing new starts while the system ends
            // the session. A scheduled update stays downloaded for the next start.
            if rune::session_ending() {
                return;
            }
            updater::run_pending_handoff();
        })
        .on_close_request(|s, tx| {
            // Closing leaves the app in the tray, its window hidden, when Opções asks for it.
            // Before the question about transfers: they go on too. A scene closes.
            let ending = s.quit_asked || s.quit_app || matches!(s.updater.download, updater::DownloadState::Installing);
            if !s.is_placeholder
                && !in_scene()
                && tray::close_to_tray(s.settings.close_to_tray, s.tray.is_some(), ending)
                && s.main_win.is_some()
            {
                // A video or audio file in the preview doesn't go on playing behind the tray.
                preview::end(s);
                s.tray_memory.on_hidden_or_minimized(std::time::Instant::now());
                local_watch::set_paused(s, true, tx);
                tx.wake_after(tray_memory::TRAY_GPU_RELEASE_TIMEOUT);
                if let Some(win) = &s.main_win {
                    win.hide();
                }
                return rune::CloseResponse::Defer;
            }
            actions::close_requested(s)
        })
        // macOS: ⌘Q, Encerrar in the Dock, logging out. Elsewhere Rune never calls it.
        .on_quit_request(actions::quit_requested)
        // The tabs' and windows' keys, wherever the focus is.
        .on_key_capture(main_key_capture)
        // Linux has no system pop-up menu: a text field's is drawn in the window.
        .on_popup_menu(|s, request, _| s.popup = Some(request))
        // It opens where it was closed, as Explorer's does.
        .on_window(window_place::created)
        .on_window_geometry(|_, _, _| {
            window_place::resized();
            false
        })
        .on_placement(window_place::placed)
        .on_close(|s, _| window_place::remember(s));
    // A window Ctrl+N opened goes where the system puts it, not over the first one.
    let place = if new_window() { None } else { window_place::options(initial.window) };
    // Experimental: Mica shows through a transparent window, so one saved on opens transparent.
    let mica = initial.mica && cfg!(windows);
    windows::MICA_ASKED.with(|a| a.set(mica.then_some(initial.material)));
    // Experimental too, off Windows: the system's material behind the page and the folder
    // trees, which also needs a transparent window.
    let acrylic = initial.acrylic_window();
    // Opened by the system at login, the window starts hidden in the tray when Opções asks.
    let hidden = tray::start_hidden(autostart, initial.start_in_tray);
    if place.is_some() || mica || acrylic || hidden {
        let maximized = place.is_some() && initial.window.is_some_and(|w| w.maximized);
        main_app = main_app.window_options(place.unwrap_or_default().transparent(mica || acrylic).visible(!hidden)).maximized(maximized);
    }
    if mica {
        main_app = main_app.window_backdrop(initial.material.backdrop());
    }
    // The material's tint follows the app's theme, not the system's.
    if mica || acrylic {
        main_app = main_app.color_scheme(initial.theme.color_scheme());
    }
    // Experimental: content that keeps up with a drag of the left or top edge. Rune ignores it
    // in a transparent window, so not with Mica or Acrylic.
    if initial.resize_sync && cfg!(windows) {
        main_app = main_app.resize_sync(rune::ResizeSync::On);
    }

    let aux = windows::attach_aux_windows(&mut main_app, &initial);
    let main_handle = main_app.handle();
    notify_badge::init(main_handle.clone());
    main_app
        .init(move || {
            let mut s = init();
            s.account_aux.win = Some(aux.account);
            s.batch_rename_aux.win = Some(aux.batch_rename);
            s.rule_editor_aux.win = Some(aux.rule_editor);
            s.picker_aux.win = Some(aux.picker);
            s.main_win = Some(main_handle.clone());
            // The first copy's tray icon is the app's (see `NEW_WINDOW_AT`).
            s.tray = if new_window() { None } else { tray::start(main_handle.clone()) };
            // No tray came: nothing could bring a hidden window back.
            if hidden && s.tray.is_none() {
                main_handle.open();
            } else if hidden {
                s.tray_memory.on_hidden_or_minimized(std::time::Instant::now());
                s.local_watch.set_paused_initial(true);
                main_handle.wake();
            }
            s
        })
        .run();
    // A video or audio file still in the preview lets go of the system's player now, while the
    // process still runs: left to the thread's storage, it would go as the process ends, and
    // Media Foundation's shutdown then waits forever, so the process never ends. (A headless
    // run returns here; the app's window ends without returning, and `on_quit` does the same.)
    windows::SHARED_STATE.with(|cell| {
        if let Some(s) = cell.borrow_mut().as_mut() {
            preview::end(s);
            power::release_keep_awake(s);
            s.local_watch.shutdown();
        }
    });
}

/// Rune's flags: what the command line says, with scroll bars always shown on Windows unless
/// it says otherwise. Rune follows the system's scroll bar setting on macOS and Windows (where
/// Windows' "Always show scrollbars" is off by default) and fades bars out at rest elsewhere; on
/// Windows, as in Explorer, a list shows where it stands, whatever that setting says.
fn rune_args(given: impl Iterator<Item = String>) -> Vec<String> {
    let given: Vec<String> = given.collect();
    let sets_scroll_bars = given
        .iter()
        .take_while(|a| a.as_str() != "--")
        .any(|a| {
            a == "--scroll-bars"
                || a.starts_with("--scroll-bars=")
                || a == "--rune-scroll-bars"
                || a.starts_with("--rune-scroll-bars=")
        });
    if cfg!(windows) && !sets_scroll_bars {
        let mut args = Vec::with_capacity(given.len() + 2);
        args.push("--scroll-bars".into());
        args.push("always".into());
        args.extend(given);
        args
    } else {
        given
    }
}

/// A path from the top of the disk, for tests that run on every system: `"Fotos/2024"` is
/// `C:\Fotos\2024` on Windows and `/Fotos/2024` elsewhere; `""` is the top itself.
#[cfg(test)]
pub(crate) fn test_path(steps: &str) -> PathBuf {
    let top = PathBuf::from(if cfg!(windows) { r"C:\" } else { "/" });
    steps.split('/').filter(|s| !s.is_empty()).fold(top, |path, step| path.join(step))
}

