//! What the context menu and its shortcuts do: open, cut, copy, paste, delete, rename, new
//! folder and properties, on the local disk and in Google Drive. The work runs in the
//! background and ends in a [`Msg::Done`] that reloads the folders it touched.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use openexplorer_gdrive::{Details, Drive, DriveFile, Revision, Sharing};
use openexplorer_i18n::{t, tn, tr};
use rune::{TextEdit, Tx};

use crate::accounts;
use crate::address::{self, Reached, Target};
use crate::conflict::{self, Choice, Prompt, Reply, Resolver};
use crate::model::{DriveSearch, DriveSearchScope, Entry, Location, Space, shown, typed};
use crate::transfers::{End, Op};
use crate::undo::{self, Step};
use crate::{Msg, State, background, drive_task, open as open_entry, ops};

mod bookmarks;
mod file_ops;
mod mutate;
mod navigation;
mod properties;
mod search;
mod transfers;
#[cfg(test)]
mod tests;

pub use bookmarks::*;
pub use file_ops::*;
pub use mutate::*;
pub use navigation::*;
pub use properties::*;
pub use search::*;
pub use transfers::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipMode {
    Copy,
    Cut,
}

/// Declares [`Act`] and, for the tests, `Act::ALL` from one list of variants, so none is left
/// out of it.
macro_rules! acts {
    ($(#[$em:meta])* pub enum Act { $($(#[$m:meta])* $v:ident,)* }) => {
        $(#[$em])*
        pub enum Act {
            $($(#[$m])* $v,)*
        }

        impl Act {
            /// Every action, in the order declared.
            #[cfg(test)]
            pub const ALL: [Act; [$(Act::$v),*].len()] = [$(Act::$v),*];
        }
    };
}

acts! {
    /// One thing a person can do from a right-click menu: the file list's ([`crate::ui::context`])
    /// or the folder tree's ([`crate::ui::tree_context`]). Both menus build their items from an
    /// `Act`; a raw `MenuItem` written there still compiles, but skips the command-line check.
    ///
    /// **Adding a menu action:** add a variant here (`Act::ALL` follows on its own) and its
    /// [`Act::label`], then answer in `cli::tests::parity` whether the command line does it as
    /// well, naming its commands, or why it stays in the window. The tests don't build until
    /// that answer is written.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Act {
        Open,
        /// Abrir com…: local files only.
        OpenWith,
        /// Mostrar na pasta, from a search's results.
        ShowInFolder,
        Cut,
        Copy,
        Paste,
        Delete,
        /// Renomear, for one item.
        Rename,
        /// Renomear em massa…, for more than one.
        BatchRename,
        /// Comparar, for two files of the same kind (images or text).
        Compare,
        AddStar,
        RemoveStar,
        /// Copiar link: Drive's sharing link, or the public link of a MEGA, Dropbox or OneDrive
        /// item; each place keeps its own function behind the one item.
        CopyLink,
        Share,
        /// Compartilhar…: OS native share sheet for local files.
        ShareFile,
        RemoveLink,
        /// A B2 item's every version, for good.
        DeleteEveryVersion,
        /// A B2 bucket's large uploads that stopped midway.
        UnfinishedUploads,
        NewFolder,
        /// Nova pasta criptografada, where one can be kept.
        NewEncryptedFolder,
        /// Abrir como pasta criptografada, on a folder made by rclone or on another computer.
        OpenAsEncryptedFolder,
        /// What was deleted from a Dropbox folder.
        DeletedItems,
        Properties,
        /// From a trash.
        Restore,
        /// From a trash.
        DeletePermanently,
        EmptyTrash,
        /// A tree folder's Expandir, or Recolher when it is open.
        Expand,
        Collapse,
        /// Mostrar em Unidades, ticked or not, on a cloud account in the tree: whether it shows
        /// among Este Computador's Clouds.
        ShowInDrives,
        NewFile,
        ExtractHere,
        #[allow(dead_code)]
        ExtractToFolder,
        CompressToZip,
        CopyPath,
        PinFolder,
        UnpinFolder,
        RemoveRecentFile,
        ClearRecentFiles,
        OpenInNewTab,
        OpenInSideColumn,
        Duplicate,
        OpenInTerminal,
        RevealInOs,
        SelectAll,
        InvertSelection,
        Refresh,
        #[allow(dead_code)]
        NewFromTemplate,
        CustomizeMenu,
        HideSection,
        CustomizeSidebar,
    }
}

impl Act {
    /// What its menu item says.
    pub fn label(self) -> &'static str {
        match self {
            Act::Open => t!("common.open"),
            Act::OpenWith => t!("ui.open_with"),
            Act::ShowInFolder => t!("ui.show_in_folder"),
            Act::Cut => t!("ui.cut"),
            Act::Copy => t!("common.copy"),
            Act::Paste => t!("ui.paste"),
            Act::Delete => t!("common.delete"),
            Act::Rename => t!("common.rename"),
            Act::BatchRename => t!("ui.batch_rename"),
            Act::Compare => t!("compare.compare"),
            Act::AddStar => t!("common.add_star"),
            Act::RemoveStar => t!("common.remove_star"),
            Act::CopyLink => t!("common.copy_link"),
            Act::Share => t!("ui.share"),
            Act::ShareFile => t!("actions.share_ellipsis"),
            Act::RemoveLink => t!("ui.remove_link"),
            Act::DeleteEveryVersion => t!("ui.delete_every_version"),
            Act::UnfinishedUploads => t!("ui.unfinished_uploads"),
            Act::NewFolder => t!("common.new_folder"),
            Act::NewEncryptedFolder => t!("encrypted.new_encrypted_folder"),
            Act::OpenAsEncryptedFolder => t!("encrypted.open_as_encrypted_folder"),
            Act::DeletedItems => t!("ui.deleted_items"),
            Act::Properties => t!("common.properties"),
            Act::ShowInDrives => t!("tree.show_in_drives"),
            Act::Restore => t!("common.restore"),
            Act::DeletePermanently => t!("ui.delete_permanently"),
            Act::EmptyTrash => t!("common.empty_trash"),
            Act::Expand => t!("ui.expand"),
            Act::Collapse => t!("ui.collapse"),
            Act::NewFile => t!("common.new_file"),
            Act::ExtractHere => t!("actions.extract_here"),
            Act::ExtractToFolder => t!("actions.extract_to_folder_short"),
            Act::CompressToZip => t!("actions.compress_to_zip"),
            Act::CopyPath => t!("actions.copy_path"),
            Act::PinFolder => t!("actions.pin_folder"),
            Act::UnpinFolder => t!("actions.unpin_folder"),
            Act::RemoveRecentFile => t!("actions.remove_from_recent"),
            Act::ClearRecentFiles => t!("actions.clear_recent"),
            Act::OpenInNewTab => t!("actions.open_in_new_tab"),
            Act::OpenInSideColumn => t!("actions.open_in_side_column"),
            Act::Duplicate => t!("actions.duplicate"),
            Act::OpenInTerminal => t!("actions.open_in_terminal"),
            Act::RevealInOs => t!("actions.reveal_in_os"),
            Act::SelectAll => t!("ui.select_all"),
            Act::InvertSelection => t!("actions.invert_selection"),
            Act::Refresh => t!("actions.refresh"),
            Act::NewFromTemplate => t!("ui.new"),
            Act::CustomizeMenu => t!("ui.customize_menu"),
            Act::HideSection => t!("sidebar.hide_section"),
            Act::CustomizeSidebar => t!("sidebar.customize_ellipsis"),
        }
    }
}

/// What Copiar or Recortar picked up, to Colar elsewhere.
pub struct Clip {
    pub mode: ClipMode,
    pub from: Location,
    pub items: Vec<Entry>,
    /// App clock (`State::now`) when picked up, driving the clipboard icon wiggle phase.
    pub picked_at: f64,
}

/// Target of a connected account or server removal in the Central de Contas.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AccountTarget {
    GoogleDrive(String),
    Server(String),
}

/// The dialog open over the window, if any.
pub enum Dialog {
    /// `loc` is the folder the items are in: the pane's, or a tree folder's parent.
    Delete { pane: usize, loc: Location, items: Vec<Entry> },
    /// Delete confirmation spanning multiple expanded parent folders in Details view.
    DeleteMulti { pane: usize, groups: Vec<(Location, Vec<Entry>)> },
    /// Excluir permanentemente, from Lixeira.
    Purge { loc: Location, items: Vec<Entry> },
    /// Permanent delete confirmation spanning multiple expanded parent folders in Details view.
    PurgeMulti { groups: Vec<(Location, Vec<Entry>)> },
    /// Esvaziar lixeira of an account.
    EmptyTrash { email: String },
    /// Remover conta / servidor da Central de Contas.
    RemoveAccount { target: AccountTarget, provider: String, who: String },
    /// The name being typed is `State::name_edit`; `loc` is the folder it goes into.
    NewFolder { pane: usize, loc: Location, error: Option<String> },
    NewFile { pane: usize, loc: Location, error: Option<String> },
    /// Renaming a folder from the navigation tree (`State::name_edit`).
    Rename { pane: usize, loc: Location, item: Entry, error: Option<String> },
    /// Nova pasta criptografada.
    NewEncrypted(Box<crate::encrypted::Create>),
    /// Abrir "pasta": the password of an encrypted folder this computer doesn't keep.
    Unlock(Box<crate::encrypted::Unlock>),
    Properties(Box<Props>),
    /// Opções: appearance, file behaviour, transfers and logs, applied as they change.
    Options(Box<crate::settings::OptionsView>),
    /// File/folder destination conflict prompt during any transfer.
    Conflict(Box<Prompt>),
    /// Abrir on a server's or Drive's file whose copy on this computer was edited.
    Edited(Box<crate::opened::Edited>),
    /// Confirmation prompt before a community plugin moves files between local folders.
    PluginMove(Box<crate::plugins::MovePrompt>),
    /// Confirmation prompt before a community plugin uploads/moves local items to Google Drive.
    PluginTransfer(Box<crate::plugins::TransferPrompt>),
    /// Compartilhar: who has access to a Drive item.
    Share(Box<crate::sharing::Share>),
    /// Copiar link on a private item: open it to anyone with the link first?
    MakePublic(Box<crate::sharing::MakePublic>),
    /// Copiar link on a MEGA file with no link yet: make one?
    MegaLink(Box<crate::mega::MakeLink>),
    DropboxLink(Box<crate::dropbox::MakeLink>),
    DropboxDeleted(Box<crate::dropbox::DeletedView>),
    /// Copiar link on a Box item with no link yet: make one?
    BoxLink(Box<crate::box_cloud::MakeLink>),
    /// Copiar link on a OneDrive item with no link yet: make one?
    OneDriveLink(Box<crate::onedrive::MakeLink>),
    /// Envios inacabados of a B2 bucket.
    B2Unfinished(Box<crate::b2::Unfinished>),
    /// Desbloquear biblioteca criptografada do Seafile.
    SeafileUnlock(Box<crate::seafile::Unlock>),
    /// Sincronizar - Opções: sync mode, rules and hash comparison.
    SyncOptions(Box<crate::sync::OptionsDialog>),
    /// Sincronizar - Filtro: name/date/size/subfolder filters.
    SyncFilter(Box<crate::sync::FilterDialog>),
    /// Sincronizar - Salvar perfil de sincronização.
    SyncSave(Box<crate::sync::SaveDialog>),
    /// Built-in update dialog (release info, download progress, restart to update).
    Update,
}

/// The main window's close button, Alt+F4 or the taskbar's Fechar janela: with transfers still
/// running it asks first (`State::quit_asked`), as closing would cut them off. Pressed again
/// while it asks, it closes as Fechar mesmo assim does.
pub fn close_requested(s: &mut State) -> rune::CloseResponse {
    if s.is_placeholder {
        return rune::CloseResponse::Close;
    }
    if std::mem::take(&mut s.quit_asked) {
        s.quit_app = false;
        cancel_all_transfers(s);
        return rune::CloseResponse::Close;
    }
    if !transfers_running(s) {
        return rune::CloseResponse::Close;
    }
    s.quit_asked = true;
    s.quit_app = false;
    rune::CloseResponse::Defer
}

/// macOS quitting the whole app (⌘Q, Encerrar in the Dock, logging out or shutting down): with
/// transfers still running it asks first, as closing the window does, and the quit waits.
/// Asked again while it asks, it quits as Fechar mesmo assim does. A quit let through runs the
/// window's `on_close` too; keeping the window's place here as well costs nothing.
pub fn quit_requested(s: &mut State, _: &mut Tx) -> rune::QuitResponse {
    if s.is_placeholder {
        return rune::QuitResponse::Quit;
    }
    if std::mem::take(&mut s.quit_asked) {
        s.quit_app = false;
        cancel_all_transfers(s);
        crate::window_place::remember(s);
        return rune::QuitResponse::Quit;
    }
    if !transfers_running(s) {
        crate::window_place::remember(s);
        return rune::QuitResponse::Quit;
    }
    s.quit_asked = true;
    s.quit_app = true;
    rune::QuitResponse::Defer
}

/// Whether any row of the queue is still waiting or running.
pub fn transfers_running(s: &State) -> bool {
    s.transfers.iter().any(|t| !t.progress.over())
}

/// The transfers ended while Fechar o Open Explorer? asked: nothing is left to lose, so the
/// question goes. Whether it went.
pub fn quit_question_done(s: &mut State) -> bool {
    if !s.quit_asked || transfers_running(s) {
        return false;
    }
    s.quit_asked = false;
    update_stays(s);
    s.quit_app = false;
    true
}

/// Continuar transferindo: the window stays, and so does any dialog the question covered.
pub fn keep_running(s: &mut State) {
    s.quit_asked = false;
    s.quit_app = false;
    update_stays(s);
}

/// The app stays open after Reiniciar para atualizar asked to close: the update isn't handed
/// off, and is ready to install again.
fn update_stays(s: &mut State) {
    if let Some(staged) = crate::updater::cancel_handoff() {
        s.updater.download = crate::updater::DownloadState::Ready(staged);
    }
}

/// Opens the built-in update modal.
pub fn open_update_dialog(s: &mut State) {
    s.dialog = Some(Dialog::Update);
}

/// Checks GitHub Releases for a newer version on a background thread.
pub fn check_updates(s: &mut State, manual: bool) {
    if s.updater.checking {
        return;
    }
    s.updater.checking = true;
    s.updater.check_error = None;
    let kind = s.updater.support.as_ref().ok().cloned();
    background(s, move |emit| {
        let result = crate::updater::check_latest(kind.as_ref());
        emit(Msg::Update(crate::updater::Answer::Checked { manual, result }));
    });
}

/// Downloads the discovered update in the background, reporting progress back to the UI.
pub fn download_update(s: &mut State) {
    let Some(release) = s.updater.release.clone() else { return };
    let Ok(kind) = s.updater.support.clone() else { return };
    if matches!(s.updater.download, crate::updater::DownloadState::Downloading { .. } | crate::updater::DownloadState::Installing) {
        return;
    }
    let initial_total = crate::updater::initial_download_size(&release, s.updater.newest_run.as_deref());
    let newest_run = s.updater.newest_run.clone();
    s.updater.download = crate::updater::DownloadState::Downloading { received: 0, total: initial_total };
    background(s, move |emit| {
        let result = crate::updater::download_release_for(&release, &kind, newest_run.as_deref(), |received, total| {
            emit(Msg::Update(crate::updater::Answer::Progress { received, total }));
        });
        emit(Msg::Update(crate::updater::Answer::Downloaded(result)));
    });
}

/// Hands off a downloaded update on quit and closes the window (respecting running transfers).
pub fn install_update(s: &mut State, tx: &mut Tx) {
    let crate::updater::DownloadState::Ready(staged) = s.updater.download.clone() else { return };
    crate::updater::schedule_handoff(staged);
    s.updater.download = crate::updater::DownloadState::Installing;
    tx.close_window();
}

/// Fechar mesmo assim: the transfers are told to stop, and the window closes, or the whole app
/// quits when quitting it asked (a close or quit the app asks for doesn't ask again).
pub fn quit_anyway(s: &mut State, tx: &mut Tx) {
    cancel_all_transfers(s);
    s.quit_asked = false;
    if std::mem::take(&mut s.quit_app) {
        // A quit runs no window's `on_close`, where the window keeps its place.
        crate::window_place::remember(s);
        tx.quit();
    } else {
        tx.close_window();
    }
}

pub fn selected(s: &State, p: usize) -> Vec<Entry> {
    let pane = &s.panes[p];
    pane.entries.iter().filter(|e| pane.selected.contains(&e.id)).cloned().collect()
}

/// Selected items grouped by their parent [`Location`].
/// In expanded Details view, delegates to [`crate::expand::selected_groups`]; otherwise returns a
/// single `(pane.loc, selected)` group (which already reflects the active column in Miller mode).
pub(crate) fn selected_groups(s: &State, p: usize) -> Vec<(Location, Vec<Entry>)> {
    let pane = &s.panes[p];
    if !pane.is_miller_split()
        && pane.shown_mode() == crate::model::ViewMode::Details
        && s.settings.expandable_folders
        && pane.expand.has_expanded()
    {
        return crate::expand::selected_groups(pane);
    }
    let items = selected(s, p);
    if items.is_empty() {
        Vec::new()
    } else {
        vec![(pane.loc.clone(), items)]
    }
}

/// Selected items paired with their row key and parent [`Location`].
pub(crate) fn selected_with_keys(s: &State, p: usize) -> Vec<(String, Location, Entry)> {
    let pane = &s.panes[p];
    if !pane.is_miller_split()
        && pane.shown_mode() == crate::model::ViewMode::Details
        && s.settings.expandable_folders
        && pane.expand.has_expanded()
        && !pane.expand.rows.is_empty()
    {
        return pane
            .expand
            .rows
            .iter()
            .filter_map(|row| match row {
                crate::expand::VisibleRow::Item { key, parent_loc, entry, .. }
                    if pane.selected.contains(key) =>
                {
                    Some((key.clone(), parent_loc.clone(), entry.clone()))
                }
                _ => None,
            })
            .collect();
    }
    pane.entries
        .iter()
        .filter(|e| pane.selected.contains(&e.id))
        .map(|e| (e.id.clone(), pane.loc.clone(), e.clone()))
        .collect()
}

/// Resolves the selection when an action requires all selected items to share one parent folder.
/// Returns `Ok(None)` when nothing is selected, `Ok(Some((loc, items)))` for a single parent, or
/// `Err(())` when items span multiple folders.
pub(crate) fn selected_single_group(s: &State, p: usize) -> Result<Option<(Location, Vec<Entry>)>, ()> {
    let mut groups = selected_groups(s, p);
    match groups.len() {
        0 => Ok(None),
        1 => Ok(groups.pop()),
        _ => Err(()),
    }
}

/// Expands the single selected folder row in Details view when inline expansion is enabled.
pub fn expand_selected(s: &mut State, p: usize, tx: &mut Tx) {
    if !s.settings.expandable_folders
        || s.panes[p].is_miller_split()
        || s.panes[p].shown_mode() != crate::model::ViewMode::Details
    {
        return;
    }
    if s.panes[p].expand.rows.is_empty() && !s.panes[p].entries.is_empty() {
        crate::expand::rebuild_pane(s, p);
    }
    let items = selected_with_keys(s, p);
    if let [(key, _, entry)] = items.as_slice()
        && entry.is_dir
    {
        crate::expand::expand_node(s, tx, p, key);
    }
}

/// Collapses the single selected folder row in Details view when inline expansion is enabled.
pub fn collapse_selected(s: &mut State, p: usize) {
    if !s.settings.expandable_folders
        || s.panes[p].is_miller_split()
        || s.panes[p].shown_mode() != crate::model::ViewMode::Details
    {
        return;
    }
    let items = selected_with_keys(s, p);
    if let [(key, _, entry)] = items.as_slice()
        && entry.is_dir
    {
        crate::expand::collapse_node(s, p, key);
    }
}

pub fn confirm_remove_account(s: &mut State) {
    let Some(Dialog::RemoveAccount { target, .. }) = s.dialog.take() else { return };
    match target {
        AccountTarget::GoogleDrive(email) => crate::disconnect(s, &email),
        AccountTarget::Server(id) => crate::servers::remove(s, &id),
    }
    // The provider's last account gone, its filter goes too: else it would come back on its
    // own with the next account of that kind.
    if let Some(p) = s.accounts_filter
        && !crate::ui::hub_cards(s).iter().any(|c| c.provider == p)
    {
        s.accounts_filter = None;
    }
}

/// The folder a Drive location shows, to write into: (account, folder id). `None` for the
/// shared drives list and Drive's views (Com estrela...), which aren't folders, and anywhere in
/// Lixeira.
pub(crate) fn drive_folder(loc: &Location) -> Option<(String, String)> {
    let Location::Drive { email, space, path } = loc else { return None };
    let id = match (path.last(), space) {
        (_, Space::Trash) => return None,
        (Some((id, _)), _) => id.clone(),
        (None, Space::MyDrive) => "root".into(),
        (None, Space::Shared { id, .. }) => id.clone(),
        (None, _) => return None,
    };
    Some((email.clone(), id))
}

/// The account of a Drive location.
fn account(loc: &Location) -> Option<&str> {
    match loc {
        Location::Drive { email, .. } => Some(email),
        _ => None,
    }
}

/// The Google Drive account owning `item` at `loc`: its per-item origin (multi-account search)
/// or the location's account.
pub(crate) fn item_account<'a>(loc: &'a Location, e: &'a Entry) -> Option<&'a str> {
    e.drive_origin.as_deref().map(|o| o.email.as_str()).or_else(|| account(loc))
}

/// Groups `items` by their Google Drive account email, preserving first-seen account order.
pub(crate) fn group_by_account(loc: &Location, items: Vec<Entry>) -> Vec<(String, Vec<Entry>)> {
    let mut groups: Vec<(String, Vec<Entry>)> = Vec::new();
    for item in items {
        let Some(email) = item_account(loc, &item).map(str::to_string) else { continue };
        if let Some((_, list)) = groups.iter_mut().find(|(e, _)| *e == email) {
            list.push(item);
        } else {
            groups.push((email, vec![item]));
        }
    }
    groups
}

/// Whether `loc` is a folder items can be put in (Colar, Nova pasta) and taken out of
/// (Recortar): not the shared drives list, Drive's views or Lixeira, nor the simulated drive,
/// nor a computer on the network (`\\servidor`, whose items are its shared folders).
pub fn editable(loc: &Location) -> bool {
    match loc {
        Location::Local(dir) => !crate::network::is_server(dir),
        Location::Computer | Location::Mock(_) | Location::Found(_) | Location::DriveSearch(_) => false,
        Location::Drive { .. } => drive_folder(loc).is_some(),
        Location::Server { find, .. } => find.is_none() && accounts::why_not(loc).is_none(),
    }
}

/// Whether the items `loc` lists can be taken out of where they are (Recortar, or a drag that
/// moves them): from a folder that takes changes, or from Google Drive search results, whose
/// folders Drive tells as each item moves (see `drive_within`).
pub fn cuttable(loc: &Location) -> bool {
    editable(loc) || loc.is_drive_search()
}

/// Whether the items `loc` lists can be renamed, copied, starred or sent to the trash: also in
/// Compartilhados comigo, Com estrela and Recentes, which list real files; not the shared drives
/// themselves, nor what's already in Lixeira.
pub fn items_editable(loc: &Location) -> bool {
    match loc {
        Location::Drive { space: Space::SharedDrives | Space::Trash, .. } => false,
        Location::Server { .. } if accounts::items_fixed(loc) => false,
        Location::Drive { .. } | Location::DriveSearch(_) | Location::Found(_) | Location::Server { .. } => true,
        _ => editable(loc),
    }
}

/// Lixeira itself, where Restaurar and Excluir permanentemente apply (not a trashed folder's
/// contents, which come back with it).
pub fn in_trash(loc: &Location) -> bool {
    matches!(loc, Location::Drive { space: Space::Trash, path, .. } if path.is_empty()) || accounts::bin_top(loc)
}

/// Why `loc` doesn't take what was asked (pasting, a new folder, cutting).
pub(crate) fn why_not(loc: &Location) -> String {
    if let Some(why) = accounts::why_not(loc) {
        return why;
    }
    match loc {
        Location::Drive { space: Space::SharedDrives, .. } => {
            t!("actions.shared_drives_lists_the_drives").into()
        }
        Location::Drive { space: Space::Trash, path, .. } if path.is_empty() => {
            t!("actions.the_trash_doesnt_take_items").into()
        }
        Location::Drive { space: Space::Trash, .. } => {
            t!("actions.this_folder_is_in_the").into()
        }
        Location::Drive { space: Space::Search(_), path, .. } if path.is_empty() => not_a_folder(),
        Location::Drive { space, path, .. } if path.is_empty() => tr!("actions.label_is_a_google_drive", label = space.label()),
        Location::Mock(_) => t!("actions.the_simulated_drive_is_only")
        .into(),
        Location::Found(_) | Location::DriveSearch(_) | Location::Server { find: Some(_), .. } => not_a_folder(),
        Location::Computer => t!("actions.these_are_the_computers_disks").into(),
        Location::Local(dir) if crate::network::is_server(dir) => t!("actions.these_are_the_computers_shared")
        .into(),
        _ => t!("actions.this_cant_be_done_here").into(),
    }
}

/// Whether one of `items`, listed in `loc`, is a shared folder or a distribution itself (a
/// search of a computer or of Linux finds them): deleting one would empty it, and its name is
/// the computer's to change.
fn holds_a_share(loc: &Location, items: &[Entry]) -> bool {
    items.iter().filter_map(|e| loc.local_path(e)).any(|path| crate::network::is_share_root(&path))
}

/// Search results don't take what was asked.
fn not_a_folder() -> String {
    t!("actions.search_results_arent_a_folder")
    .into()
}

/// What goes to Drive needs a folder there.
fn open_drive_folder() -> String {
    t!("actions.open_a_drive_folder_or").into()
}

/// Why a shared folder or a WSL distribution stays as it is.
fn share_stays() -> &'static str {
    t!("actions.share_stays")
}

fn not_here(s: &mut State, p: usize) {
    s.status = why_not(&s.panes[p].loc);
}

/// Every location the panes show in `email`'s Drive, to reload after a change whose effects
/// reach past one folder: a restored file goes back to its folder, a star shows in Com estrela.
fn account_panes(s: &State, email: &str) -> Vec<Location> {
    s.panes.iter().map(|p| p.loc.clone()).filter(|l| account(l) == Some(email)).collect()
}

/// [`account_panes`] and `loc`, the folder changed: the tree's menu works in folders no pane
/// shows, and the tree reads those again.
pub(crate) fn account_panes_and(s: &State, email: &str, loc: &Location) -> Vec<Location> {
    let mut out = account_panes(s, email);
    if !out.contains(loc) {
        out.push(loc.clone());
    }
    out
}

/// The panes and tabs in a folder about to be deleted go up to the folder it's in: none is left
/// showing a folder that's gone, or holding it open on the disk.
fn leave_deleted(s: &mut State, loc: &Location, items: &[Entry]) {
    for e in items.iter().filter(|e| e.is_dir) {
        crate::tabs::repoint(s, &crate::folder_in(loc, e), None);
    }
}

/// Runs `work` on a background thread with the account's [`Drive`], then reloads `reload`.
fn drive_job(s: &State, email: &str, reload: Vec<Location>, work: impl FnOnce(&Drive) -> Result<String, String> + Send + 'static) {
    drive_task(s, email, t!("common.work_in_drive"), work, move |result| Msg::Done { reload, result });
}

fn local_job(s: &State, reload: Vec<Location>, work: impl FnOnce() -> Result<String, String> + Send + 'static) {
    let watch_guard = s.local_watch.suppress_locations(&reload);
    background(s, move |emit| {
        let _watch_guard = watch_guard;
        emit(Msg::Done { reload, result: crate::catch_panic(t!("common.work_on_the_disk"), work) });
    });
}

/// How many items, in words: "1 item", "3 itens".
pub(crate) fn count(n: usize) -> String {
    tn!("common.items", n)
}
