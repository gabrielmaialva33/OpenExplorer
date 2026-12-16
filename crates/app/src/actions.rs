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
use crate::transfers::{self, End, Op};
use crate::undo::{self, Step};
use crate::{Msg, State, background, drive_task, open as open_entry, ops};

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
        Duplicate,
        OpenInTerminal,
        RevealInOs,
        SelectAll,
        InvertSelection,
        Refresh,
        #[allow(dead_code)]
        NewFromTemplate,
        CustomizeMenu,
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
            Act::Duplicate => t!("actions.duplicate"),
            Act::OpenInTerminal => t!("actions.open_in_terminal"),
            Act::RevealInOs => t!("actions.reveal_in_os"),
            Act::SelectAll => t!("ui.select_all"),
            Act::InvertSelection => t!("actions.invert_selection"),
            Act::Refresh => t!("actions.refresh"),
            Act::NewFromTemplate => t!("ui.new"),
            Act::CustomizeMenu => t!("ui.customize_menu"),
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
    /// Excluir permanentemente, from Lixeira.
    Purge { loc: Location, items: Vec<Entry> },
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
    /// Confirmation prompt before a community plugin moves files between local folders.
    PluginMove(Box<crate::plugins::MovePrompt>),
    /// Compartilhar: who has access to a Drive item.
    Share(Box<crate::sharing::Share>),
    /// Copiar link on a private item: open it to anyone with the link first?
    MakePublic(Box<crate::sharing::MakePublic>),
    /// Copiar link on a MEGA file with no link yet: make one?
    MegaLink(Box<crate::mega::MakeLink>),
    DropboxLink(Box<crate::dropbox::MakeLink>),
    DropboxDeleted(Box<crate::dropbox::DeletedView>),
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
/// Asked again while it asks, it quits as Fechar mesmo assim does, and a Reiniciar that asked
/// is dropped: the app quits, it doesn't open again. A quit let through runs the window's
/// `on_close` too; keeping the window's place here as well costs nothing.
pub fn quit_requested(s: &mut State, _: &mut Tx) -> rune::QuitResponse {
    if s.is_placeholder {
        return rune::QuitResponse::Quit;
    }
    if std::mem::take(&mut s.quit_asked) {
        s.quit_app = false;
        crate::RESTART.store(false, Ordering::Relaxed);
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
    // A Reiniciar put off by the transfers goes with the question: else a later plain close
    // would open the app again.
    crate::RESTART.store(false, Ordering::Relaxed);
    update_stays(s);
    s.quit_app = false;
    true
}

/// Continuar transferindo: the window stays, and so does any dialog the question covered.
pub fn keep_running(s: &mut State) {
    s.quit_asked = false;
    crate::RESTART.store(false, Ordering::Relaxed);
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
    s.updater.download = crate::updater::DownloadState::Downloading { received: 0, total: release.size };
    background(s, move |emit| {
        let result = crate::updater::download_release(&release, &kind, |received, total| {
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

/// Reiniciar (Opções): the app closes as Fechar would, asking first while transfers run, and
/// opens again once it has ended, so a setting that needs a new window (Mica) takes effect.
pub fn restart(s: &mut State, tx: &mut Tx) {
    crate::RESTART.store(true, Ordering::Relaxed);
    if transfers_running(s) {
        s.quit_asked = true;
        return;
    }
    tx.close_window();
}

/// Whether the close under way is Reiniciar's.
pub fn restarting() -> bool {
    crate::RESTART.load(Ordering::Relaxed)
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
    background(s, move |emit| emit(Msg::Done { reload, result: crate::catch_panic(t!("common.work_on_the_disk"), work) }));
}

/// How many items, in words: "1 item", "3 itens".
pub(crate) fn count(n: usize) -> String {
    tn!("common.items", n)
}

// ---------------------------------------------------------------------------------------------
// Open

/// A result of pane `p`'s search is being opened: the words found it, so ↑ in the search field
/// brings them back, though the search ran as they were typed rather than with Enter.
pub fn remember_search(s: &mut State, p: usize) {
    let results = s.panes[p].loc.finds() || s.panes[p].loc.is_drive_search();
    if results {
        let words = s.search[p].text.clone();
        s.history.add_search(&words);
    }
}

pub fn open(s: &mut State, p: usize, _: &mut Tx) {
    remember_search(s, p);
    let items = selected(s, p);
    let [item] = items.as_slice() else {
        if !items.is_empty() {
            s.status = t!("actions.select_just_one_item_to").into();
        }
        return;
    };
    if item.is_dir {
        return open_entry(s, p, &item.id);
    }
    open_file(s, p, item);
}

/// "Open with…" (`Act::OpenWith`): validates selected local files and opens the OS application
/// picker, then launches the chosen application via [`crate::open_with::launch_with_app`].
pub fn open_with(s: &mut State, p: usize, tx: &mut Tx) {
    remember_search(s, p);
    let items = selected(s, p);
    let loc = &s.panes[p].loc;
    let files = match crate::open_with::validate_local_files(loc, &items) {
        Ok(paths) => paths,
        Err(crate::open_with::OpenWithError::EmptySelection) => return,
        Err(_) => {
            s.status = t!("open_with.only_local_files").into();
            return;
        }
    };
    let opts = crate::open_with::app_picker_options_with(t!("open_with.choose_application"));
    tx.open_file(opts, move |s: &mut State, result: rune::FileDialogResult, tx: &mut Tx| {
        match result {
            Ok(Some(app)) => {
                if let Err(err) = crate::open_with::launch_with_app(tx, app, files) {
                    crate::fail(s, err.to_string());
                }
            }
            Ok(None) => {}
            Err(err) => crate::fail(s, err.to_string()),
        }
    });
}

/// Opens a file with the program Windows associates with it. A Drive file is downloaded to a
/// temp folder first, as a row of the queue, and opens when it arrives; a file in one of
/// Google's own formats opens in the browser instead, where editing it changes the original.
pub fn open_file(s: &mut State, p: usize, item: &Entry) {
    let loc = s.panes[p].loc.clone();
    match &loc {
        Location::Local(_) | Location::Found(_) => {
            if let Some(path) = loc.local_path(item)
                && let Err(e) = ops::open(&path)
            {
                crate::fail(s, e);
            }
        }
        Location::Drive { .. } | Location::DriveSearch(_) if item.mime.as_deref().is_some_and(|m| m.starts_with("application/vnd.google-apps.")) => {
            // ShellExecute opens a URL in the default browser.
            if let Err(e) = ops::open(std::path::Path::new(&format!("https://drive.google.com/open?id={}", item.id))) {
                crate::fail(s, tr!("common.couldnt_open_the_browser_error", error = e));
            }
        }
        Location::Drive { .. } | Location::DriveSearch(_) => {
            // Each file in its own folder, so two files of the same name don't meet. A copy
            // already there from an earlier Abrir, as big as the file and as new, opens at once.
            let dir = std::env::temp_dir().join("OpenExplorer-abrir").join(ops::windows_name(&item.id));
            let ready = dir.join(ops::windows_name(&item.name));
            let fresh = std::fs::metadata(&ready).ok().is_some_and(|m| Some(m.len()) == item.size && item.modified.is_some() && m.modified().ok() == item.modified);
            if fresh {
                if let Err(e) = ops::open(&ready) {
                    crate::fail(s, e);
                }
                return;
            }
            if let Err(e) = std::fs::create_dir_all(&dir) {
                crate::fail(s, tr!("common.couldnt_create_the_temporary_folder", error = e));
                return;
            }
            // An older copy goes, so the new one takes its name.
            let _ = std::fs::remove_file(&ready);
            download(s, &loc, vec![item.clone()], dir, Then::Open, Vec::new());
        }
        Location::Server { .. } => crate::servers::open_file(s, p, item),
        Location::Computer | Location::Mock(_) => not_here(s, p),
    }
}

/// Whether `loc` lists search results, whose items Mostrar na pasta takes to their folder.
pub fn shows_results(loc: &Location) -> bool {
    matches!(loc, Location::Found(_) | Location::Server { find: Some(_), .. }) || loc.is_drive_search()
}

/// Mostrar na pasta: goes from a search's results to the folder the selected item sits in, and
/// selects it there. A Drive item's folder is looked for first, climbing through its parents.
pub fn show_in_folder(s: &mut State, p: usize, _: &mut Tx) {
    let items = selected(s, p);
    let [item] = items.as_slice() else { return };
    let loc = s.panes[p].loc.clone();
    match &loc {
        Location::Found(_) => {
            let path = PathBuf::from(&item.id);
            let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
                s.status = tr!("actions.name_is_the_root_of", name = item.name);
                return;
            };
            let name = name.to_string_lossy().into_owned();
            arrive(s, p, Reached { loc: Location::Local(dir.to_path_buf()), reveal: Some((name.clone(), name)) });
        }
        Location::Drive { .. } | Location::DriveSearch(_) if shows_results(&loc) => {
            let Some(email) = item_account(&loc, item).map(str::to_string) else { return };
            s.status = tr!("actions.looking_for_the_folder_of", shown = shown(&item.name));
            let (account, item) = (email.clone(), (item.id.clone(), item.name.clone()));
            let find = move |d: &Drive| d.place(&item.0).map(|place| Reached { loc: address::place_location(account, place), reveal: Some(item) });
            reach(s, p, &email, t!("actions.find_the_folder"), find);
        }
        Location::Server { server, .. } => {
            let mut segs = crate::servers::segs_of(&loc, item);
            let name = segs.pop().unwrap_or_default();
            arrive(s, p, Reached { loc: crate::servers::folder(server, segs), reveal: Some((name.clone(), name)) });
        }
        _ => {}
    }
}

/// The account and folder id a folder of a Drive search's results is looked up by before it
/// opens (a shortcut's target, else itself); `None` where folders open at once.
pub(crate) fn found_folder(loc: &Location, e: &Entry) -> Option<(String, String)> {
    if !e.is_dir || !loc.is_drive_search() {
        return None;
    }
    let email = item_account(loc, e)?.to_string();
    Some((email, e.target.clone().unwrap_or_else(|| e.id.clone())))
}

/// Opens folder `e` of a Drive search's results where it really sits, as Explorer does: the
/// tree opens down to it, the folders beside it show there, and Up goes to its real parent.
/// Drive's search doesn't say where an item is, so its parents are looked up first. If that
/// fails, it opens under the search, as before.
pub fn open_found_folder(s: &mut State, p: usize, e: &Entry) {
    let loc = s.panes[p].loc.clone();
    let Some((email, id)) = found_folder(&loc, e) else { return };
    let under_search = crate::folder_in(&loc, e);
    s.status = tr!("actions.opening_shown", shown = shown(&e.name));
    // The pane stays on the results meanwhile: a folder opened since, or still being looked
    // up, gives way to this one, whichever answer comes first.
    s.panes[p].moves += 1;
    let account = email.clone();
    let find = move |d: &Drive| match d.place(&id) {
        Ok(place) => Ok(Reached { loc: address::folder_location(account, &id, place), reveal: None }),
        Err(err) => {
            openexplorer_gdrive::log(&format!("pasta da pesquisa {id}: lugar não achado: {err}"));
            Ok(Reached { loc: under_search, reveal: None })
        }
    };
    reach(s, p, &email, t!("actions.open_the_folder"), find);
}

/// Takes pane `p` to `to` as a step Voltar undoes, selecting what `to` reveals once it's
/// listed.
pub fn arrive(s: &mut State, p: usize, to: Reached) {
    crate::navigate(s, p, to.loc);
    s.panes[p].reveal = to.reveal;
}

/// Looks for where pane `p` goes with `email`'s Drive in the background; the pane goes there
/// unless it moved on meanwhile. `doing` names the work in a panic's error.
fn reach(s: &State, p: usize, email: &str, doing: &'static str, find: impl FnOnce(&Drive) -> Result<Reached, String> + Send + 'static) {
    let moves = s.panes[p].moves;
    drive_task(s, email, doing, find, move |result| Msg::Reached { pane: p, moves, result });
}

// ---------------------------------------------------------------------------------------------
// Address bar

/// Turns pane `p`'s path bar into a field holding its address, all selected (a click on the
/// bar's empty part, Ctrl+L, Alt+D or F4, as in Explorer).
pub fn edit_address(s: &mut State, p: usize) {
    let text = address::text(&s.panes[p].loc);
    let mut edit = TextEdit::new(text.clone());
    edit.set_selection(0, text.len());
    edit.focused = true;
    s.address[p] = Some(edit);
    s.history.address[p].reset();
    s.active = p;
}

/// Goes where `typed` leads from pane `p`: a folder, or a file's folder with the file selected.
/// Looking it up can take a while (a network drive, Drive), so it runs in the background.
/// `false` when `typed` can't be read at all: the address field, if open, stays to fix it.
pub fn go_to_address(s: &mut State, p: usize, typed: &str) -> bool {
    // A server's address (sftp://…, ftp://…, https://…): one of the servers added, or the
    // dialog to add it, filled in.
    if !address::is_drive_link(typed)
        && let Some(a) = crate::servers::parse_address(typed.trim().trim_matches('"'))
    {
        match crate::servers::reach(&s.servers.list, &a) {
            Ok(loc) => {
                s.history.add_address(typed);
                crate::navigate(s, p, loc);
            }
            Err(e) if e.is_empty() => {
                s.open_account_form(crate::servers::Form::of_address(&a));
                s.status = t!("actions.this_server_hasnt_been_added").into();
            }
            // The field stays, to fix what was typed.
            Err(e) => {
                crate::fail(s, e);
                return false;
            }
        }
        s.address[p] = None;
        return true;
    }
    let accounts: Vec<String> = s.accounts.iter().map(|a| a.email.clone()).collect();
    let target = match address::parse(typed, &s.panes[p].loc, &accounts) {
        Ok(t) => t,
        Err(e) => {
            crate::fail(s, e);
            return false;
        }
    };
    s.address[p] = None;
    // Kept for ↑ once the pane gets there; the simulated drive's places are there at once.
    s.history.asked(p, s.panes[p].moves, typed);
    match target {
        Target::Mock(segs) => {
            s.history.reached(p, s.panes[p].moves, true);
            crate::navigate(s, p, Location::Mock(segs));
        }
        Target::Computer => {
            s.history.reached(p, s.panes[p].moves, true);
            crate::navigate(s, p, Location::Computer);
        }
        Target::Local(path) => {
            let moves = s.panes[p].moves;
            background(s, move |emit| emit(Msg::Reached { pane: p, moves, result: crate::catch_panic(t!("actions.open_the_address"), || address::reach_local(&path)) }));
        }
        Target::Drive { email, way } => {
            // Through folders this session has listed, at once; else Drive looks each step up.
            let known = s.panes.iter().flat_map(|pane| pane.back.iter().chain(&pane.forward).chain([&pane.loc]));
            let tabs = s.tabs.iter().flat_map(|t| t.items.iter().filter_map(|slot| slot.pane.as_ref())).flat_map(|pane| pane.back.iter().chain(&pane.forward).chain([&pane.loc]));
            if let Some(to) = address::reach_cached(&s.cache, known.chain(tabs), &email, &way, s.watch.get(&email)) {
                s.history.reached(p, s.panes[p].moves, true);
                arrive(s, p, to);
                return true;
            }
            let account = email.clone();
            reach(s, p, &email, t!("actions.open_the_address"), move |d| address::reach_drive(d, account, way));
        }
    }
    true
}

/// Copies `text` and says `said` in the status bar. The copy runs off the UI thread; should
/// the system refuse it (another program holding the clipboard), the status says so instead.
pub fn copy_and_say(s: &mut State, tx: &mut Tx, text: impl Into<String>, said: impl Into<String>) {
    let text = text.into();
    #[cfg(test)]
    {
        s.last_copied = Some(text.clone());
    }
    s.status = said.into();
    tx.copy_then(text, |s: &mut State, result: Result<(), rune::CopyError>, _: &mut Tx| match result {
        // Done, or a newer copy took its place and says its own words.
        Ok(()) | Err(rune::CopyError::Superseded) => {}
        Err(e) => {
            openexplorer_gdrive::log(&format!("copiar para a área de transferência: {e:?}"));
            s.status = t!("actions.couldnt_copy_another_program_is")
            .into();
        }
    });
}

/// Copiar endereço: what the bar shows, as text.
pub fn copy_address(s: &mut State, p: usize, tx: &mut Tx) {
    let text = address::text(&s.panes[p].loc);
    copy_and_say(s, tx, text, t!("actions.address_copied"));
}

/// Copiar link do Drive: the drive.google.com link of the place pane `p` shows.
pub fn copy_drive_link(s: &mut State, p: usize, tx: &mut Tx) {
    if let Some(link) = address::drive_link(&s.panes[p].loc) {
        copy_and_say(s, tx, link, t!("actions.drive_link_copied"));
    }
}

/// Colar e ir: goes where the clipboard's text leads.
pub fn paste_and_go(_: &mut State, p: usize, tx: &mut Tx) {
    tx.read_clipboard(move |s: &mut State, content: &rune::ClipboardContent, tx: &mut Tx| {
        // As Enter in the address field: the files take the keys once it's read.
        if go_to_address(s, p, content.text()) {
            tx.focus(crate::pane_key(p), false);
        }
    });
}

// ---------------------------------------------------------------------------------------------
// Cut, copy, paste

pub fn pick_up(s: &mut State, p: usize, mode: ClipMode) {
    let items = selected(s, p);
    if items.is_empty() {
        return;
    }
    let loc = s.panes[p].loc.clone();
    // A cut needs the folder the items leave, or Drive to tell it; a copy only the items.
    let ok = if mode == ClipMode::Cut { cuttable(&loc) } else { items_editable(&loc) };
    if !ok {
        return not_here(s, p);
    }
    let n = count(items.len());
    s.status = if mode == ClipMode::Cut {
        tr!("actions.cut_items_use_paste_ctrl", items = n)
    } else {
        tr!("actions.copied_items_use_paste_ctrl", items = n)
    };
    s.clip = Some(Clip { mode, from: loc, items, picked_at: s.now });
}

/// Whether items of `from` can be copied or moved into `to` as it is: same disk, a Drive folder
/// of any account, from the computer up to a Drive folder, or from a Drive folder down to the
/// computer.
fn fits(from: &Location, to: &Location) -> bool {
    match (from, to) {
        (Location::Local(_) | Location::Found(_), Location::Local(_)) => true,
        (Location::Local(_) | Location::Found(_), Location::Drive { .. }) => drive_folder(to).is_some(),
        // Downloads only need the items, so any listing of them will do (Com estrela...),
        // except the shared drives list and Lixeira.
        (Location::Drive { .. } | Location::DriveSearch(_), Location::Local(_)) => items_editable(from),
        // Another account's folder too: on Google's side when one account sees both, else the
        // app carries the files across (see `drive_acting`).
        (Location::Drive { .. } | Location::DriveSearch(_), Location::Drive { .. }) => drive_folder(to).is_some(),
        (Location::Local(_) | Location::Found(_), Location::Server { .. }) => crate::servers::target(to).is_some(),
        (Location::Server { .. }, Location::Local(dst)) => !crate::network::is_server(dst),
        // Between servers, within one, and between a server and Drive: through the app.
        (Location::Server { .. }, Location::Server { .. }) => crate::servers::target(to).is_some(),
        (Location::Server { .. }, Location::Drive { .. }) => drive_folder(to).is_some(),
        (Location::Drive { .. } | Location::DriveSearch(_), Location::Server { .. }) => items_editable(from) && crate::servers::target(to).is_some(),
        _ => false,
    }
}

/// Whether `clip`'s picked-up items can paste into `to`.
pub(crate) fn clip_fits(clip: &Clip, to: &Location) -> bool {
    fits(&clip.from, to)
}

/// Whether Colar can paste the clip into pane `p`.
pub fn can_paste(s: &State, p: usize) -> bool {
    s.clip.as_ref().is_some_and(|c| clip_fits(c, &s.panes[p].loc))
}

/// The arrows between the panes: copies pane `from`'s selection into the folder pane `to`
/// shows, as Copiar there and Colar here would, without touching what Copiar picked up.
pub fn copy_across(s: &mut State, from: usize, to: usize) {
    let dest = s.panes[to].loc.clone();
    copy_into(s, from, dest);
}

/// [`copy_across`] into the folder `dest`: the one a pane shows, or one of a pane's tree.
pub fn copy_into(s: &mut State, from: usize, dest: Location) {
    let items = selected(s, from);
    if items.is_empty() {
        s.status = t!("actions.select_what_to_copy_in").into();
        return;
    }
    let loc = s.panes[from].loc.clone();
    if !items_editable(&loc) {
        return match loc {
            Location::Mock(_) => not_here(s, from),
            _ => s.status = t!("actions.cant_copy_from_here").into(),
        };
    }
    transfer_to(s, ClipMode::Copy, loc, items, dest);
}

/// Whether a drag of Drive or server items from `from` into `to` moves them: only within one
/// place, which moves them by itself (Google Drive folders an account sees both of, one server
/// or cloud account). Between places the app carries the bytes, and they're copied: the
/// originals stay.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn moves_in_place(s: &State, from: &Location, to: &Location) -> bool {
    match (from, to) {
        (Location::Drive { email, .. }, Location::Drive { .. }) => drive_acting(s, from, email, to, true).is_some(),
        (Location::Server { server: a, .. }, Location::Server { server: b, .. }) => a.id == b.id,
        _ => false,
    }
}

/// A drag of pane `from`'s selection let go over pane `to` in the same place: moves it there,
/// as Recortar here and Colar there would, without touching what was picked up. Where
/// Recortar can't take the items (Drive's views), they're copied. Drops go through
/// [`move_into`] now; only a test still drags pane to pane this way.
#[cfg(test)]
pub fn move_across(s: &mut State, from: usize, to: usize) {
    let dest = s.panes[to].loc.clone();
    move_into(s, from, dest);
}

/// A drag of pane `from`'s selection let go in the same place, moved into the folder `dest`:
/// the one a pane shows, or one of a pane's tree. As Recortar here and Colar there would,
/// without touching what was picked up; where Recortar can't take the items (Drive's views),
/// they're copied.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn move_into(s: &mut State, from: usize, dest: Location) {
    let loc = s.panes[from].loc.clone();
    if !cuttable(&loc) {
        return copy_into(s, from, dest);
    }
    let items = selected(s, from);
    if items.is_empty() {
        return;
    }
    transfer_to(s, ClipMode::Cut, loc, items, dest);
}

pub fn paste(s: &mut State, p: usize) {
    let to = s.panes[p].loc.clone();
    paste_into(s, to);
}

/// Whether `s.clip` can be pasted directly into `to`.
pub fn can_paste_to(s: &State, to: &Location) -> bool {
    let Some(clip) = &s.clip else { return false };
    editable(to) && clip_fits(clip, to)
}

/// Pastes `s.clip` into `to` (used both by the file list and by right-clicking a folder in the
/// navigation tree).
pub fn paste_into(s: &mut State, to: Location) {
    let Some(clip) = &s.clip else { return };
    let can_clear = clip_fits(clip, &to);
    let (mode, from, items) = (clip.mode, clip.from.clone(), clip.items.clone());
    // A cut is used once; a copy can be pasted again.
    if mode == ClipMode::Cut && can_clear {
        s.clip = None;
    }
    transfer_to(s, mode, from, items, to);
}

/// Whether moving `items` of `from` into `to` copies them instead: an encrypted folder kept in
/// what goes to another place is copied there, the original left: its entry and password name
/// this place, which moved away it couldn't be opened in.
pub(crate) fn copies_instead(s: &State, mode: ClipMode, from: &Location, items: &[Entry], to: &Location) -> bool {
    let same_place = matches!((from, to), (Location::Server { server: a, .. }, Location::Server { server: b, .. }) if a.id == b.id);
    mode == ClipMode::Cut && !same_place && crate::encrypted::holds_kept(s, from, items)
}

/// Copies or moves `items` of `from` into `to`, or says why it can't.
pub(crate) fn transfer_to(s: &mut State, mut mode: ClipMode, from: Location, items: Vec<Entry>, to: Location) {
    if (matches!(to, Location::Drive { .. }) && drive_folder(&to).is_none()) || (matches!(to, Location::Server { .. }) && !editable(&to)) {
        s.status = why_not(&to);
        return;
    }
    if !fits(&from, &to) {
        s.status = match (&from, &to) {
            (Location::Local(_) | Location::Found(_), Location::Drive { .. }) => open_drive_folder(),
            _ => t!("actions.cant_paste_here").into(),
        };
        return;
    }
    let kept_here = copies_instead(s, mode, &from, &items, &to);
    if kept_here {
        mode = ClipMode::Copy;
    }
    let reload = vec![to.clone(), from.clone()];
    let op = if mode == ClipMode::Cut { Op::Move } else { Op::Copy };
    match (&from, &to) {
        (Location::Local(_) | Location::Found(_), Location::Local(dst)) => {
            let sources = items.iter().filter_map(|e| from.local_path(e)).collect();
            local_transfer(s, op, sources, dst.clone(), reload, None);
        }
        (Location::Local(_) | Location::Found(_), Location::Drive { .. }) => {
            let sources = items.iter().filter_map(|e| from.local_path(e)).collect();
            upload(s, sources, &to, mode == ClipMode::Cut, reload);
        }
        (Location::Drive { .. } | Location::DriveSearch(_), Location::Local(dst)) => {
            let then = if mode == ClipMode::Cut { Then::Trash } else { Then::Nothing };
            download(s, &from, items, dst.clone(), then, reload);
        }
        (Location::Local(_) | Location::Found(_), Location::Server { .. }) => {
            let sources = items.iter().filter_map(|e| from.local_path(e)).collect();
            crate::servers::upload(s, sources, &to, mode == ClipMode::Cut, reload);
        }
        // Recortar takes the items off the server once they arrived.
        (Location::Server { .. }, Location::Local(dst)) => {
            let then = if mode == ClipMode::Cut { Then::Trash } else { Then::Nothing };
            crate::servers::download(s, &from, items, dst.clone(), then, reload);
        }
        // Recortar within one server is a rename; anything else copies through the app.
        (Location::Server { server: a, .. }, Location::Server { server: b, .. }) if a.id == b.id && mode == ClipMode::Cut => {
            crate::servers::move_within(s, &from, items, &to, reload)
        }
        (Location::Server { .. }, Location::Server { .. }) => crate::relay::between_servers(s, &from, items, &to, mode == ClipMode::Cut, reload),
        (Location::Server { .. }, Location::Drive { .. }) => crate::relay::server_to_drive(s, &from, items, &to, mode == ClipMode::Cut, reload),
        (Location::Drive { .. } | Location::DriveSearch(_), Location::Server { .. }) => crate::relay::drive_to_server(s, &from, items, &to, mode == ClipMode::Cut, reload),
        // Each account's items: on Google's side by an account that sees both folders, else
        // carried across by the app. One account after another, so each sees the names the
        // ones before took.
        (Location::Drive { .. } | Location::DriveSearch(_), Location::Drive { .. }) => {
            let groups = group_by_account(&from, items);
            let turns = Turn::queue(groups.len());
            for ((src, group), turn) in groups.into_iter().zip(turns) {
                match drive_acting(s, &from, &src, &to, mode == ClipMode::Cut) {
                    Some(who) => drive_within(s, mode, &from, group, &to, &who, reload.clone(), turn),
                    None => crate::relay::drive_to_drive(s, &src, &from, group, &to, mode == ClipMode::Cut, reload.clone(), turn),
                }
            }
        }
        _ => {}
    }
    if kept_here {
        s.status = t!("encrypted.copying_not_moving_it_holds").into();
    }
}

/// One of several jobs that write into one folder, each of which reads what's there first:
/// run one after another, each sees the names the ones before it took, and asks about them
/// rather than taking them too.
pub(crate) struct Turn {
    /// Which jobs are over, by their place in the queue.
    over: Arc<(std::sync::Mutex<Vec<bool>>, std::sync::Condvar)>,
    mine: usize,
}

impl Turn {
    /// The turns of `n` jobs, in order.
    pub(crate) fn queue(n: usize) -> Vec<Turn> {
        let over = Arc::new((std::sync::Mutex::new(vec![false; n]), std::sync::Condvar::new()));
        (0..n).map(|mine| Turn { over: over.clone(), mine }).collect()
    }

    /// Waits until every job before this one is over (it ran, failed, or never started).
    pub(crate) fn wait(&self) {
        let (over, changed) = &*self.over;
        let mut done = over.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        while !done[..self.mine].iter().all(|&d| d) {
            done = changed.wait(done).unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

/// The job is over however it ended, dropped without running included: the next may go.
impl Drop for Turn {
    fn drop(&mut self) {
        let (over, changed) = &*self.over;
        over.lock().unwrap_or_else(std::sync::PoisonError::into_inner)[self.mine] = true;
        changed.notify_all();
    }
}

/// The Google account that can copy (or with `moving`, move) the items of account `src` that
/// `from` lists into the Drive folder `to` shows, on Google's side: the account of both, or one
/// whose role in the other's shared drive allows it, as the shared drives it lists say. A copy
/// needs to read where the items are (any role) and to add where they go (a contributor's or
/// more); a move, to add and to take items out on both sides (a content manager's or a
/// manager's). `None` when no account can: the app carries the files across (see
/// [`crate::relay::drive_to_drive`]), and a drag copies them.
pub(crate) fn drive_acting(s: &State, from: &Location, src: &str, to: &Location, moving: bool) -> Option<String> {
    let (dst, _) = drive_folder(to)?;
    if src == dst {
        return Some(dst);
    }
    let shared = |loc: &Location| match loc {
        Location::Drive { space: Space::Shared { id, .. }, .. } => Some(id.clone()),
        _ => None,
    };
    let (in_from, in_to) = (shared(from), shared(to));
    let role = |email: &str, id: &str| s.shared_drive_roles.get(email).and_then(|drives| drives.get(id));
    let moves = |email: &str, id: &str| role(email, id).is_some_and(|r| r.can_add_children && r.can_trash_children);
    // Each side is the account's own (its My Drive, or what it lists), or a shared drive its
    // role there allows it in.
    let can = |email: &str| {
        let out = match &in_from {
            Some(id) if moving => moves(email, id),
            Some(id) => role(email, id).is_some(),
            None => email == src,
        };
        let into = match &in_to {
            Some(id) if moving => moves(email, id),
            Some(id) => role(email, id).is_some_and(|r| r.can_add_children),
            None => email == dst,
        };
        out && into
    };
    [src, dst.as_str()].into_iter().find(|email| can(email)).map(str::to_string)
}

/// Copies or moves `items` of `from` into the Drive folder `to` shows, on Google's side, as
/// account `who`, which sees both, once the jobs before it in `turn` are over.
#[allow(clippy::too_many_arguments)]
fn drive_within(s: &mut State, mode: ClipMode, from: &Location, items: Vec<Entry>, to: &Location, who: &str, reload: Vec<Location>, turn: Turn) {
    let op = if mode == ClipMode::Cut { Op::Move } else { Op::Copy };
    let (from, to) = (from.clone(), to.clone());
    // Copied out of a view (Com estrela...) or search, the items have no one folder they come from.
    let src = drive_folder(&from).map(|(_, id)| id).unwrap_or_default();
    let Some((_, dst)) = drive_folder(&to) else { return };
    let email = who.to_string();
    let ends = items.iter().map(|e| (End::drive_item(&from, e), End::drive(&to, None)));
    let batch = transfers::queue(&mut s.transfers, s.waker.clone(), op, ends);
    // Drive copies on its side: a file's bar fills when it's done; a folder's size isn't
    // known.
    for (p, e) in batch.rows().iter().zip(&items) {
        if let (false, Some(size)) = (e.is_dir, e.size) {
            p.size(size);
        }
    }
    let may_have_more = items.len() > 1 || items.iter().any(|e| e.is_dir);
    let resolver = (src != dst).then(|| make_resolver(s, op, may_have_more, &batch));
    let src_place = End::drive(&from, None).text;
    let dst_place = End::drive(&to, None).text;
    let who = email.clone();
    // As Google answers each call, the panes showing the two folders take what it did at once
    // (see `crate::placed`), rather than when the whole job is over and both are read again.
    let tell = teller(s);
    // A move leaves a folder; from a view or a search, nothing listed there changes.
    let left_from = drive_folder(&from).is_some().then(|| from.clone());
    let into = to.clone();
    let place = move |left: Option<(Location, String)>, arrived: Option<DriveFile>| {
        tell(Msg::Placed(Box::new(Placed { left, arrived: arrived.map(|f| (into.clone(), crate::entry_of(f))) })));
    };
    // The folders the panes keep up with as Google answers; search results the items left are
    // searched again at the end, where they may or may not still match.
    let folders: Vec<Location> = std::iter::once(to.clone()).chain(left_from.clone()).collect();
    let settle = teller(s);
    undo::drive_job(s, &email, reload, move |n| transfer_words(op, n), move |d, rec| {
        // Held until the job is over, which lets the next one go.
        let turn = turn;
        turn.wait();
        // Whether the panes took every change as it happened: a folder merged into another, or
        // an item that failed partway, leaves them to be read again at the end.
        let all_told = std::sync::atomic::AtomicBool::new(true);
        let arrived = |f: DriveFile| place(None, Some(f));
        let moved = |left: Option<Location>, id: &str, f: DriveFile| place(left.map(|l| (l, id.to_string())), Some(f));
        let replaced = |id: &str| place(Some((folders[0].clone(), id.to_string())), None);
        let mut existing: std::collections::HashMap<String, DriveFile> = std::collections::HashMap::new();
        let mut taken: std::collections::HashSet<String> = std::collections::HashSet::new();
        if src != dst {
            d.list(&dst, None, |page, _| {
                for f in page {
                    taken.insert(f.name.clone());
                    existing.entry(f.name.clone()).or_insert(f);
                }
                true
            })?;
        }
        let mut each = |i: usize, p: &ops::Progress| -> Result<(), String> {
            let e = &items[i];
            // Shortcuts are copied as shortcuts, not followed into their target.
            let file = DriveFile { is_dir: e.is_dir && e.target.is_none(), target: None, ..drive_file(e) };
            let copy = |name: &str| {
                let made = d.copy(&file, &dst, name)?;
                rec.add([Step::DriveTrash { email: who.clone(), id: made.id.clone(), name: made.name.clone(), empty: false }]);
                arrived(made);
                Ok(())
            };
            // Picked up from a view or a search (Com estrela, Recentes, the results of
            // one account or of all): the item's folder isn't known here, so Drive says
            // where it is now, and a cut moves it from there.
            let src = if mode == ClipMode::Cut && src.is_empty() {
                let Some(from) = d.status(&e.id)?.parents.into_iter().next() else {
                    return Err(t!("actions.this_item_isnt_in_a")
                    .into());
                };
                from
            } else {
                src.clone()
            };
            // The folder a move takes it out of: the one the pane shows, or else the one Drive
            // said it's in, which a pane may show (`crate::placed` finds panes by their folder).
            let left = left_from.clone().or_else(|| {
                let email = item_account(&from, e).unwrap_or(&who).to_string();
                (mode == ClipMode::Cut).then(|| Location::Drive { email, space: Space::MyDrive, path: vec![(src.clone(), String::new())] })
            });
            if src == dst {
                return match mode {
                    ClipMode::Copy => copy(&tr!("actions.copy_of_name", name = e.name)),
                    ClipMode::Cut => Ok(()),
                };
            }
            let Some(ex) = existing.get(&e.name).cloned() else {
                taken.insert(e.name.clone());
                return match mode {
                    ClipMode::Copy => copy(&e.name),
                    ClipMode::Cut => {
                        let there = d.move_to(&e.id, &src, &dst)?;
                        rec.add([Step::DriveMove { email: who.clone(), id: e.id.clone(), name: e.name.clone(), from: dst.clone(), to: src.clone() }]);
                        moved(left.clone(), &e.id, there);
                        Ok(())
                    }
                };
            };
            if file.is_dir && ex.is_dir {
                // What a merge changes is inside the folders: the panes read them at the end.
                all_told.store(false, Ordering::Relaxed);
                let res = resolver.as_ref().expect("resolver when src != dst");
                let mut kept = false;
                merge_drive_into(d, &who, &file.id, &ex.id, mode == ClipMode::Cut, &src_place, &dst_place, res, rec, &|| p.cancelled(), &mut kept)?;
                if mode == ClipMode::Cut && !kept {
                    d.trash(&file.id)?;
                    rec.add([Step::DriveRestore { email: who.clone(), id: file.id.clone(), name: file.name.clone(), empty: false }]);
                }
                return Ok(());
            }
            let res = resolver.as_ref().expect("resolver when src != dst");
            let free = conflict::numbered_name(&e.name, file.is_dir, |n| taken.contains(n));
            let src_ref = (!file.is_dir).then(|| crate::compare::CompareRef::Drive {
                email: who.clone(),
                file: drive_file(e),
            });
            let dst_ref = (!ex.is_dir).then(|| crate::compare::CompareRef::Drive {
                email: who.clone(),
                file: ex.clone(),
            });
            let decision = res.resolve_with_refs(
                conflict::FileInfo::entry(e, src_place.clone()),
                conflict::FileInfo::drive(&ex, dst_place.clone()),
                src_ref,
                dst_ref,
                free.clone(),
                || p.cancelled(),
            );
            match decision {
                conflict::Decision::Cancel => Err(ops::CANCELLED.into()),
                conflict::Decision::Skip => {
                    p.skip();
                    Ok(())
                }
                conflict::Decision::Replace if !file.is_dir && !ex.is_dir => {
                    match mode {
                        ClipMode::Copy => {
                            copy(&e.name)?;
                        }
                        ClipMode::Cut => {
                            let there = d.move_to(&e.id, &src, &dst)?;
                            rec.add([Step::DriveMove { email: who.clone(), id: e.id.clone(), name: e.name.clone(), from: dst.clone(), to: src.clone() }]);
                            moved(left.clone(), &e.id, there);
                        }
                    }
                    d.trash(&ex.id)?;
                    replaced(&ex.id);
                    rec.add([Step::DriveRestore { email: who.clone(), id: ex.id, name: ex.name, empty: false }]);
                    Ok(())
                }
                conflict::Decision::KeepBoth | conflict::Decision::Replace => {
                    let free = conflict::numbered_name(&e.name, file.is_dir, |n| taken.contains(n));
                    taken.insert(free.clone());
                    match mode {
                        ClipMode::Copy => copy(&free),
                        ClipMode::Cut => {
                            d.move_to(&e.id, &src, &dst)?;
                            let there = d.rename(&e.id, &free)?;
                            rec.add([Step::DriveMove { email: who.clone(), id: e.id.clone(), name: free, from: dst.clone(), to: src.clone() }]);
                            moved(left.clone(), &e.id, there);
                            Ok(())
                        }
                    }
                }
            }
        };
        let done = batch.run(|i, p| {
            let result = each(i, p);
            if result.is_err() {
                all_told.store(false, Ordering::Relaxed);
            }
            result
        });
        if all_told.load(Ordering::Relaxed) {
            settle(Msg::Settled(folders));
        }
        done
    });
}

/// One item a Drive job moved, copied, replaced or renamed, as Google answered (see
/// `crate::placed`).
pub(crate) struct Placed {
    /// The folder it left, and its id: moved out, or replaced by one that arrived.
    pub left: Option<(Location, String)>,
    /// The folder it arrived in, and the item as Google now has it there: a renamed item
    /// arrives where it already was, and takes the place of its old row.
    pub arrived: Option<(Location, Entry)>,
}

/// Sends `msg` to the window from a job's thread, and wakes it to take it at once.
pub(crate) fn teller(s: &State) -> impl Fn(Msg) + Send + 'static {
    let (out, wake) = (s.outbox.clone(), s.waker.clone());
    move |msg| {
        let _ = out.send(msg);
        if let Some(w) = &wake {
            w();
        }
    }
}

/// The [`Msg::Placed`] for Drive item `item`, listed in `loc`, which Google just renamed as
/// `file` says: its row shows the new name at once, rather than when the whole job is over
/// and the folder is read again. It keeps where a search found it, which Google's answer
/// doesn't tell.
pub(crate) fn renamed_on_drive(loc: &Location, item: &Entry, file: DriveFile) -> Msg {
    let entry = Entry { drive_origin: item.drive_origin.clone(), ..crate::entry_of(file) };
    Msg::Placed(Box::new(Placed { left: None, arrived: Some((loc.clone(), entry)) }))
}

/// What a Drive rename job in `loc` sends once every item is renamed: a folder, whose panes
/// took each new name as Google answered, isn't read again at the end ([`Msg::Settled`]).
/// Search results and the views (Recentes, Com estrela) are, as a new name may change what
/// they list.
pub(crate) fn rename_settled(loc: &Location) -> Option<Msg> {
    drive_folder(loc).is_some().then(|| Msg::Settled(vec![loc.clone()]))
}

/// Copies or moves `sources` into the folder `dst` on a background thread, a row each in the
/// transfer queue: first every size is added up, then each item goes, chunk by chunk.
pub fn local_transfer(
    s: &mut State,
    op: Op,
    sources: Vec<PathBuf>,
    dst: PathBuf,
    reload: Vec<Location>,
    resolver: Option<Resolver>,
) {
    let to = End::local(&dst);
    let batch = transfers::queue(&mut s.transfers, s.waker.clone(), op, sources.iter().map(|p| (End::local(p), to.clone())));
    let resolver = resolver.unwrap_or_else(|| {
        let may_have_more = sources.len() > 1 || sources.iter().any(|p| p.is_dir());
        make_resolver(s, op, may_have_more, &batch)
    });
    // Copies where there's no Recycle Bin (a shared folder, WSL, a USB stick) aren't kept for Desfazer,
    // which would have to delete them for good.
    let recyclable = undo::has_recycle_bin(&dst);
    let max_threads = s.local_transfers_cap;
    undo::local_job(s, reload, move |n| transfer_words(op, n), move |rec| {
        let move_item = op == Op::Move;
        let n = ops::copy_threads_capped(move_item, &sources, &dst, max_threads);
        // What Desfazer keeps of a row that went.
        let record = |outcome: ops::TransferOutcome| match outcome {
            ops::TransferOutcome::Copied { made, replaced: false } if recyclable => {
                rec.add([Step::Recycle { path: made }]);
            }
            ops::TransferOutcome::Moved { from, to, replaced: false } if to != from => {
                rec.add([Step::Move { from: to, to: from }]);
            }
            _ => {}
        };
        let each = |i: usize, p: &ops::Progress| -> Result<(), String> { ops::transfer_local_capped(&sources[i], &dst, move_item, p, Some(&resolver), max_threads).map(record) };
        if n <= 1 {
            for (p, path) in batch.rows().iter().zip(&sources) {
                p.size(ops::measure(path, &|| p.cancelled()));
            }
            return batch.run(each);
        }
        // Files and folders whose name is free share one pool of `n` copies; names that may
        // clash go after, one at a time, in selection order. `transfer_fresh` sizes each pooled
        // row while gathering its files (one walk instead of two).
        let (together, in_turn) = ops::split_rows(&sources, &dst);
        let rows: Vec<(&std::path::Path, &ops::Progress)> = together.iter().map(|&i| (sources[i].as_path(), &*batch.rows()[i])).collect();
        let pooled = rows.len() > 1;
        ops::transfer_fresh(&rows, &dst, move_item, n, &|k, result| {
            let p = &batch.rows()[together[k]];
            let result = result.map(record);
            if p.stage() != ops::Stage::Skipped {
                if pooled {
                    p.end_pooled(result);
                } else {
                    p.end(result);
                }
            }
        });
        if pooled && let Some(&first) = together.first() {
            batch.rows()[first].wake_now();
        }
        // Multiple existing-folder merges share one pool of `n` copies too, preserving cross-folder
        // interleaving instead of running one merged folder after another.
        let (merges, rest) = ops::split_merge_rows(&sources, &in_turn, &dst);
        if merges.len() > 1 {
            let merge_rows: Vec<(&std::path::Path, &ops::Progress)> = merges.iter().map(|&i| (sources[i].as_path(), &*batch.rows()[i])).collect();
            ops::transfer_merged(&merge_rows, &dst, move_item, Some(&resolver), n, &|k, result| {
                let p = &batch.rows()[merges[k]];
                let result = result.map(record);
                if p.stage() != ops::Stage::Skipped {
                    p.end_pooled(result);
                }
            });
            if let Some(&first) = merges.first() {
                batch.rows()[first].wake_now();
            }
            for &i in &rest {
                let p = &batch.rows()[i];
                p.size(ops::measure(&sources[i], &|| p.cancelled()));
            }
            batch.run_rows(&rest, each);
        } else {
            for &i in &in_turn {
                let p = &batch.rows()[i];
                p.size(ops::measure(&sources[i], &|| p.cancelled()));
            }
            batch.run_rows(&in_turn, each);
        }
        batch.summary()
    });
}

/// Desfazer's words for a copy or a move of `n` items.
fn transfer_words(op: Op, n: usize) -> String {
    match op {
        Op::Move => tr!("actions.move_items", items = count(n)),
        _ => tr!("actions.copy_items", items = count(n)),
    }
}

/// Builds a batch-scoped conflict [`Resolver`] that prompts via [`Msg::Conflict`] and cancels
/// every row in `batch` if the user cancels the dialog.
pub fn make_resolver(s: &State, op: Op, may_have_more: bool, batch: &transfers::Batch) -> Resolver {
    let out = s.outbox.clone();
    let wake = s.waker.clone();
    let rows: Vec<Arc<ops::Progress>> = batch.rows().to_vec();
    Resolver::new(
        op,
        may_have_more,
        Arc::new(move |prompt| {
            let _ = out.send(Msg::Conflict(Box::new(prompt)));
            if let Some(w) = &wake {
                w();
            }
        }),
        Some(Arc::new(move || {
            for r in &rows {
                r.cancel();
            }
        })),
    )
}

/// Shows a conflict prompt immediately if no dialog is open, else queues it.
pub fn enqueue_conflict(s: &mut State, prompt: Prompt) {
    if prompt.is_stale() {
        return;
    }
    if s.dialog.is_none() {
        s.dialog = Some(Dialog::Conflict(Box::new(prompt)));
    } else {
        s.conflict_waiting.push_back(prompt);
    }
}

/// Toggles "Aplicar a todos os conflitos" on the open conflict dialog.
pub fn toggle_conflict_all(s: &mut State) {
    if let Some(Dialog::Conflict(prompt)) = &mut s.dialog {
        prompt.apply_all = !prompt.apply_all;
    }
}

/// Delivers the user's choice (or `None` to cancel the batch) to the waiting worker thread.
pub fn answer_conflict(s: &mut State, choice: Option<Choice>) {
    let Some(Dialog::Conflict(mut prompt)) = s.dialog.take() else { return };
    if let Some(tx) = prompt.reply.take() {
        let reply = match choice {
            Some(c) => Reply::Choose { choice: c, apply_all: prompt.apply_all },
            None => Reply::Cancel,
        };
        let _ = tx.send(reply);
    }
    next_conflict(s);
    next_plugin_move(s);
}

/// Opens the next queued conflict prompt once no dialog is open (skipping stale ones).
pub fn next_conflict(s: &mut State) {
    while s.dialog.is_none() {
        let Some(prompt) = s.conflict_waiting.pop_front() else { break };
        if !prompt.is_stale() {
            s.dialog = Some(Dialog::Conflict(Box::new(prompt)));
        }
    }
}

/// Shows a plugin move confirmation prompt immediately if no dialog is open, else queues it.
pub fn enqueue_plugin_move(s: &mut State, prompt: crate::plugins::MovePrompt) {
    if prompt.is_stale() {
        return;
    }
    if s.dialog.is_none() {
        s.dialog = Some(Dialog::PluginMove(Box::new(prompt)));
    } else {
        s.plugin_move_waiting.push_back(prompt);
    }
}

/// Starts the queued plugin move with `KeepBoth`, resolves its JS Promise, and advances any waiting dialog.
pub fn confirm_plugin_move(s: &mut State) {
    let Some(Dialog::PluginMove(mut prompt)) = s.dialog.take() else { return };
    if prompt.is_stale() {
        next_conflict(s);
        next_plugin_move(s);
        return;
    }
    let raw_sources = std::mem::take(&mut prompt.sources);
    let dst = prompt.dst.clone();
    let reload = std::mem::take(&mut prompt.reload);
    if !raw_sources.is_empty() {
        match s.plugins.revalidate_move(&raw_sources, &dst) {
            Ok(sources) => {
                let n = sources.len();
                if !sources.is_empty() {
                    local_transfer(s, Op::Move, sources, dst, reload, Some(Resolver::fixed(Choice::KeepBoth)));
                }
                prompt.settle_queued(n);
            }
            Err(err) => {
                crate::fail(s, err);
                prompt.settle_cancelled();
            }
        }
    } else {
        prompt.settle_queued(0);
    }
    next_conflict(s);
    next_plugin_move(s);
}

/// Cancels the open plugin move dialog, settles its JS Promise with `{ cancelled: true }`, and
/// advances any waiting dialog.
pub fn cancel_plugin_move(s: &mut State) {
    let Some(Dialog::PluginMove(mut prompt)) = s.dialog.take() else { return };
    prompt.settle_cancelled();
    next_conflict(s);
    next_plugin_move(s);
}

/// Opens the next queued plugin move prompt once no dialog is open (skipping stale ones).
pub fn next_plugin_move(s: &mut State) {
    while s.dialog.is_none() {
        let Some(prompt) = s.plugin_move_waiting.pop_front() else { break };
        if !prompt.is_stale() {
            s.dialog = Some(Dialog::PluginMove(Box::new(prompt)));
        }
    }
}

/// What a pane showing Drive folder `to` lists, for an upload into it to check names against
/// without asking Google. `None` (the job lists the folder) while another send into it is
/// under way: the pane is read again only when that send ends, so it lacks the files it
/// already put there, and they would go up twice.
fn known_listing(s: &State, to: &Location, dest: &End) -> Option<Vec<crate::uploads::Existing>> {
    if s.transfers.iter().any(|t| t.to == *dest && !t.progress.over()) {
        return None;
    }
    s.panes
        .iter()
        .find(|p| p.loc == *to && !p.loading && p.error.is_none())
        .map(|p| p.entries.iter().map(crate::uploads::Existing::of_entry).collect())
}

/// Uploads `sources` (files and folders on the computer) into the Drive folder `to` shows, a
/// row each in the queue. With `remove` (Recortar), each original goes to the Recycle Bin once
/// all of it arrived.
pub fn upload(s: &mut State, sources: Vec<PathBuf>, to: &Location, remove: bool, reload: Vec<Location>) {
    let Some((email, parent)) = drive_folder(to) else {
        s.status = open_drive_folder();
        return;
    };
    let dest = End::drive(to, None);
    let initial_existing = known_listing(s, to, &dest);
    let (sources, under_way) = transfers::not_under_way(&s.transfers, sources, &dest);
    if under_way > 0 {
        s.status = tn!("transfers.already_under_way", under_way);
    }
    if sources.is_empty() {
        return;
    }
    let op = if remove { Op::Move } else { Op::Upload };
    let batch = transfers::queue(&mut s.transfers, s.waker.clone(), op, sources.iter().map(|p| (End::local(p), dest.clone())));
    let at_once = s.settings.uploads.into();
    s.upload_slots.set_limit(at_once);
    let slots = s.upload_slots.clone();
    let may_have_more = sources.len() > 1 || sources.iter().any(|p| p.is_dir());
    let resolver = make_resolver(s, op, may_have_more, &batch);
    let dst_place = dest.text;
    drive_job(s, &email.clone(), reload, move |d| {
        crate::uploads::run_with_conflict(d, &email, &batch, &sources, &parent, &dst_place, initial_existing, remove, at_once, &slots, Some(&resolver))
    });
}

#[allow(clippy::too_many_arguments)]
fn merge_drive_into(
    d: &Drive,
    who: &str,
    src_folder: &str,
    dst_folder: &str,
    move_item: bool,
    src_place: &str,
    dst_place: &str,
    resolver: &Resolver,
    rec: &undo::Rec,
    cancelled: &dyn Fn() -> bool,
    kept: &mut bool,
) -> Result<(), String> {
    let mut src_kids = Vec::new();
    d.list(src_folder, None, |page, _| {
        src_kids.extend(page);
        true
    })?;
    let mut existing: std::collections::HashMap<String, DriveFile> = std::collections::HashMap::new();
    let mut taken: std::collections::HashSet<String> = std::collections::HashSet::new();
    d.list(dst_folder, None, |page, _| {
        for f in page {
            taken.insert(f.name.clone());
            existing.entry(f.name.clone()).or_insert(f);
        }
        true
    })?;
    for child in src_kids {
        if cancelled() {
            return Err(ops::CANCELLED.into());
        }
        let Some(ex) = existing.get(&child.name).cloned() else {
            taken.insert(child.name.clone());
            if move_item {
                d.move_to(&child.id, src_folder, dst_folder)?;
                rec.add([Step::DriveMove {
                    email: who.to_string(),
                    id: child.id,
                    name: child.name,
                    from: dst_folder.to_string(),
                    to: src_folder.to_string(),
                }]);
            } else {
                let made = d.copy(&child, dst_folder, &child.name)?;
                rec.add([Step::DriveTrash { email: who.to_string(), id: made.id, name: made.name, empty: false }]);
            }
            continue;
        };
        if child.is_dir && child.target.is_none() && ex.is_dir && ex.target.is_none() {
            let child_src = if src_place.is_empty() { shown(&child.name) } else { format!("{src_place}{}{}", crate::model::SHOWN_SEP, shown(&child.name)) };
            let child_dst = if dst_place.is_empty() { shown(&ex.name) } else { format!("{dst_place}{}{}", crate::model::SHOWN_SEP, shown(&ex.name)) };
            let mut sub_kept = false;
            merge_drive_into(d, who, &child.id, &ex.id, move_item, &child_src, &child_dst, resolver, rec, cancelled, &mut sub_kept)?;
            if sub_kept {
                *kept = true;
            } else if move_item {
                d.trash(&child.id)?;
                rec.add([Step::DriveRestore { email: who.to_string(), id: child.id, name: child.name, empty: false }]);
            }
            continue;
        }
        let free = conflict::numbered_name(&child.name, child.is_dir, |n| taken.contains(n));
        let src_ref = (!child.is_dir).then(|| crate::compare::CompareRef::Drive {
            email: who.to_string(),
            file: child.clone(),
        });
        let dst_ref = (!ex.is_dir).then(|| crate::compare::CompareRef::Drive {
            email: who.to_string(),
            file: ex.clone(),
        });
        let decision = resolver.resolve_with_refs(
            conflict::FileInfo::drive(&child, src_place.to_string()),
            conflict::FileInfo::drive(&ex, dst_place.to_string()),
            src_ref,
            dst_ref,
            free,
            cancelled,
        );
        match decision {
            conflict::Decision::Cancel => return Err(ops::CANCELLED.into()),
            conflict::Decision::Skip => {
                *kept = true;
            }
            conflict::Decision::Replace if !child.is_dir && !ex.is_dir => {
                if move_item {
                    d.move_to(&child.id, src_folder, dst_folder)?;
                    rec.add([Step::DriveMove {
                        email: who.to_string(),
                        id: child.id,
                        name: child.name,
                        from: dst_folder.to_string(),
                        to: src_folder.to_string(),
                    }]);
                } else {
                    let made = d.copy(&child, dst_folder, &child.name)?;
                    rec.add([Step::DriveTrash { email: who.to_string(), id: made.id, name: made.name, empty: false }]);
                }
                d.trash(&ex.id)?;
                rec.add([Step::DriveRestore { email: who.to_string(), id: ex.id, name: ex.name, empty: false }]);
            }
            conflict::Decision::KeepBoth | conflict::Decision::Replace => {
                let free = conflict::numbered_name(&child.name, child.is_dir, |n| taken.contains(n));
                taken.insert(free.clone());
                if move_item {
                    d.move_to(&child.id, src_folder, dst_folder)?;
                    d.rename(&child.id, &free)?;
                    rec.add([Step::DriveMove {
                        email: who.to_string(),
                        id: child.id,
                        name: free,
                        from: dst_folder.to_string(),
                        to: src_folder.to_string(),
                    }]);
                } else {
                    let made = d.copy(&child, dst_folder, &free)?;
                    rec.add([Step::DriveTrash { email: who.to_string(), id: made.id, name: made.name, empty: false }]);
                }
            }
        }
    }
    Ok(())
}

/// A listed Drive item as the Drive client takes it.
pub fn drive_file(e: &Entry) -> DriveFile {
    DriveFile {
        id: e.id.clone(),
        name: e.name.clone(),
        is_dir: e.is_dir,
        size: e.size,
        modified: e.modified,
        mime: e.mime.clone().unwrap_or_default(),
        target: e.target.clone(),
        md5: e.md5.clone(),
        starred: e.starred,
        drive_id: e.drive_origin.as_deref().and_then(|o| o.shared_drive.as_ref().map(|(id, _)| id.clone())),
        owned_by_me: e.drive_origin.as_deref().map(|o| o.owned_by_me),
    }
}

/// What happens once a download row's files all arrived.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Then {
    Nothing,
    /// Recortar and Colar: the original goes to the Drive trash, from where it can be restored.
    Trash,
    /// Abrir: the file opens with its program.
    Open,
}

/// Downloads `items` of the Drive location `from` into the folder `dst` on the computer, a row
/// each in the queue; then `then`.
pub fn download(s: &mut State, from: &Location, items: Vec<Entry>, dst: PathBuf, then: Then, reload: Vec<Location>) {
    let groups = group_by_account(from, items);
    if groups.is_empty() {
        s.status = t!("actions.cant_download_from_here").into();
        return;
    }
    let to = End::local(&dst);
    let (at_once, segmented) = (s.settings.downloads.into(), s.settings.segmented_downloads);
    s.download_slots.set_limit(at_once);
    let slots = s.download_slots.clone();
    // Desfazer sends what arrived to the Recycle Bin (not where there's none), and after
    // Recortar takes the originals out of the Drive trash. Abrir isn't kept.
    let recyclable = undo::has_recycle_bin(&dst);
    let op = if then == Then::Trash { Op::Move } else { Op::Copy };
    let src_root = End::drive(from, None).text;
    // Items of several accounts (a search of all of them): a batch each, every one asking
    // about the names taken in the destination.
    for (email, group) in groups {
        let batch = transfers::queue(&mut s.transfers, s.waker.clone(), op, group.iter().map(|e| (End::drive_item(from, e), to.clone())));
        let files: Vec<DriveFile> = group.iter().map(drive_file).collect();
        let may_have_more = group.len() > 1 || group.iter().any(|e| e.is_dir);
        let resolver = (then != Then::Open).then(|| make_resolver(s, Op::Download, may_have_more, &batch));
        let who = email.clone();
        let dst = dst.clone();
        let reload = reload.clone();
        let slots = slots.clone();
        let src_root = src_root.clone();
        undo::drive_job(s, &email, reload, move |n| transfer_words(op, n), move |d, rec| {
            let finish = |i: usize, path: &std::path::Path, created: bool, kept: bool| {
                let f = &files[i];
                let arrived = (created && recyclable).then(|| Step::Recycle { path: path.to_path_buf() });
                match then {
                    Then::Nothing => {
                        if let Some(step) = arrived {
                            rec.add([step]);
                        }
                        Ok(())
                    }
                    Then::Trash => {
                        if !kept {
                            d.trash(&f.id)?;
                            rec.add(arrived.into_iter().chain([Step::DriveRestore { email: who.clone(), id: f.id.clone(), name: f.name.clone(), empty: false }]));
                        } else if let Some(step) = arrived {
                            rec.add([step]);
                        }
                        Ok(())
                    }
                    Then::Open => ops::open(path),
                }
            };
            crate::downloads::run(d, &who, &batch, &files, &dst, &src_root, at_once, segmented, &slots, resolver.as_ref(), &finish)
        });
    }
}

/// Pesquisar: the words in pane `p`'s search field, where the pane is: a folder with what's
/// under it, a whole shared drive, My Drive; from Drive's views, everything; or the explicit
/// scope chosen in `s.search_scope[p]`. Emptied over Drive's results, the field takes the pane
/// out of them (see [`leave_drive_results`]); in a folder opened from them, back to them (see
/// [`back_to_drive_results`]).
pub fn search(s: &mut State, p: usize) {
    let words = s.search[p].text.clone();
    s.history.add_search(&words);
    // A search ran: ↑ starts again from its words, even when they were the newest already
    // (brought back with ↑ itself) and the list didn't change.
    s.history.search[p].reset();
    if s.panes[p].loc.is_local() || s.panes[p].loc == Location::Computer {
        return search_computer(s, p);
    }
    if let Location::Server { .. } = s.panes[p].loc {
        return search_server(s, p);
    }
    let text = words.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        if s.panes[p].loc.is_drive_search() {
            leave_drive_results(s, p);
        } else if s.panes[p].loc.in_drive_search() {
            back_to_drive_results(s, p);
        }
        return;
    }
    let to = match (&s.panes[p].loc, s.search_scope[p]) {
        (Location::Drive { .. } | Location::DriveSearch(_), DriveSearchScope::AllAccounts) if s.accounts.len() >= 2 => {
            Some(Location::DriveSearch(Box::new(DriveSearch { text })))
        }
        (Location::Drive { email, .. }, DriveSearchScope::Account) => Some(Location::Drive {
            email: email.clone(),
            space: Space::Search(Box::new(crate::model::Search {
                text,
                within: openexplorer_gdrive::search::Within::Everything,
                place: all_of_drive(),
            })),
            path: Vec::new(),
        }),
        (Location::DriveSearch(_), _) => Some(Location::DriveSearch(Box::new(DriveSearch { text }))),
        (loc, _) => search_from(loc, &text),
    };
    if let Some(to) = to {
        crate::navigate(s, p, to);
    }
}

/// The × in pane `p`'s search field: empties it and leaves the results it led to, as Enter on
/// an emptied field does.
pub fn clear_search(s: &mut State, p: usize) {
    s.search[p] = TextEdit::new("");
    s.history.search[p].reset();
    search(s, p);
}

/// Out of Drive's results in pane `p`, back to where the searching started: the last place in
/// Voltar that isn't results, past every search and scope change made from there, which go to
/// Avançar as Voltar would put them. With no such place (a tab that opened on the results), the
/// shared drive searched or the account's My Drive; from a search of every account, the first
/// account's (Este Computador with none left). The results left stay in Avançar.
fn leave_drive_results(s: &mut State, p: usize) {
    use openexplorer_gdrive::search::Within;
    let pane = &mut s.panes[p];
    // The results passed on the way; with no other place behind them, all of Voltar.
    let passed = match pane.back.iter().rposition(|l| !l.is_drive_search()) {
        Some(i) => pane.back.split_off(i + 1),
        None => std::mem::take(&mut pane.back),
    };
    pane.forward.push(pane.loc.clone());
    pane.forward.extend(passed.into_iter().rev());
    let to = pane.back.pop().unwrap_or_else(|| match &pane.loc {
        Location::Drive { email, space: Space::Search(q), .. } => match &q.within {
            Within::SharedDrive(id) => Location::drive(email.clone(), Space::Shared { id: id.clone(), name: crate::model::typed(&q.place) }),
            _ => Location::drive(email.clone(), Space::MyDrive),
        },
        _ => s.accounts.first().map_or(Location::Computer, |a| Location::drive(a.email.clone(), Space::MyDrive)),
    });
    crate::switch(s, p, to);
}

/// From a folder opened among Drive's results in pane `p` (however deep), a step out of the
/// search, as Explorer goes: back to the results, their words in the field again. The folders
/// passed on the way go to Avançar, as Voltar would put them. With the results not behind it (a
/// tab that opened on the folder), the results of the search the folder came from.
fn back_to_drive_results(s: &mut State, p: usize) {
    let pane = &mut s.panes[p];
    let behind = match pane.back.iter().rposition(Location::is_drive_search) {
        Some(i) => {
            let passed = pane.back.split_off(i + 1);
            pane.forward.push(pane.loc.clone());
            pane.forward.extend(passed.into_iter().rev());
            pane.back.pop()
        }
        None => None,
    };
    let to = match (behind, &pane.loc) {
        (Some(results), _) => results,
        (None, Location::Drive { email, space, .. }) => {
            pane.forward.push(pane.loc.clone());
            Location::drive(email.clone(), space.clone())
        }
        (None, _) => return,
    };
    let words = match &to {
        Location::Drive { space: Space::Search(q), .. } => Some(q.text.clone()),
        Location::DriveSearch(q) => Some(q.text.clone()),
        _ => None,
    };
    crate::switch(s, p, to);
    if let Some(words) = words {
        s.search[p] = TextEdit::new(words);
    }
}

/// Searches the computer for the words in pane `p`'s field, under the folder the pane shows (or
/// where its results looked). From results, the new ones take their place rather than adding a
/// step to Voltar, so typing a word letter by letter goes back in one step. Emptied, the field
/// takes the pane back to the folder searched.
pub fn search_computer(s: &mut State, p: usize) {
    let text = s.search[p].text.clone();
    s.searched[p] = text.clone();
    let loc = s.panes[p].loc.clone();
    let within = match &loc {
        Location::Local(dir) => Some(dir.clone()),
        Location::Found(f) => f.within.clone(),
        // From Este Computador, the whole computer.
        Location::Computer => None,
        _ => return,
    };
    if text.trim().is_empty() {
        if matches!(loc, Location::Found(_)) {
            // Back to where the search started from: Voltar's last step (a folder, Este
            // Computador), or the folder searched, or Este Computador for the whole computer.
            match (s.panes[p].back.last(), within) {
                (Some(Location::Local(_) | Location::Computer), _) => crate::go_back(s, p),
                (_, Some(dir)) => crate::switch(s, p, Location::Local(dir)),
                (_, None) => crate::switch(s, p, Location::Computer),
            }
        }
        return;
    }
    let to = Location::Found(Box::new(crate::finder::found(&text, within)));
    if matches!(loc, Location::Found(_)) {
        crate::switch(s, p, to);
    } else {
        crate::navigate(s, p, to);
    }
}

/// Searches the server folder pane `p` shows (or where its results looked) for the words in
/// its field, reading the folders below it; as on the computer, typing replaces the results in
/// place and an emptied field goes back to the folder.
pub fn search_server(s: &mut State, p: usize) {
    let text = s.search[p].text.split_whitespace().collect::<Vec<_>>().join(" ");
    s.searched[p] = s.search[p].text.clone();
    let Location::Server { server, path, find } = s.panes[p].loc.clone() else { return };
    let results = find.is_some();
    if text.is_empty() {
        if results {
            match s.panes[p].back.last() {
                Some(Location::Server { find: None, .. }) => crate::go_back(s, p),
                _ => crate::switch(s, p, crate::servers::folder(&server, path)),
            }
        }
        return;
    }
    let to = Location::Server { server, path, find: Some(text) };
    if results {
        crate::switch(s, p, to);
    } else {
        crate::navigate(s, p, to);
    }
}

/// Installs the search service, Windows asking for an administrator's permission, and searches
/// again in the panes waiting on it.
pub fn install_finder(s: &mut State) {
    if s.installing_finder {
        return;
    }
    s.installing_finder = true;
    s.status = t!("actions.installing_the_search_service_windows").into();
    let reload: Vec<Location> = s.panes.iter().map(|p| p.loc.clone()).filter(|l| matches!(l, Location::Found(_))).collect();
    crate::background(s, move |emit| emit(crate::Msg::Installed { reload, result: crate::finder::install() }));
}

/// Where searching `text` from `loc` leads: its results, scoped as [`search`] says.
fn search_from(loc: &Location, text: &str) -> Option<Location> {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let Location::Drive { email, .. } = loc else { return None };
    if text.is_empty() {
        return None;
    }
    let (within, place) = search_scope(loc)?;
    Some(Location::Drive { email: email.clone(), space: Space::Search(Box::new(crate::model::Search { text, within, place })), path: Vec::new() })
}

/// Where a search from `loc` looks, and that place in words; `None` off Drive.
pub(crate) fn search_scope(loc: &Location) -> Option<(openexplorer_gdrive::search::Within, String)> {
    use openexplorer_gdrive::search::Within;
    let Location::Drive { space, path, .. } = loc else { return None };
    Some(match (space, path.last()) {
        (Space::Search(q), None) => (q.within.clone(), q.place.clone()),
        // A trashed folder's contents aren't searchable on their own.
        (Space::Trash, _) => (Within::Everything, all_of_drive()),
        (Space::Shared { id, .. }, Some((f, name))) => (Within::Folder { id: f.clone(), shared_drive: Some(id.clone()) }, shown(name)),
        (Space::Shared { id, name }, None) => (Within::SharedDrive(id.clone()), shown(name)),
        (_, Some((f, name))) => (Within::Folder { id: f.clone(), shared_drive: None }, shown(name)),
        (Space::MyDrive, None) => (Within::MyDrive, t!("common.my_drive").into()),
        _ => (Within::Everything, all_of_drive()),
    })
}

/// A search of the whole account, as its place reads: "“praia” em todo o Drive".
pub(crate) fn all_of_drive() -> String {
    t!("actions.all_of_drive").into()
}

/// Pesquisar em todo o Drive (or the whole computer): the same words, everywhere.
pub fn search_everywhere(s: &mut State, p: usize) {
    if let Location::Found(f) = &s.panes[p].loc {
        let to = Location::Found(Box::new(crate::finder::found(&f.text, None)));
        return crate::switch(s, p, to);
    }
    let Location::Drive { email, space: Space::Search(q), .. } = s.panes[p].loc.clone() else { return };
    s.search_scope[p] = DriveSearchScope::Account;
    let q = crate::model::Search { within: openexplorer_gdrive::search::Within::Everything, place: all_of_drive(), ..*q };
    crate::navigate(s, p, Location::Drive { email, space: Space::Search(Box::new(q)), path: Vec::new() });
}

/// Searches the current query across every connected Google Drive account.
pub fn search_all_accounts(s: &mut State, p: usize) {
    if s.accounts.len() < 2 {
        return;
    }
    let typed = s.search[p].text.split_whitespace().collect::<Vec<_>>().join(" ");
    let text = if !typed.is_empty() {
        typed
    } else if let Location::Drive { space: Space::Search(q), path, .. } = &s.panes[p].loc
        && path.is_empty()
    {
        q.text.clone()
    } else {
        return;
    };
    s.search_scope[p] = DriveSearchScope::AllAccounts;
    crate::navigate(s, p, Location::DriveSearch(Box::new(DriveSearch { text })));
}

/// Picks a Drive search scope in pane `p`'s dropdown; re-runs active search or focuses input.
pub fn set_search_scope(s: &mut State, p: usize, scope: DriveSearchScope, tx: &mut Tx) {
    s.search_scope_menu = None;
    let scope = if scope == DriveSearchScope::AllAccounts && s.accounts.len() < 2 {
        DriveSearchScope::Account
    } else {
        scope
    };
    s.search_scope[p] = scope;
    let typed = s.search[p].text.split_whitespace().collect::<Vec<_>>().join(" ");
    let active_query = match &s.panes[p].loc {
        Location::Drive { space: Space::Search(q), path, .. } if path.is_empty() => Some(q.text.clone()),
        Location::DriveSearch(q) => Some(q.text.clone()),
        _ => None,
    };
    if let Some(q_text) = active_query {
        let text = if !typed.is_empty() { typed } else { q_text };
        if !text.is_empty() {
            if s.search[p].text.trim().is_empty() {
                s.search[p] = TextEdit::new(text.clone());
            }
            if matches!(s.panes[p].loc, Location::Drive { .. }) {
                search(s, p);
                return;
            }
        }
    } else if !typed.is_empty() {
        search(s, p);
        return;
    }
    tx.focus(crate::ui::search_key(p), false);
}

/// Narrows a multi-account search directly to `email`'s entire Google Drive account.
pub fn search_in_account(s: &mut State, p: usize, email: String, tx: &mut Tx) {
    s.search_scope_menu = None;
    s.search_scope[p] = DriveSearchScope::Account;
    let typed = s.search[p].text.split_whitespace().collect::<Vec<_>>().join(" ");
    let text = if !typed.is_empty() {
        typed
    } else if let Location::DriveSearch(q) = &s.panes[p].loc {
        q.text.clone()
    } else if let Location::Drive { space: Space::Search(q), path, .. } = &s.panes[p].loc
        && path.is_empty()
    {
        q.text.clone()
    } else {
        String::new()
    };
    if text.is_empty() {
        tx.focus(crate::ui::search_key(p), false);
        return;
    }
    crate::navigate(
        s,
        p,
        Location::Drive {
            email,
            space: Space::Search(Box::new(crate::model::Search {
                text,
                within: openexplorer_gdrive::search::Within::Everything,
                place: all_of_drive(),
            })),
            path: Vec::new(),
        },
    );
}

/// Cancelar on a row of the queue.
pub fn cancel_transfer(row: &ops::Progress) {
    row.cancel();
}

/// Cancelar todas: every row not over yet, plus any open/queued conflict prompts.
pub fn cancel_all_transfers(s: &mut State) {
    for t in &s.transfers {
        t.progress.cancel();
    }
    if matches!(&s.dialog, Some(Dialog::Conflict(_)))
        && let Some(Dialog::Conflict(p)) = s.dialog.take()
    {
        p.send_cancel();
    }
    while let Some(p) = s.conflict_waiting.pop_front() {
        p.send_cancel();
    }
}

/// Takes a row off the list, once it's over.
pub fn remove_transfer(s: &mut State, row: &Arc<ops::Progress>) {
    s.transfers.retain(|t| !(Arc::ptr_eq(&t.progress, row) && t.progress.over()));
}

/// Takes every row that's over off the list.
pub fn clear_transfers(s: &mut State) {
    s.transfers.retain(|t| !t.progress.over());
}

// ---------------------------------------------------------------------------------------------
// Delete

/// Resolves a folder `loc` to its parent folder and its own `Entry`, when it is a subfolder
/// that can be copied, cut, renamed, deleted, or inspected via Propriedades.
pub fn parent_and_entry(loc: &Location) -> Option<(Location, Entry)> {
    match loc {
        Location::Local(path) => {
            let parent = path.parent()?;
            let name = path.file_name()?.to_string_lossy().into_owned();
            let modified = std::fs::symlink_metadata(path).ok().and_then(|m| m.modified().ok());
            Some((
                Location::Local(parent.to_path_buf()),
                Entry { id: name.clone(), name, is_dir: true, size: None, modified, target: None, mime: None, md5: None, starred: false, drive_origin: None },
            ))
        }
        Location::Drive { email, space, path } if !path.is_empty() => {
            let (id, name) = path.last()?.clone();
            let parent_path = path[..path.len() - 1].to_vec();
            Some((
                Location::Drive { email: email.clone(), space: space.clone(), path: parent_path },
                Entry { id, name, is_dir: true, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None },
            ))
        }
        Location::Server { server, path, find: None } if !path.is_empty() => {
            let name = path.last()?.clone();
            let parent_path = path[..path.len() - 1].to_vec();
            Some((
                Location::Server { server: server.clone(), path: parent_path, find: None },
                Entry { id: name.clone(), name, is_dir: true, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None },
            ))
        }
        // An encrypted folder's top: the folder it's kept in, as its row there.
        Location::Server { find: None, .. } => {
            let (parent, name) = crate::encrypted::up(loc)?;
            Some((parent, Entry { id: name.clone(), name, is_dir: true, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None }))
        }
        _ => None,
    }
}

/// Copies or cuts a folder directly from the navigation tree.
pub fn pick_up_item(s: &mut State, parent: Location, item: Entry, mode: ClipMode) {
    if mode == ClipMode::Cut && !editable(&parent) {
        return;
    }
    if !items_editable(&parent) {
        return;
    }
    let what = shown(&item.name);
    s.clip = Some(Clip { mode, from: parent, items: vec![item], picked_at: s.now });
    s.status = match mode {
        ClipMode::Copy => tr!("actions.copied_what", what),
        ClipMode::Cut => tr!("actions.cut_what", what),
    };
}

/// Whether deleting in `loc` is permanent (no Recycle Bin or cloud trash): local disk with
/// `skip_recycle_bin`, a network/WSL share, a server without a trash (FTP/SFTP/WebDAV, Telegram),
/// or MEGA's Rubbish Bin / incoming shares. Shared between the GUI and the CLI.
pub fn deletes_for_good(s: &State, loc: &Location) -> bool {
    if loc.is_local() && s.settings.skip_recycle_bin {
        return true;
    }
    if let Location::Local(dir) = loc
        && crate::network::is_remote(dir)
    {
        return true;
    }
    if matches!(loc, Location::Server { .. }) && !accounts::keeps_deleted(loc) {
        return true;
    }
    crate::mega::deletes_for_good(loc)
}

/// Asks to delete a folder right-clicked in the navigation tree.
pub fn ask_delete_item(s: &mut State, p: usize, parent: Location, item: Entry) {
    if !items_editable(&parent) {
        return not_here(s, p);
    }
    if holds_a_share(&parent, std::slice::from_ref(&item)) {
        s.status = share_stays().into();
        return;
    }
    let remote = parent.local_path(&item).is_some_and(|path| crate::network::is_remote(&path));
    if deletes_for_good(s, &parent) || remote {
        s.dialog = Some(Dialog::Purge { loc: parent, items: vec![item] });
        return;
    }
    s.dialog = Some(Dialog::Delete { pane: p, loc: parent, items: vec![item] });
}

/// Opens the Rename modal for a folder right-clicked in the navigation tree.
pub fn ask_rename_item(s: &mut State, p: usize, parent: Location, item: Entry) {
    if !items_editable(&parent) {
        return not_here(s, p);
    }
    s.name_edit = name_field(&item);
    s.dialog = Some(Dialog::Rename { pane: p, loc: parent, item, error: None });
}

/// Opens Nova pasta for a folder right-clicked in the navigation tree; the pane stays where it is.
pub fn ask_new_folder_in(s: &mut State, p: usize, target: Location, _: &mut Tx) {
    if !editable(&target) {
        return not_here(s, p);
    }
    new_folder_dialog(s, p, target);
}

pub fn ask_delete(s: &mut State, p: usize) {
    let items = selected(s, p);
    if items.is_empty() {
        return;
    }
    // In Lixeira, Del deletes for good, after asking.
    if in_trash(&s.panes[p].loc) {
        s.dialog = Some(Dialog::Purge { loc: s.panes[p].loc.clone(), items });
        return;
    }
    if !items_editable(&s.panes[p].loc) {
        return not_here(s, p);
    }
    if holds_a_share(&s.panes[p].loc, &items) {
        s.status = share_stays().into();
        return;
    }
    // The network and WSL have no Lixeira: Del deletes for good there, after asking (as
    // Explorer does). By the items' own paths, so a search's results there count too.
    let loc = &s.panes[p].loc;
    if deletes_for_good(s, loc) || items.iter().filter_map(|e| loc.local_path(e)).any(|path| crate::network::is_remote(&path)) {
        s.dialog = Some(Dialog::Purge { loc: s.panes[p].loc.clone(), items });
        return;
    }
    s.dialog = Some(Dialog::Delete { pane: p, loc: s.panes[p].loc.clone(), items });
}

pub fn delete(s: &mut State) {
    let Some(Dialog::Delete { pane, loc, items }) = s.dialog.take() else { return };
    leave_deleted(s, &loc, &items);
    let n = items.len();
    match &loc {
        Location::Local(_) | Location::Found(_) => {
            let paths: Vec<PathBuf> = items.iter().filter_map(|e| loc.local_path(e)).collect();
            undo::local_job(s, vec![loc.clone()], to_the_trash, move |rec| {
                // The Recycle Bin dates items to the second.
                let since = undo::now_secs() - 1;
                let sent = ops::to_recycle_bin(&paths);
                // What left, even if the rest failed, can come back.
                for path in paths.iter().filter(|p| std::fs::symlink_metadata(p).is_err()) {
                    rec.add([Step::Unrecycle { path: path.clone(), since }]);
                }
                sent.map(|_| tr!("actions.moved_to_the_recycle_bin", items = count(n)))
            });
        }
        Location::Drive { email, .. } => {
            // Lixeira, if a pane shows it, gets the items too.
            let who = email.clone();
            undo::drive_job(s, email, account_panes_and(s, email, &loc), to_the_drive_trash, move |d, rec| {
                for e in items {
                    d.trash(&e.id)?;
                    rec.add([Step::DriveRestore { email: who.clone(), id: e.id, name: e.name, empty: false }]);
                }
                Ok(tr!("actions.moved_to_the_google_drive", items = count(n)))
            });
        }
        Location::DriveSearch(_) => {
            for (email, group) in group_by_account(&loc, items) {
                let gn = group.len();
                let who = email.clone();
                undo::drive_job(s, &email, account_panes_and(s, &email, &loc), to_the_drive_trash, move |d, rec| {
                    for e in group {
                        d.trash(&e.id)?;
                        rec.add([Step::DriveRestore { email: who.clone(), id: e.id, name: e.name, empty: false }]);
                    }
                    Ok(tr!("actions.moved_to_the_google_drive", items = count(gn)))
                });
            }
        }
        Location::Server { .. } => {
            // In a bin the encrypted folders in folders deleted stay kept, for Desfazer to bring
            // them back whole; deleted for good, they're forgotten once those are gone.
            if let Err(items) = accounts::delete(s, &loc, items) {
                let gone = crate::encrypted::deleting(s, &loc, &items);
                crate::servers::delete(s, &loc, items, vec![loc.clone()], gone);
            }
        }
        Location::Computer | Location::Mock(_) => return not_here(s, pane),
    }
    s.status = tr!("actions.deleting_items", items = count(n));
}

/// Desfazer's words for sending `n` items to the Recycle Bin.
fn to_the_trash(n: usize) -> String {
    tr!("actions.move_items_to_the_recycle", items = count(n))
}

/// Desfazer's words for sending `n` items to the Drive trash.
fn to_the_drive_trash(n: usize) -> String {
    tr!("actions.move_items_to_the_trash", items = count(n))
}

// ---------------------------------------------------------------------------------------------
// Lixeira and stars

/// Restaurar: the selected items in Lixeira go back where they were.
pub fn restore(s: &mut State, p: usize) {
    if accounts::restore(s, p) {
        return;
    }
    let items = selected(s, p);
    let loc = s.panes[p].loc.clone();
    let (false, true, Some(email)) = (items.is_empty(), in_trash(&loc), account(&loc)) else { return };
    let n = items.len();
    drive_job(s, email, account_panes(s, email), move |d| {
        for e in &items {
            d.restore(&e.id)?;
        }
        Ok(tr!("common.restored_items", items = count(n)))
    });
    s.status = tr!("common.restoring_items", items = count(n));
}

/// Shift+Del: the selection deleted for good after asking, not sent to Lixeira, as in Explorer:
/// on this computer and on Google Drive. Elsewhere it is Del, which asks the same where Del
/// already deletes for good (a server, a bin): a cloud account's own bin can't be skipped the
/// same way on every service, nor a search across every Drive account.
pub fn ask_delete_forever(s: &mut State, p: usize) {
    let loc = &s.panes[p].loc;
    if !(loc.is_local() || matches!(loc, Location::Drive { .. })) || in_trash(loc) {
        return ask_delete(s, p);
    }
    let items = selected(s, p);
    if items.is_empty() {
        return;
    }
    if !items_editable(&s.panes[p].loc) {
        return not_here(s, p);
    }
    if holds_a_share(&s.panes[p].loc, &items) {
        s.status = share_stays().into();
        return;
    }
    s.dialog = Some(Dialog::Purge { loc: s.panes[p].loc.clone(), items });
}

/// Excluir permanentemente: asks first, as it can't be undone.
pub fn ask_purge(s: &mut State, p: usize) {
    let items = selected(s, p);
    if !items.is_empty() && in_trash(&s.panes[p].loc) {
        s.dialog = Some(Dialog::Purge { loc: s.panes[p].loc.clone(), items });
    }
}

/// The confirmed Excluir permanentemente.
pub fn purge(s: &mut State) {
    let Some(Dialog::Purge { loc, items, .. }) = s.dialog.take() else { return };
    leave_deleted(s, &loc, &items);
    let n = items.len();
    if loc.is_local() {
        let paths: Vec<PathBuf> = items.iter().filter_map(|e| loc.local_path(e)).collect();
        local_job(s, vec![loc.clone()], move || ops::delete_forever(&paths).map(|_| tr!("common.deleted_forever_items", items = count(n))));
        s.status = tr!("actions.deleting_forever_items", items = count(n));
        return;
    }
    if let Location::Server { .. } = &loc {
        // The encrypted folders in folders deleted are forgotten once those are gone.
        let gone = crate::encrypted::deleting(s, &loc, &items);
        // A cloud account may delete for good its own way; if not, the servers' deleting does.
        if let Err(items) = accounts::purge(s, &loc, items, gone.clone()) {
            crate::servers::delete(s, &loc, items, vec![loc.clone()], gone);
        }
        s.status = tr!("actions.deleting_forever_items", items = count(n));
        return;
    }
    let Some(email) = account(&loc) else { return };
    drive_job(s, email, account_panes_and(s, email, &loc), move |d| {
        for (i, e) in items.iter().enumerate() {
            // Say how far it got: what went before an error is gone for good.
            d.delete_forever(&e.id).map_err(|err| if i == 0 { err } else { tr!("actions.error_already_deleted_forever_items", error = err, items = count(i)) })?;
        }
        Ok(tr!("common.deleted_forever_items", items = count(n)))
    });
    s.status = tr!("actions.deleting_forever_items", items = count(n));
}

/// Esvaziar lixeira: asks first, as it can't be undone.
pub fn ask_empty_trash(s: &mut State, p: usize) {
    let loc = &s.panes[p].loc;
    if let Some(id) = accounts::bin_of(loc) {
        s.dialog = Some(Dialog::EmptyTrash { email: id });
        return;
    }
    if let (true, Some(email)) = (in_trash(loc), account(loc)) {
        s.dialog = Some(Dialog::EmptyTrash { email: email.to_string() });
    }
}

/// The confirmed Esvaziar lixeira: Drive deletes for good everything in the account's My Drive
/// trash.
pub fn empty_trash(s: &mut State) {
    let Some(Dialog::EmptyTrash { email }) = s.dialog.take() else { return };
    if accounts::empty_bin(s, &email) {
        return;
    }
    drive_job(s, &email, account_panes(s, &email), |d| d.empty_trash().map(|_| t!("actions.trash_emptied").into()));
    s.status = t!("actions.emptying_the_trash").into();
}

/// Whether the star item adds stars: unless every selected item has one already.
pub fn stars_to_add(s: &State, p: usize) -> bool {
    !selected(s, p).iter().all(|e| e.starred)
}

/// Adicionar estrela or Remover estrela on the selection, as [`stars_to_add`] says.
pub fn star(s: &mut State, p: usize) {
    let items = selected(s, p);
    let loc = s.panes[p].loc.clone();
    if items.is_empty() || !items_editable(&loc) {
        return;
    }
    let groups = group_by_account(&loc, items);
    if groups.is_empty() {
        return;
    }
    let on = stars_to_add(s, p);
    for (email, group) in groups {
        let n = group.len();
        drive_job(s, &email, account_panes(s, &email), move |d| {
            for e in &group {
                d.set_starred(&e.id, on)?;
            }
            let n = count(n);
            Ok(if on { tr!("actions.star_added_items", items = n) } else { tr!("actions.star_removed_items", items = n) })
        });
    }
}

// ---------------------------------------------------------------------------------------------
// Rename, new folder

/// Starts renaming the selected item in place, as Explorer does: its name turns into a field
/// with the part before the extension selected. Enter or a click elsewhere renames, Esc cancels.
pub fn ask_rename(s: &mut State, p: usize, tx: &mut Tx) {
    let items = selected(s, p);
    if items.is_empty() {
        return;
    }
    if !items_editable(&s.panes[p].loc) {
        return not_here(s, p);
    }
    if holds_a_share(&s.panes[p].loc, &items) {
        s.status = share_stays().into();
        return;
    }
    if let [item] = items.as_slice() {
        s.name_edit = name_field(item);
        s.renaming = Some((p, item.clone()));
        tx.scroll_into_view_in(crate::pane_key(p), crate::row_key(&item.id));
    } else {
        crate::batch_rename::open(s, p, items);
    }
}

/// The field Renomear (and Propriedades' name) starts with: the name as shown, its stem
/// selected.
pub(crate) fn name_field(item: &Entry) -> TextEdit {
    let name = shown(&item.name);
    let mut edit = TextEdit::new(name.clone());
    edit.set_selection(0, stem_len(&name, item.is_dir));
    edit
}

/// How much of a name Renomear selects, in bytes (`set_selection` takes byte offsets: "Relatório"
/// is 10 bytes for 9 letters): the part before the extension, as in Explorer, or all of a
/// folder's name or of a name that starts with its only dot (".bashrc").
fn stem_len(name: &str, is_dir: bool) -> usize {
    match name.rfind('.') {
        Some(i) if i > 0 && !is_dir => i,
        _ => name.len(),
    }
}

/// Why `name` can't name an item in `loc`, or `None`. Windows refuses characters such as `:`
/// and `?` that Google Drive accepts, so its rules apply only on the local disk.
pub(crate) fn name_problem(loc: &Location, name: &str) -> Option<String> {
    match loc {
        Location::Local(_) | Location::Found(_) => ops::invalid_name(name),
        Location::Server { .. } if name.contains('/') => Some(t!("common.the_name_cant_have").into()),
        Location::Server { .. } if matches!(name.trim(), "." | "..") => Some(t!("common.that_name_cant_be_used").into()),
        _ if name.trim().is_empty() => Some(t!("common.the_name_cant_be_empty").into()),
        _ => None,
    }
}

/// Renames to the name typed in place. A name the system won't take keeps the field open and
/// says why.
pub fn commit_rename(s: &mut State) {
    let Some((pane, item)) = s.renaming.clone() else { return };
    let name = s.name_edit.text.trim().to_string();
    if let Some(why) = name_problem(&s.panes[pane].loc, &name) {
        s.status = why;
        return;
    }
    s.renaming = None;
    apply_name(s, pane, Some(item), name);
}

pub fn cancel_rename(s: &mut State) {
    s.renaming = None;
}

pub fn ask_new_folder(s: &mut State, p: usize, _: &mut Tx) {
    if !editable(&s.panes[p].loc) {
        return not_here(s, p);
    }
    let loc = s.panes[p].loc.clone();
    // Folder picker ("Procurar pasta") keeps its compact modal dialog; regular local panes
    // create the folder immediately with a collision-free name and enter inline rename.
    if p != crate::layout::PICKER_PANE
        && let Location::Local(dir) = &loc
    {
        let base = t!("common.new_folder");
        let candidate = ops::unique_in(dir, base);
        let Some(name) = candidate.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            return;
        };
        match ops::new_folder(dir, &name) {
            Ok(path) => {
                let what = tr!("common.create_the_folder_name", name);
                s.undo.push(undo::Record {
                    what,
                    steps: vec![Step::RemoveDir { path }],
                    reload: vec![loc.clone()],
                });
                s.status = tr!("common.folder_name_created", name);
                crate::refresh(s, p);
                if p < s.panes.len() && s.panes[p].loc == loc {
                    s.panes[p].reveal = Some((name.clone(), name));
                    s.panes[p].rename_after_reveal = true;
                }
                for q in 0..s.panes.len() {
                    if q != p && s.panes[q].loc == loc {
                        crate::refresh(s, q);
                    }
                }
            }
            Err(why) => crate::fail(s, why),
        }
        return;
    }
    new_folder_dialog(s, p, loc);
}

/// Computes a collision-free name against the pane's currently listed remote entries (`foo.txt`,
/// `foo (2).txt`, `foo (3).txt`, …).
pub(crate) fn unique_entry_name(entries: &[Entry], base: &str) -> String {
    let taken = |cand: &str| entries.iter().any(|e| e.name.eq_ignore_ascii_case(cand));
    if !taken(base) {
        return base.to_string();
    }
    let (stem, ext) = match base.rfind('.') {
        Some(i) if i > 0 => (&base[..i], &base[i..]),
        _ => (base, ""),
    };
    for n in 2..=10_000 {
        let cand = format!("{stem} ({n}){ext}");
        if !taken(&cand) {
            return cand;
        }
    }
    format!("{stem} (copy){ext}")
}

/// Creates a new file from an OS-registered template (local panes) or creates a unique empty
/// `.txt` file (cloud/server panes), then selects it and starts inline rename when appropriate.
pub fn create_from_template(s: &mut State, p: usize, tpl: crate::shell_new::NewTemplate) {
    let loc = s.panes[p].loc.clone();
    if !can_new_file(&loc) {
        s.status = if in_any_trash(&loc) {
            t!("actions.in_trash_read_only").into()
        } else {
            why_not_or(&loc, t!("actions.new_file_not_supported"))
        };
        return;
    }
    let prefix = t!("shell_new.new_prefix").to_string();
    match loc.clone() {
        Location::Local(dir) => {
            let loc_clone = loc.clone();
            crate::background(s, move |emit| {
                let result = crate::shell_new::create_in_local_dir(&dir, &tpl, &prefix);
                emit(crate::Msg::TemplateCreated { pane: p, loc: loc_clone, result });
            });
        }
        Location::Drive { .. } | Location::Server { .. } if tpl.ext.eq_ignore_ascii_case("txt") => {
            let stem = if prefix.is_empty() || tpl.label.to_lowercase().starts_with(&prefix.to_lowercase()) {
                tpl.label.clone()
            } else {
                format!("{prefix} {}", tpl.label)
            };
            let base = format!("{stem}.txt");
            let name = unique_entry_name(&s.panes[p].entries, &base);
            if p < s.panes.len() && s.panes[p].loc == loc {
                s.panes[p].rename_after_reveal = !tpl.dont_rename;
            }
            create_remote_new_file(s, p, loc, name, false);
        }
        _ => {
            s.status = t!("actions.new_file_not_supported").into();
        }
    }
}

/// Opens the Options dialog directly on `tab`.
pub fn open_options_tab(s: &mut State, tab: crate::settings::OptionsTab) {
    s.dialog = Some(Dialog::Options(Box::new(crate::settings::OptionsView::open(tab, &s.settings))));
}

/// Truncates `text` to at most `max_chars` Unicode scalar values, appending `…` when shortened.
pub fn truncate_label(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn new_folder_dialog(s: &mut State, p: usize, loc: Location) {
    let name = t!("common.new_folder");
    let mut edit = TextEdit::new(name);
    edit.set_selection(0, name.len());
    s.name_edit = edit;
    s.dialog = Some(Dialog::NewFolder { pane: p, loc, error: None });
}

/// Confirms Nova pasta or Renomear (from the tree) with the name typed.
pub fn submit_name(s: &mut State) {
    let name = s.name_edit.text.trim().to_string();
    match &mut s.dialog {
        Some(Dialog::NewFolder { pane, loc, error }) => {
            if let Some(why) = name_problem(loc, &name) {
                *error = Some(why);
                return;
            }
            let (pane, loc) = (*pane, loc.clone());
            s.dialog = None;
            apply_name_in(s, pane, loc, None, name);
        }
        Some(Dialog::Rename { pane, loc, item, error }) => {
            if let Some(why) = name_problem(loc, &name) {
                *error = Some(why);
                return;
            }
            let (pane, loc, item) = (*pane, loc.clone(), item.clone());
            s.dialog = None;
            apply_name_in(s, pane, loc, Some(item), name);
        }
        Some(Dialog::NewFile { .. }) => {
            submit_new_file(s);
        }
        _ => {}
    }
}

pub(crate) fn drive_shared_id(loc: &Location) -> Option<String> {
    match loc {
        Location::Drive { space: Space::Shared { id, .. }, .. } => Some(id.clone()),
        _ => None,
    }
}

pub fn in_any_trash(loc: &Location) -> bool {
    match loc {
        Location::Drive { space: Space::Trash, .. } => true,
        Location::Server { server, .. } => {
            (server.is_mega() && crate::mega::in_bin(loc))
                || (server.is_onedrive() && crate::onedrive::in_bin(loc))
        }
        _ => false,
    }
}

fn why_not_or(loc: &Location, fallback: &str) -> String {
    let w = why_not(loc);
    if w.is_empty() { fallback.to_string() } else { w }
}

pub fn can_new_file(loc: &Location) -> bool {
    editable(loc) && !in_any_trash(loc)
}

pub fn ask_new_file(s: &mut State, p: usize, _: &mut Tx) {
    let loc = s.panes[p].loc.clone();
    ask_new_file_in(s, p, loc);
}

pub fn ask_new_file_in(s: &mut State, p: usize, loc: Location) {
    if !can_new_file(&loc) {
        s.status = if in_any_trash(&loc) {
            t!("actions.in_trash_read_only").into()
        } else {
            why_not_or(&loc, t!("actions.new_file_not_supported"))
        };
        return;
    }
    let mut edit = TextEdit::new("");
    edit.focused = true;
    s.name_edit = edit;
    s.dialog = Some(Dialog::NewFile { pane: p, loc, error: None });
}

fn names_equal(a: &str, b: &str) -> bool {
    if crate::ops::IGNORES_CASE {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

pub fn new_file_problem(s: &State, pane: usize, loc: &Location, raw: &str) -> Option<String> {
    let name = raw.trim();
    if name.is_empty() {
        return Some(t!("common.the_name_cant_be_empty").into());
    }
    if !can_new_file(loc) {
        return Some(if in_any_trash(loc) {
            t!("actions.in_trash_read_only").into()
        } else {
            why_not_or(loc, t!("actions.new_file_not_supported"))
        });
    }
    let check_name = match loc {
        Location::Local(_) => {
            if let Some(why) = crate::ops::invalid_file_name(name) {
                return Some(why);
            }
            name.to_string()
        }
        Location::Drive { .. } => {
            let typed_name = typed(name);
            if let Some(why) = name_problem(loc, name) {
                return Some(why);
            }
            typed_name
        }
        Location::Server { .. } => {
            if let Some(why) = name_problem(loc, name) {
                return Some(why);
            }
            name.to_string()
        }
        _ => return Some(t!("actions.new_file_not_supported").into()),
    };
    if let Some(pane_state) = s.panes.get(pane)
        && pane_state.loc == *loc
    {
        let collision = pane_state.entries.iter().any(|e| match loc {
            Location::Local(_) => names_equal(&e.name, &check_name),
            _ => e.name == check_name,
        });
        if collision {
            return Some(tr!("actions.already_exists_name", name = shown(&check_name)));
        }
    }
    None
}

pub fn submit_new_file(s: &mut State) {
    let raw = s.name_edit.text.trim().to_string();
    let Some(Dialog::NewFile { pane, loc, .. }) = &s.dialog else { return };
    let (pane, loc) = (*pane, loc.clone());
    if let Some(why) = new_file_problem(s, pane, &loc, &raw) {
        s.dialog = Some(Dialog::NewFile { pane, loc, error: Some(why) });
        return;
    }
    if pane < s.panes.len() {
        s.panes[pane].rename_after_reveal = false;
    }
    match loc.clone() {
        Location::Local(dir) => match crate::ops::new_file(&dir, &raw) {
            Ok(_) => {
                s.dialog = None;
                s.status = tr!("actions.file_shown_name_created", shown_name = &raw);
                crate::refresh(s, pane);
                if pane < s.panes.len() && s.panes[pane].loc == loc {
                    s.panes[pane].reveal = Some((raw.clone(), raw));
                }
            }
            Err(why) => {
                s.dialog = Some(Dialog::NewFile { pane, loc, error: Some(why) });
            }
        },
        Location::Drive { .. } | Location::Server { .. } => {
            create_remote_new_file(s, pane, loc, raw, true);
        }
        _ => {
            s.dialog = Some(Dialog::NewFile {
                pane,
                loc,
                error: Some(t!("actions.new_file_not_supported").into()),
            });
        }
    }
}

fn create_remote_new_file(s: &mut State, pane: usize, loc: Location, raw: String, from_dialog: bool) {
    match loc.clone() {
        Location::Drive { email, .. } => {
            let typed_name = typed(&raw);
            let shown_name = shown(&typed_name);
            let Some((_, parent_id)) = drive_folder(&loc) else {
                let msg: String = t!("actions.new_file_not_supported").into();
                if from_dialog {
                    s.dialog = Some(Dialog::NewFile { pane, loc, error: Some(msg) });
                } else {
                    crate::fail(s, msg);
                }
                return;
            };
            let shared_drive = drive_shared_id(&loc);
            if !s.accounts.iter().any(|a| a.email == email) {
                let msg = tr!("actions.bookmark_account_missing", account = &email);
                if from_dialog {
                    s.dialog = Some(Dialog::NewFile { pane, loc, error: Some(msg) });
                } else {
                    crate::fail(s, msg);
                }
                return;
            }
            if from_dialog {
                s.dialog = None;
            }
            s.status = tr!("actions.creating_file_shown_name", shown_name = &shown_name);
            let aref = crate::AccountRef::of(s, &email);
            let loc_clone = loc.clone();
            crate::background(s, move |emit| {
                let mut entry_id = String::new();
                let res = (|| -> Result<(), String> {
                    let drive = aref.open(emit)?;
                    if drive
                        .child_named(&parent_id, shared_drive.as_deref(), &typed_name)
                        .map_err(|e| e.to_string())?
                        .is_some()
                    {
                        return Err(tr!("actions.already_exists_name", name = &shown_name));
                    }
                    let stage = TempDirGuard::new("oe-drv-newfile")?;
                    let empty_path = stage.path().join("empty");
                    std::fs::File::create(&empty_path)
                        .map_err(|e| tr!("common.couldnt_write_the_file_error", error = e))?;
                    let uploaded = drive
                        .upload(&empty_path, &parent_id, &typed_name, &mut |_| true)
                        .map_err(|e| e.to_string())?;
                    entry_id = uploaded.id;
                    Ok(())
                })();
                emit(crate::Msg::NewFileDone {
                    pane,
                    loc: loc_clone,
                    entry_id,
                    name: shown_name,
                    res,
                });
            });
        }
        Location::Server { .. } => {
            if from_dialog {
                s.dialog = None;
            }
            crate::servers::new_file(s, pane, &loc, raw);
        }
        _ => {}
    }
}

struct TempDirGuard(std::path::PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> Result<Self, String> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir)
            .map_err(|e| tr!("common.couldnt_create_the_temporary_folder", error = e))?;
        Ok(Self(dir))
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// -----------------------------------------------------------------------------
// R1: Pinned folders & recent files

pub fn bookmark_of_location(loc: &Location) -> Option<crate::tree_bookmarks::BookmarkLocation> {
    if in_any_trash(loc) {
        return None;
    }
    match loc {
        Location::Local(path) => {
            if path.as_os_str().is_empty() || crate::network::is_server(path) {
                return None;
            }
            Some(crate::tree_bookmarks::BookmarkLocation::Local {
                path: path.clone(),
            })
        }
        Location::Drive { email, space, path } => {
            let pinned_space = match space {
                Space::MyDrive => crate::tree_bookmarks::PinnedDriveSpace::MyDrive,
                Space::Shared { id, name } => crate::tree_bookmarks::PinnedDriveSpace::Shared {
                    drive_id: id.clone(),
                    drive_name: name.clone(),
                },
                Space::SharedWithMe if !path.is_empty() => {
                    crate::tree_bookmarks::PinnedDriveSpace::SharedWithMe
                }
                Space::SharedWithMe
                | Space::Starred
                | Space::SharedDrives
                | Space::Recent
                | Space::Trash
                | Space::Search(_) => return None,
            };
            let item_id = match (path.last(), space) {
                (Some((id, _)), _) => id.clone(),
                (None, Space::Shared { id, .. }) => id.clone(),
                (None, _) => String::new(),
            };
            let path_names = path.iter().map(|(_, n)| shown(n)).collect();
            Some(crate::tree_bookmarks::BookmarkLocation::Drive {
                email: email.clone(),
                space: pinned_space,
                item_id,
                path_names,
            })
        }
        Location::Server { server, path, find: None } => {
            Some(crate::tree_bookmarks::BookmarkLocation::Server {
                server_id: server.id.clone(),
                path: path.clone(),
                server_label: server.name.clone(),
            })
        }
        Location::Mock(path) => Some(crate::tree_bookmarks::BookmarkLocation::Mock {
            path: path.clone(),
        }),
        _ => None,
    }
}

pub fn bookmark_label(loc: &Location) -> String {
    match loc {
        Location::Local(path) => path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| path.display().to_string()),
        Location::Drive { space, path, .. } => path
            .last()
            .map(|(_, n)| shown(n))
            .unwrap_or_else(|| match space {
                Space::MyDrive => t!("common.my_drive").into(),
                Space::Shared { name, .. } => name.clone(),
                Space::SharedDrives => t!("model.shared_drives").into(),
                Space::SharedWithMe => t!("common.shared_with_me").into(),
                Space::Recent => t!("tree.recent").into(),
                Space::Starred => t!("common.starred").into(),
                Space::Trash => t!("common.trash").into(),
                Space::Search(_) => t!("common.search").into(),
            }),
        Location::Server { server, path, .. } => {
            path.last().cloned().unwrap_or_else(|| server.name.clone())
        }
        Location::Mock(path) => path.last().cloned().unwrap_or_else(|| "Mock".into()),
        _ => crate::address::text(loc),
    }
}

pub fn can_pin_location(loc: &Location) -> bool {
    bookmark_of_location(loc).is_some()
}

pub fn is_location_pinned(s: &State, loc: &Location) -> bool {
    bookmark_of_location(loc).is_some_and(|b| s.bookmarks.is_pinned(&b))
}

fn save_bookmarks_if_persistent(s: &State) {
    #[cfg(not(test))]
    s.bookmarks.save();
    #[cfg(test)]
    let _ = s;
}

pub fn mark_bookmark_missing(s: &mut State, id: &str) {
    if s.missing_bookmarks.insert(id.to_string()) {
        s.tree.version += 1;
    }
}

pub fn clear_bookmark_missing(s: &mut State, id: &str) {
    if s.missing_bookmarks.remove(id) {
        s.tree.version += 1;
    }
}

pub fn pin_folder(s: &mut State, loc: &Location) {
    let Some(target) = bookmark_of_location(loc) else { return };
    let label = bookmark_label(loc);
    match s
        .bookmarks
        .pin(label.clone(), target, crate::tree_bookmarks::now_ms())
    {
        crate::tree_bookmarks::PinOutcome::Pinned(_) => {
            save_bookmarks_if_persistent(s);
            s.tree.version += 1;
            s.status = tr!("actions.pinned_name", name = &label);
        }
        crate::tree_bookmarks::PinOutcome::AlreadyPinned => {
            s.status = tr!("actions.already_pinned_name", name = &label);
        }
        crate::tree_bookmarks::PinOutcome::LimitReached => {
            s.status = tr!(
                "actions.pin_limit_reached",
                max = crate::tree_bookmarks::MAX_PINNED
            );
        }
    }
}

pub fn unpin_folder(s: &mut State, id: &str) {
    let label = s
        .bookmarks
        .pinned_by_id(id)
        .map(|p| p.label.clone())
        .unwrap_or_default();
    if s.bookmarks.unpin(id) {
        s.missing_bookmarks.remove(id);
        save_bookmarks_if_persistent(s);
        s.tree.version += 1;
        s.status = tr!("actions.unpinned_name", name = &label);
    }
}

pub fn unpin_location(s: &mut State, loc: &Location) {
    let Some(target) = bookmark_of_location(loc) else { return };
    let existing_id = s.bookmarks.find_pinned(&target).map(|p| p.id.clone());
    if let Some(id) = existing_id {
        unpin_folder(s, &id);
    }
}

pub fn record_recent_entry(s: &mut State, loc: &Location, entry: &Entry) {
    if entry.is_dir || in_any_trash(loc) {
        return;
    }
    let label = shown(&entry.name);
    let target = match loc {
        Location::Local(dir) => crate::tree_bookmarks::BookmarkLocation::Local {
            path: dir.join(&entry.name),
        },
        Location::Found(_) => crate::tree_bookmarks::BookmarkLocation::Local {
            path: PathBuf::from(&entry.id),
        },
        Location::Drive { email, space, path } => {
            let pinned_space = match space {
                Space::Shared { id, name } => crate::tree_bookmarks::PinnedDriveSpace::Shared {
                    drive_id: id.clone(),
                    drive_name: name.clone(),
                },
                Space::SharedWithMe => crate::tree_bookmarks::PinnedDriveSpace::SharedWithMe,
                Space::Trash => return,
                _ => crate::tree_bookmarks::PinnedDriveSpace::MyDrive,
            };
            let mut path_names: Vec<String> = path.iter().map(|(_, n)| shown(n)).collect();
            path_names.push(label.clone());
            crate::tree_bookmarks::BookmarkLocation::Drive {
                email: email.clone(),
                space: pinned_space,
                item_id: entry.id.clone(),
                path_names,
            }
        }
        Location::DriveSearch(_) => {
            let Some(origin) = &entry.drive_origin else { return };
            let pinned_space = match &origin.shared_drive {
                Some((id, name)) => crate::tree_bookmarks::PinnedDriveSpace::Shared {
                    drive_id: id.clone(),
                    drive_name: name.clone(),
                },
                None => crate::tree_bookmarks::PinnedDriveSpace::MyDrive,
            };
            crate::tree_bookmarks::BookmarkLocation::Drive {
                email: origin.email.clone(),
                space: pinned_space,
                item_id: entry.id.clone(),
                path_names: vec![label.clone()],
            }
        }
        Location::Server { server, .. } => {
            let segs = crate::servers::segs_of(loc, entry);
            crate::tree_bookmarks::BookmarkLocation::Server {
                server_id: server.id.clone(),
                path: segs,
                server_label: server.name.clone(),
            }
        }
        _ => return,
    };
    let id = s.bookmarks.record_recent(
        label,
        target,
        entry.mime.clone(),
        entry.size,
        crate::tree_bookmarks::now_ms(),
    );
    s.missing_bookmarks.remove(&id);
    save_bookmarks_if_persistent(s);
    s.tree.version += 1;
}

pub fn remove_recent_file(s: &mut State, id: &str) {
    let label = s
        .bookmarks
        .recent_by_id(id)
        .map(|r| r.name.clone())
        .unwrap_or_default();
    if s.bookmarks.remove_recent(id) {
        s.missing_bookmarks.remove(id);
        save_bookmarks_if_persistent(s);
        s.tree.version += 1;
        s.status = tr!("actions.removed_from_recent", name = &label);
    }
}

pub fn clear_recent_files(s: &mut State) {
    let recent_ids: Vec<String> = s.bookmarks.recent.iter().map(|r| r.id.clone()).collect();
    if s.bookmarks.clear_recent() {
        for id in recent_ids {
            s.missing_bookmarks.remove(&id);
        }
        save_bookmarks_if_persistent(s);
        s.tree.version += 1;
        s.status = t!("actions.recent_cleared").into();
    }
}

fn drive_space_from_pinned(space: &crate::tree_bookmarks::PinnedDriveSpace) -> Space {
    match space {
        crate::tree_bookmarks::PinnedDriveSpace::MyDrive => Space::MyDrive,
        crate::tree_bookmarks::PinnedDriveSpace::Shared { drive_id, drive_name } => Space::Shared {
            id: drive_id.clone(),
            name: drive_name.clone(),
        },
        crate::tree_bookmarks::PinnedDriveSpace::SharedWithMe => Space::SharedWithMe,
    }
}

pub fn open_pinned(s: &mut State, p: usize, id: &str, _tx: &mut Tx) {
    let Some(entry) = s.bookmarks.pinned_by_id(id).cloned() else { return };
    match entry.target {
        crate::tree_bookmarks::BookmarkLocation::Local { path } => {
            if !path.is_dir() {
                mark_bookmark_missing(s, id);
                s.status = tr!("actions.pinned_target_missing", name = &entry.label);
                return;
            }
            clear_bookmark_missing(s, id);
            crate::navigate(s, p, Location::Local(path));
        }
        crate::tree_bookmarks::BookmarkLocation::Drive {
            email,
            space,
            item_id,
            ..
        } => {
            if !s.accounts.iter().any(|a| a.email == email) {
                mark_bookmark_missing(s, id);
                s.status = tr!("actions.bookmark_account_missing", account = &email);
                return;
            }
            let target_space = drive_space_from_pinned(&space);
            let is_space_root = item_id.is_empty()
                || matches!(
                    &space,
                    crate::tree_bookmarks::PinnedDriveSpace::Shared { drive_id: sd_id, .. } if sd_id == &item_id
                );
            if is_space_root {
                clear_bookmark_missing(s, id);
                crate::navigate(s, p, Location::drive(&email, target_space));
                return;
            }
            let aref = crate::AccountRef::of(s, &email);
            let label = entry.label.clone();
            let moves = s.panes[p].moves;
            let id_owned = id.to_string();
            crate::background(s, move |emit| {
                let result = (|| -> Result<crate::address::Reached, String> {
                    let drive = aref.open(emit)?;
                    let st = drive.status(&item_id).map_err(|e| e.to_string())?;
                    if st.trashed {
                        return Err(tr!("actions.pinned_target_missing", name = &label));
                    }
                    let place = drive.place(&item_id).map_err(|e| e.to_string())?;
                    let mut path = place.folders;
                    path.push((item_id.clone(), place.name));
                    let loc_space = match place.top {
                        openexplorer_gdrive::Top::MyDrive => Space::MyDrive,
                        openexplorer_gdrive::Top::SharedDrive { id: sid, name: sname } => {
                            Space::Shared { id: sid, name: sname }
                        }
                        openexplorer_gdrive::Top::SharedWithMe => Space::SharedWithMe,
                    };
                    Ok(crate::address::Reached {
                        loc: Location::Drive {
                            email,
                            space: loc_space,
                            path,
                        },
                        reveal: None,
                    })
                })();
                match result {
                    Ok(reached) => {
                        emit(crate::Msg::BookmarkOk { id: id_owned });
                        emit(crate::Msg::Reached {
                            pane: p,
                            moves,
                            result: Ok(reached),
                        });
                    }
                    Err(message) => {
                        emit(crate::Msg::BookmarkMissing { id: id_owned, message });
                    }
                }
            });
        }
        crate::tree_bookmarks::BookmarkLocation::Server {
            server_id,
            path,
            server_label,
        } => {
            let Some(sv) = s.servers.list.iter().find(|sv| sv.id == server_id).cloned() else {
                mark_bookmark_missing(s, id);
                s.status = tr!("actions.bookmark_server_missing", server = &server_label);
                return;
            };
            let at_root = path.is_empty();
            let dest = crate::servers::folder(&sv, path);
            if at_root {
                clear_bookmark_missing(s, id);
                crate::navigate(s, p, dest);
                return;
            }
            let Some((_, remote_dir)) = crate::servers::target(&dest) else {
                mark_bookmark_missing(s, id);
                s.status = tr!("actions.pinned_target_missing", name = &entry.label);
                return;
            };
            let pool = s.servers.pool.clone();
            let label = entry.label.clone();
            let moves = s.panes[p].moves;
            let id_owned = id.to_string();
            crate::background(s, move |emit| {
                let result = crate::servers::with(&pool, &sv, |c| {
                    let Some(item) = c.stat(&remote_dir).map_err(|e| e.to_string())? else {
                        return Err(tr!("actions.pinned_target_missing", name = &label));
                    };
                    if !item.is_dir {
                        return Err(tr!("actions.pinned_target_missing", name = &label));
                    }
                    Ok(crate::address::Reached { loc: dest, reveal: None })
                });
                match result {
                    Ok(reached) => {
                        emit(crate::Msg::BookmarkOk { id: id_owned });
                        emit(crate::Msg::Reached {
                            pane: p,
                            moves,
                            result: Ok(reached),
                        });
                    }
                    Err(message) => {
                        emit(crate::Msg::BookmarkMissing { id: id_owned, message });
                    }
                }
            });
        }
        crate::tree_bookmarks::BookmarkLocation::Mock { path } => {
            clear_bookmark_missing(s, id);
            crate::navigate(s, p, Location::Mock(path));
        }
    }
}

pub fn open_recent(s: &mut State, _p: usize, id: &str, _tx: &mut Tx) {
    let Some(entry) = s.bookmarks.recent_by_id(id).cloned() else { return };
    match entry.target {
        crate::tree_bookmarks::BookmarkLocation::Local { path } => {
            if !path.is_file() {
                mark_bookmark_missing(s, id);
                s.status = tr!("actions.recent_target_missing", name = &entry.name);
                return;
            }
            match crate::ops::open(&path) {
                Ok(()) => {
                    clear_bookmark_missing(s, id);
                    let _ = s.bookmarks.record_recent(
                        entry.name.clone(),
                        crate::tree_bookmarks::BookmarkLocation::Local { path: path.clone() },
                        entry.mime.clone(),
                        entry.size,
                        crate::tree_bookmarks::now_ms(),
                    );
                    save_bookmarks_if_persistent(s);
                    s.tree.version += 1;
                }
                Err(e) => {
                    s.status = e;
                }
            }
        }
        crate::tree_bookmarks::BookmarkLocation::Drive {
            email,
            item_id,
            ..
        } => {
            if !s.accounts.iter().any(|a| a.email == email) {
                mark_bookmark_missing(s, id);
                s.status = tr!("actions.bookmark_account_missing", account = &email);
                return;
            }
            let aref = crate::AccountRef::of(s, &email);
            let label = entry.name.clone();
            let mime = entry.mime.clone();
            let size = entry.size;
            let id_owned = id.to_string();
            s.status = tr!("actions.opening_shown", shown = &label);
            crate::background(s, move |emit| {
                let probe = (|| -> Result<PathBuf, String> {
                    let drive = aref.open(emit)?;
                    let st = drive.status(&item_id).map_err(|e| e.to_string())?;
                    if st.trashed {
                        return Err(tr!("actions.recent_target_missing", name = &label));
                    }
                    if mime
                        .as_deref()
                        .is_some_and(|m| m.starts_with("application/vnd.google-apps."))
                    {
                        return Ok(PathBuf::from(format!("https://drive.google.com/open?id={item_id}")));
                    }
                    let dir = std::env::temp_dir().join("openexplorer-open");
                    let _ = std::fs::create_dir_all(&dir);
                    let df = openexplorer_gdrive::DriveFile {
                        id: item_id,
                        name: st.name.clone(),
                        is_dir: false,
                        mime: mime.unwrap_or_default(),
                        size,
                        modified: None,
                        target: None,
                        md5: None,
                        starred: false,
                        drive_id: None,
                        owned_by_me: Some(true),
                    };
                    let raw_name = openexplorer_gdrive::download::local_name(&df);
                    let safe_name = crate::ops::windows_name(&raw_name);
                    let safe_name = if safe_name.is_empty() || safe_name == "." || safe_name == ".." {
                        "file".to_string()
                    } else {
                        safe_name
                    };
                    let local_path = crate::ops::unique_in(&dir, &safe_name);
                    drive
                        .download(&df, &local_path, false, &mut |_| true)
                        .map_err(|e| e.to_string())?;
                    Ok(local_path)
                })();
                match probe {
                    Ok(target) => {
                        emit(crate::Msg::BookmarkOk { id: id_owned });
                        if let Err(e) = crate::ops::open(&target) {
                            emit(crate::Msg::Done {
                                reload: Vec::new(),
                                result: Err(e),
                            });
                        } else {
                            emit(crate::Msg::Done {
                                reload: Vec::new(),
                                result: Ok(String::new()),
                            });
                        }
                    }
                    Err(message) => {
                        emit(crate::Msg::BookmarkMissing { id: id_owned, message });
                    }
                }
            });
        }
        crate::tree_bookmarks::BookmarkLocation::Server {
            server_id,
            mut path,
            server_label,
        } => {
            let Some(sv) = s.servers.list.iter().find(|sv| sv.id == server_id).cloned() else {
                mark_bookmark_missing(s, id);
                s.status = tr!("actions.bookmark_server_missing", server = &server_label);
                return;
            };
            let Some(name) = path.pop() else {
                mark_bookmark_missing(s, id);
                s.status = tr!("actions.recent_target_missing", name = &entry.name);
                return;
            };
            crate::servers::open_recent_file(s, sv, path, name, id.to_string());
        }
        crate::tree_bookmarks::BookmarkLocation::Mock { .. } => {
            s.status = t!("actions.bookmark_not_available").into();
        }
    }
}

// -----------------------------------------------------------------------------
// R2: Archive extraction and compression (local files via external/system tools)

pub fn open_context_menu(s: &mut State, p: usize, at: rune::PointerPress) {
    s.menu = Some((p, at));
    s.menu_sub = None;
    s.pane_new_menu = None;
    s.pane_sort_menu = None;
    s.menu_extract_disabled_reason = None;

    let loc = &s.panes[p].loc;
    let sel = selected(s, p);
    if sel.len() == 1
        && !sel[0].is_dir
        && matches!(loc, Location::Local(dir) if !crate::network::is_server(dir))
        && crate::archive::is_archive(&sel[0].name)
    {
        let detected = crate::archive::detect_extractors();
        if let Err(err) = crate::archive::check_extract_available(&s.settings, &detected) {
            s.menu_extract_disabled_reason = Some(err.to_message());
        }
    }
}

pub fn close_context_menu(s: &mut State) {
    s.menu = None;
    s.menu_sub = None;
    s.menu_extract_disabled_reason = None;
}

pub fn extract_folder_name(entry: &Entry) -> String {
    crate::archive::folder_stem(&entry.name)
}

pub fn archive_zip_name(loc: &Location, items: &[Entry]) -> String {
    if items.len() == 1 {
        let name = &items[0].name;
        if items[0].is_dir {
            return format!("{name}.zip");
        }
        let stem = std::path::Path::new(name)
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(name.as_str());
        return format!("{stem}.zip");
    }
    let parent = match loc {
        Location::Local(dir) => dir
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("archive")
            .to_string(),
        _ => "archive".into(),
    };
    format!("{parent}.zip")
}

pub fn can_extract_selected(loc: &Location, sel: &[Entry]) -> bool {
    matches!(loc, Location::Local(dir) if !crate::network::is_server(dir))
        && sel.len() == 1
        && !sel[0].is_dir
        && editable(loc)
        && !in_any_trash(loc)
        && crate::archive::is_archive(&sel[0].name)
}

pub fn why_not_extract(loc: &Location, sel: &[Entry]) -> Option<String> {
    if !matches!(loc, Location::Local(dir) if !crate::network::is_server(dir))
        || !editable(loc)
        || in_any_trash(loc)
    {
        return Some(if in_any_trash(loc) {
            t!("actions.in_trash_read_only").into()
        } else {
            why_not_or(loc, t!("archive.cant_extract_from_here"))
        });
    }
    if sel.len() != 1 || sel[0].is_dir {
        return Some(t!("archive.select_one_archive").into());
    }
    if !crate::archive::is_archive(&sel[0].name) {
        return Some(t!("archive.not_an_archive").into());
    }
    None
}

pub fn can_compress_selected(loc: &Location, sel: &[Entry]) -> bool {
    matches!(loc, Location::Local(dir) if !crate::network::is_server(dir))
        && !sel.is_empty()
        && editable(loc)
        && !in_any_trash(loc)
}

pub fn extract_here(s: &mut State, p: usize) {
    extract_selected(s, p, false);
}

pub fn extract_to_folder(s: &mut State, p: usize) {
    extract_selected(s, p, true);
}

pub(crate) fn free_exact_name(
    name: &str,
    is_dir: bool,
    case_insensitive: bool,
    taken: &std::collections::HashSet<String>,
) -> String {
    let clash = |cand: &str| {
        if case_insensitive {
            taken.contains(&cand.to_lowercase())
        } else {
            taken.contains(cand)
        }
    };
    if !clash(name) {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 && !is_dir => name.split_at(i),
        _ => (name, ""),
    };
    (2..)
        .map(|k| format!("{stem} ({k}){ext}"))
        .find(|cand| !clash(cand))
        .expect("some number is free")
}

fn extract_selected(s: &mut State, p: usize, to_folder: bool) {
    let loc = s.panes[p].loc.clone();
    let sel = selected(s, p);
    if let Some(why) = why_not_extract(&loc, &sel) {
        s.status = why;
        return;
    }
    let Location::Local(dir) = &loc else {
        s.status = t!("archive.cant_extract_from_here").into();
        return;
    };
    let item = sel.into_iter().next().unwrap();
    let shown_name = shown(&item.name);
    let archive_path = dir.join(&item.name);
    let dir_clone = dir.clone();
    let loc_clone = loc.clone();
    let settings = s.settings.clone();

    s.status = tr!("archive.extracting_name", name = &shown_name);
    crate::background(s, move |emit| {
        let detected = crate::archive::detect_extractors();
        let res = (|| -> Result<String, String> {
            let cmd = crate::archive::build_gui_extract_command(
                &settings,
                &detected,
                &archive_path,
                &dir_clone,
                to_folder,
            )
            .map_err(|e| e.to_message())?;
            if cmd.is_system {
                crate::archive::preflight_system_extract(
                    &cmd,
                    &archive_path,
                    &cmd.dest_dir,
                    !to_folder,
                )?;
            }
            crate::archive::run_tool_command(&cmd)?;
            Ok(tr!("archive.extracted_name", name = &shown_name))
        })();
        emit(crate::Msg::Done {
            reload: vec![loc_clone],
            result: res,
        });
    });
}

pub fn compress_to_zip(s: &mut State, p: usize) {
    let loc = s.panes[p].loc.clone();
    let sel = selected(s, p);
    if sel.is_empty() {
        s.status = t!("archive.select_items_to_compress").into();
        return;
    }
    if !can_compress_selected(&loc, &sel) {
        s.status = if in_any_trash(&loc) {
            t!("actions.in_trash_read_only").into()
        } else {
            why_not_or(&loc, t!("archive.cant_compress_here"))
        };
        return;
    }
    let Location::Local(dir) = &loc else {
        s.status = t!("archive.cant_compress_here").into();
        return;
    };
    let zip_name = archive_zip_name(&loc, &sel);
    let dest_zip = crate::ops::unique_in(dir, &zip_name);
    let final_shown_zip = dest_zip
        .file_name()
        .and_then(|n| n.to_str())
        .map(shown)
        .unwrap_or_else(|| shown(&zip_name));
    let sources: Vec<PathBuf> = sel.iter().map(|e| dir.join(&e.name)).collect();
    let loc_clone = loc.clone();

    s.status = tr!("archive.compressing_name", name = &final_shown_zip);
    crate::background(s, move |emit| {
        let res = crate::archive::compress_to_zip_local(&sources, &dest_zip)
            .map(|_| tr!("archive.compressed_name", name = &final_shown_zip));
        emit(crate::Msg::Done {
            reload: vec![loc_clone],
            result: res,
        });
    });
}

// -----------------------------------------------------------------------------
// R3: Copy path, open in new tab, duplicate, terminal, reveal, selection, refresh

pub fn copy_path(s: &mut State, p: usize, tx: &mut Tx) {
    let loc = &s.panes[p].loc;
    let sel = selected(s, p);
    let paths: Vec<String> = if sel.is_empty() {
        if matches!(loc, Location::Computer) {
            Vec::new()
        } else {
            let t = crate::address::text(loc);
            if t.is_empty() {
                Vec::new()
            } else {
                vec![t]
            }
        }
    } else {
        sel.iter()
            .filter_map(|e| crate::address::item_path_text(loc, e))
            .collect()
    };
    if paths.is_empty() {
        s.status = t!("actions.nothing_to_copy_path").into();
        return;
    }
    let count = paths.len();
    let joined = paths.join("\n");
    let said = tn!("actions.copied_paths", count);
    copy_and_say(s, tx, joined, said);
}

pub fn open_in_new_tab(s: &mut State, p: usize) {
    let sel = selected(s, p);
    let target_loc = match sel.as_slice() {
        [one] if one.is_dir => crate::folder_in(&s.panes[p].loc, one),
        _ => s.panes[p].loc.clone(),
    };
    crate::tabs::open_new_tab(s, p, target_loc);
}

fn next_copy_name(
    name: &str,
    is_dir: bool,
    case_insensitive: bool,
    taken: &std::collections::HashSet<String>,
) -> String {
    let base = tr!("actions.copy_of_name", name = name);
    free_exact_name(&base, is_dir, case_insensitive, taken)
}

fn copy_local_path_to(
    src: &std::path::Path,
    dest: &std::path::Path,
    prog: &crate::ops::Progress,
) -> Result<(), String> {
    if prog.cancelled() {
        return Err(crate::ops::CANCELLED.into());
    }
    let meta = std::fs::symlink_metadata(src)
        .map_err(|e| tr!("common.couldnt_read_local_error", local = src.display(), error = e))?;
    if meta.file_type().is_symlink() {
        return Err(tr!("archive.symlink_refused", path = src.display()));
    }
    if meta.is_dir() {
        std::fs::create_dir_all(dest)
            .map_err(|e| tr!("common.couldnt_create_dir_error", dir = dest.display(), error = e))?;
        let rd = std::fs::read_dir(src).map_err(|e| {
            tr!("common.couldnt_read_local_error", local = src.display(), error = e)
        })?;
        for res in rd {
            let de = res.map_err(|e| {
                tr!("common.couldnt_read_local_error", local = src.display(), error = e)
            })?;
            copy_local_path_to(&de.path(), &dest.join(de.file_name()), prog)?;
        }
    } else {
        let copied = std::fs::copy(src, dest)
            .map_err(|e| tr!("common.couldnt_write_the_file_error", error = e))?;
        prog.bytes
            .fetch_add(copied, std::sync::atomic::Ordering::Relaxed);
        if prog.cancelled() {
            let _ = std::fs::remove_file(dest);
            return Err(crate::ops::CANCELLED.into());
        }
    }
    Ok(())
}

fn entry_to_drive_file(e: &Entry) -> openexplorer_gdrive::DriveFile {
    openexplorer_gdrive::DriveFile {
        id: e.id.clone(),
        name: e.name.clone(),
        is_dir: e.is_dir,
        mime: e.mime.clone().unwrap_or_default(),
        size: e.size,
        modified: e.modified,
        target: None,
        md5: e.md5.clone(),
        starred: e.starred,
        drive_id: None,
        owned_by_me: Some(true),
    }
}

fn duplicate_drive_folder_recursive(
    drive: &openexplorer_gdrive::Drive,
    src_id: &str,
    dest_parent_id: &str,
    dest_name: &str,
    shared_drive: Option<&str>,
    prog: &crate::ops::Progress,
) -> Result<(), String> {
    if prog.cancelled() {
        return Err(crate::ops::CANCELLED.into());
    }
    let new_folder = drive
        .create_folder(dest_name, dest_parent_id)
        .map_err(|e| e.to_string())?;
    let mut children = Vec::new();
    drive
        .list(src_id, shared_drive, |page, _more| {
            children.extend(page);
            !prog.cancelled()
        })
        .map_err(|e| e.to_string())?;
    if prog.cancelled() {
        return Err(crate::ops::CANCELLED.into());
    }
    for child in &children {
        if prog.cancelled() {
            return Err(crate::ops::CANCELLED.into());
        }
        if child.is_dir && child.target.is_none() {
            duplicate_drive_folder_recursive(
                drive,
                &child.id,
                &new_folder.id,
                &child.name,
                shared_drive,
                prog,
            )?;
        } else {
            drive
                .copy(child, &new_folder.id, &child.name)
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

pub fn duplicate(s: &mut State, p: usize) {
    let loc = s.panes[p].loc.clone();
    let sel = selected(s, p);
    if sel.is_empty() {
        return;
    }
    if !editable(&loc) || in_any_trash(&loc) {
        s.status = if in_any_trash(&loc) {
            t!("actions.in_trash_read_only").into()
        } else {
            why_not_or(&loc, t!("actions.cant_duplicate_here"))
        };
        return;
    }
    match &loc {
        Location::Local(dir) => {
            let rows: Vec<(crate::transfers::End, crate::transfers::End)> = sel
                .iter()
                .map(|e| {
                    let src = dir.join(&e.name);
                    (
                        crate::transfers::End::local(&src),
                        crate::transfers::End::local(dir),
                    )
                })
                .collect();
            let batch = crate::transfers::queue(
                &mut s.transfers,
                s.waker.clone(),
                crate::transfers::Op::Copy,
                rows,
            );
            let dir_clone = dir.clone();
            let loc_clone = loc.clone();
            let items: Vec<(String, bool)> =
                sel.into_iter().map(|e| (e.name, e.is_dir)).collect();
            crate::background(s, move |emit| {
                let mut taken = std::collections::HashSet::new();
                if let Ok(rd) = std::fs::read_dir(&dir_clone) {
                    for de in rd.flatten() {
                        let name = de.file_name().to_string_lossy().into_owned();
                        taken.insert(if crate::ops::IGNORES_CASE {
                            name.to_lowercase()
                        } else {
                            name
                        });
                    }
                }
                let done_count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
                let done_ref = done_count.clone();
                let res = batch.run(|i, prog| {
                    let (name, is_dir) = &items[i];
                    let copy_name = next_copy_name(name, *is_dir, crate::ops::IGNORES_CASE, &taken);
                    taken.insert(if crate::ops::IGNORES_CASE {
                        copy_name.to_lowercase()
                    } else {
                        copy_name.clone()
                    });
                    let src = dir_clone.join(name);
                    let dest = dir_clone.join(&copy_name);
                    if let Err(e) = copy_local_path_to(&src, &dest, prog) {
                        if *is_dir {
                            let _ = std::fs::remove_dir_all(&dest);
                        } else {
                            let _ = std::fs::remove_file(&dest);
                        }
                        return Err(e);
                    }
                    done_ref.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    Ok(())
                });
                let final_res = match res {
                    Ok(_) => {
                        let n = done_count.load(std::sync::atomic::Ordering::Relaxed);
                        Ok(tn!("actions.duplicated_items", n))
                    }
                    Err(e) => Err(e),
                };
                emit(crate::Msg::Done {
                    reload: vec![loc_clone],
                    result: final_res,
                });
            });
        }
        Location::Drive { email, .. } => {
            if !s.accounts.iter().any(|a| a.email == *email) {
                s.status = tr!("actions.bookmark_account_missing", account = email);
                return;
            }
            let Some((_, parent_id)) = drive_folder(&loc) else {
                s.status = t!("actions.cant_duplicate_here").into();
                return;
            };
            let shared_drive = drive_shared_id(&loc);
            let rows: Vec<(crate::transfers::End, crate::transfers::End)> = sel
                .iter()
                .map(|e| {
                    (
                        crate::transfers::End::drive_item(&loc, e),
                        crate::transfers::End::drive(&loc, None),
                    )
                })
                .collect();
            let batch = crate::transfers::queue(
                &mut s.transfers,
                s.waker.clone(),
                crate::transfers::Op::Copy,
                rows,
            );
            let aref = crate::AccountRef::of(s, email);
            let loc_clone = loc.clone();
            let items: Vec<openexplorer_gdrive::DriveFile> =
                sel.iter().map(entry_to_drive_file).collect();
            crate::background(s, move |emit| {
                let drive = match aref.open(emit) {
                    Ok(d) => d,
                    Err(e) => {
                        batch.abandon(&e);
                        emit(crate::Msg::Done {
                            reload: vec![loc_clone],
                            result: Err(e),
                        });
                        return;
                    }
                };
                let mut taken = std::collections::HashSet::new();
                if let Err(e) = drive.list(&parent_id, shared_drive.as_deref(), |page, _more| {
                    for f in page {
                        taken.insert(shown(&f.name));
                    }
                    true
                }) {
                    let msg = e.to_string();
                    batch.abandon(&msg);
                    emit(crate::Msg::Done {
                        reload: vec![loc_clone],
                        result: Err(msg),
                    });
                    return;
                }
                let done_count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
                let done_ref = done_count.clone();
                let res = batch.run(|i, prog| {
                    let df = &items[i];
                    let copy_name = next_copy_name(&shown(&df.name), df.is_dir, false, &taken);
                    taken.insert(copy_name.clone());
                    let typed_copy = typed(&copy_name);
                    if df.is_dir && df.target.is_none() {
                        duplicate_drive_folder_recursive(
                            &drive,
                            &df.id,
                            &parent_id,
                            &typed_copy,
                            shared_drive.as_deref(),
                            prog,
                        )?;
                    } else {
                        drive
                            .copy(df, &parent_id, &typed_copy)
                            .map_err(|e| e.to_string())?;
                    }
                    done_ref.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    Ok(())
                });
                let final_res = match res {
                    Ok(_) => {
                        let n = done_count.load(std::sync::atomic::Ordering::Relaxed);
                        Ok(tn!("actions.duplicated_items", n))
                    }
                    Err(e) => Err(e),
                };
                emit(crate::Msg::Done {
                    reload: vec![loc_clone],
                    result: final_res,
                });
            });
        }
        Location::Server { .. } => {
            crate::servers::duplicate(s, &loc, sel);
        }
        _ => {
            s.status = t!("actions.cant_duplicate_here").into();
        }
    }
}

pub fn open_in_terminal(s: &mut State, p: usize) {
    let loc = &s.panes[p].loc;
    let Location::Local(dir) = loc else {
        s.status = t!("actions.terminal_local_only").into();
        return;
    };
    if crate::network::is_server(dir) {
        s.status = t!("actions.terminal_local_only").into();
        return;
    }
    let sel = selected(s, p);
    let target = match sel.as_slice() {
        [one] if one.is_dir => dir.join(&one.name),
        _ => dir.clone(),
    };
    if let Err(e) = crate::ops::open_in_terminal(&target) {
        s.status = e;
    }
}

pub fn reveal_in_os(s: &mut State, p: usize) {
    let loc = &s.panes[p].loc;
    let sel = selected(s, p);
    match loc {
        Location::Local(dir) => {
            if crate::network::is_server(dir) {
                s.status = t!("actions.reveal_local_only").into();
                return;
            }
            let res = if let Some(first) = sel.first() {
                crate::ops::reveal_in_os(&dir.join(&first.name))
            } else {
                crate::ops::open_folder_in_os(dir)
            };
            if let Err(e) = res {
                s.status = e;
            }
        }
        Location::Found(_) => {
            if let Some(first) = sel.first() {
                let target = PathBuf::from(&first.id);
                if crate::network::is_server(&target) {
                    s.status = t!("actions.reveal_local_only").into();
                    return;
                }
                if let Err(e) = crate::ops::reveal_in_os(&target) {
                    s.status = e;
                }
            }
        }
        _ => {
            s.status = t!("actions.reveal_local_only").into();
        }
    }
}

pub fn select_all(s: &mut State, p: usize) {
    let pane = &mut s.panes[p];
    pane.selected.clear();
    for entry in &pane.entries {
        pane.selected.insert(entry.id.clone());
    }
}

pub fn invert_selection(s: &mut State, p: usize) {
    let pane = &mut s.panes[p];
    let prev = std::mem::take(&mut pane.selected);
    for entry in &pane.entries {
        if !prev.contains(&entry.id) {
            pane.selected.insert(entry.id.clone());
        }
    }
}

pub fn refresh(s: &mut State, p: usize) {
    crate::refresh(s, p);
}

/// Renames `item` to `name`, or with no item creates folder `name`, in pane `pane`'s folder.
/// Renames `item` (or makes a new folder, `None`) to `name` as typed over the shown one: in
/// Drive each `／` goes back to the `/` it shows (see [`crate::model::NAME_SLASH`]).
pub fn apply_name(s: &mut State, pane: usize, item: Option<Entry>, name: String) {
    let loc = s.panes[pane].loc.clone();
    apply_name_in(s, pane, loc, item, name);
}

pub fn apply_name_in(s: &mut State, pane: usize, loc: Location, item: Option<Entry>, name: String) {
    let shown_name = name.clone();
    let name = if matches!(loc, Location::Drive { .. } | Location::DriveSearch(_)) { typed(&name) } else { name };
    // Unchanged as shown (a real `／` kept), or the same name typed with `/`.
    if item.as_ref().is_some_and(|i| shown(&i.name) == shown_name || i.name == name) {
        return;
    }
    // A pane or a tab in a folder renamed follows it once the rename is done.
    if let Some(dir) = item.as_ref().filter(|i| i.is_dir && !matches!(loc, Location::Mock(_) | Location::Found(_))) {
        let from = crate::folder_in(&loc, dir);
        if crate::tabs::any_inside(s, &from) {
            let to = crate::folder_in(&loc, &Entry { name: name.clone(), ..dir.clone() });
            s.renamed.push((loc.clone(), from, to));
        }
    }
    match (&loc, item) {
        (Location::Local(_) | Location::Found(_), Some(item)) => {
            let Some(from) = loc.local_path(&item) else { return };
            let what = tr!("common.rename_name_to_new_name", name = item.name, new_name = name);
            undo::local_job(s, vec![loc.clone()], move |_| what, move |rec| {
                let to = ops::rename(&from, &name)?;
                rec.add([Step::Move { from: to, to: from }]);
                Ok(tr!("common.renamed_to_name", name))
            });
        }
        (Location::Local(dir), None) => {
            let dir = dir.clone();
            let what = tr!("common.create_the_folder_name", name);
            undo::local_job(s, vec![loc.clone()], move |_| what, move |rec| {
                let path = ops::new_folder(&dir, &name)?;
                rec.add([Step::RemoveDir { path }]);
                Ok(tr!("common.folder_name_created", name))
            });
        }
        (Location::Drive { .. } | Location::DriveSearch(_), Some(item)) => {
            let email = match &loc {
                Location::Drive { email, .. } => Some(email.clone()),
                _ => item_account(&loc, &item).map(str::to_string),
            };
            let Some(email) = email else { return };
            let what = tr!("actions.rename_shown_to_shown_name", shown = shown(&item.name), shown_name);
            let (who, tell, here) = (email.clone(), teller(s), loc.clone());
            undo::drive_job(s, &email, account_panes_and(s, &email, &loc), move |_| what, move |d, rec| {
                let file = d.rename(&item.id, &name)?;
                rec.add([Step::DriveRename { email: who, id: item.id.clone(), from: file.name.clone(), to: item.name.clone() }]);
                tell(renamed_on_drive(&here, &item, file));
                if let Some(msg) = rename_settled(&here) {
                    tell(msg);
                }
                Ok(tr!("actions.renamed_to_shown_name", shown_name))
            });
        }
        (Location::Drive { .. }, None) => {
            let Some((email, folder)) = drive_folder(&loc) else { return not_here(s, pane) };
            let what = tr!("actions.create_the_folder_shown_name", shown_name);
            let who = email.clone();
            undo::drive_job(s, &email, vec![loc.clone()], move |_| what, move |d, rec| {
                let made = d.create_folder(&name, &folder)?;
                rec.add([Step::DriveTrash { email: who, id: made.id, name: made.name, empty: true }]);
                Ok(tr!("actions.folder_shown_name_created", shown_name))
            });
        }
        (Location::Server { find: None, .. }, None) => crate::servers::name(s, &loc, None, name),
        (Location::Server { .. }, Some(item)) => crate::servers::name(s, &loc, Some(item), name),
        (Location::Computer | Location::Mock(_) | Location::Found(_) | Location::DriveSearch(_) | Location::Server { .. }, _) => not_here(s, pane),
    }
}

// ---------------------------------------------------------------------------------------------
// Properties

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PropTab {
    General,
    Details,
    Versions,
}

/// One local item's facts, read as Propriedades opens.
pub struct LocalInfo {
    pub path: PathBuf,
    pub created: Option<SystemTime>,
    pub accessed: Option<SystemTime>,
    pub attributes: Vec<&'static str>,
}

/// What a background task found for the open Propriedades.
pub enum PropUpdate {
    Details(Result<Details, String>),
    Totals(ops::Totals),
    Md5(Result<String, String>),
    Revisions(Result<Vec<Revision>, String>),
    Sharing(Result<Sharing, String>),
}

/// The open Propriedades: what it shows and what's still being worked out.
pub struct Props {
    pub pane: usize,
    /// The folder the items are in: the pane's, or a tree folder's parent.
    pub loc: Location,
    pub items: Vec<Entry>,
    pub tab: PropTab,
    /// Numbers this dialog, so answers meant for one closed since are dropped.
    pub id: u64,
    /// Cleared when the dialog closes, so a folder walk or a hash stops early.
    pub alive: Arc<AtomicBool>,
    pub local: Option<LocalInfo>,
    /// Folder contents adding up, for local folders and several items.
    pub totals: Option<ops::Totals>,
    pub md5: Option<Result<String, String>>,
    pub md5_running: bool,
    /// The Tipo row: the items' shared type, or "Vários tipos".
    pub kind: String,
    /// The listed sizes added up: files, and folders whose listing gave a size (OneDrive's, which
    /// can lag behind); other folders' contents not included.
    pub listed_bytes: u64,
    pub details: Option<Result<Details, String>>,
    pub revisions: Option<Result<Vec<Revision>, String>>,
    pub revisions_asked: bool,
    /// Who a Drive item is shared with.
    pub sharing: Option<Result<Sharing, String>>,
}

impl Props {
    pub fn single(&self) -> Option<&Entry> {
        match self.items.as_slice() {
            [e] => Some(e),
            _ => None,
        }
    }

    /// Whether the name field renames: one item, somewhere names can change.
    pub fn renamable(&self) -> bool {
        self.single().is_some() && items_editable(&self.loc) && !holds_a_share(&self.loc, &self.items)
    }

    /// The Histórico de versões tab is for one Drive file (folders have no versions).
    pub fn has_versions(&self) -> bool {
        matches!(self.loc, Location::Drive { .. } | Location::DriveSearch(_)) && self.single().is_some_and(|e| !e.is_dir)
    }
}

fn props_mut(s: &mut State) -> Option<&mut Props> {
    match &mut s.dialog {
        Some(Dialog::Properties(p)) => Some(p),
        _ => None,
    }
}

/// Runs local `work` for the open Propriedades (Drive's answers come through [`drive_task`]); its
/// answer lands only if that dialog is still open. `work` gives what the task found; a panic in
/// it ends that same task with the error (the hash row stops saying "Calculando…"), through
/// `failed`.
fn props_job(s: &State, id: u64, failed: fn(String) -> PropUpdate, work: impl FnOnce() -> PropUpdate + Send + 'static) {
    background(s, move |emit| emit(Msg::Prop { id, update: crate::catch_panic(t!("actions.read_the_properties"), || Ok(work())).unwrap_or_else(failed) }));
}

pub fn properties(s: &mut State, p: usize) {
    let items = selected(s, p);
    if items.is_empty() {
        return;
    }
    let loc = s.panes[p].loc.clone();
    properties_of(s, p, loc, items);
}

/// Opens Propriedades for `items` belonging to `loc` (used both by the file list and by
/// right-clicking a folder in the navigation tree).
pub fn properties_of(s: &mut State, p: usize, loc: Location, items: Vec<Entry>) {
    if items.is_empty() {
        return;
    }
    close_properties(s);
    s.props_seq += 1;
    let id = s.props_seq;
    let alive = Arc::new(AtomicBool::new(true));
    let mut local = None;
    if loc.is_local() {
        // One item: its dates and attributes now (one metadata call). Folders and several
        // items: their contents add up in the background.
        if let [e] = items.as_slice()
            && let Some(path) = loc.local_path(e)
        {
            let meta = std::fs::symlink_metadata(&path).ok();
            local = Some(LocalInfo {
                created: meta.as_ref().and_then(|m| m.created().ok()),
                accessed: meta.as_ref().and_then(|m| m.accessed().ok()),
                attributes: meta.as_ref().map(ops::attributes).unwrap_or_default(),
                path,
            });
        }
        if items.len() > 1 || items.iter().any(|e| e.is_dir) {
            let paths: Vec<PathBuf> = items.iter().filter_map(|e| loc.local_path(e)).collect();
            let alive = alive.clone();
            props_job(s, id, |_| PropUpdate::Totals(ops::Totals::default()), move || PropUpdate::Totals(ops::totals(&paths, &|| !alive.load(Ordering::Relaxed))));
        }
    }
    // One Drive item: its owner, dates, description and checksum from Drive.
    if let [item] = items.as_slice()
        && let Some(email) = item_account(&loc, item)
    {
        let (details_id, sharing_id) = (item.id.clone(), item.id.clone());
        drive_task(s, email, t!("actions.read_the_properties"), move |d| d.details(&details_id), move |r| Msg::Prop { id, update: PropUpdate::Details(r) });
        drive_task(s, email, t!("actions.read_the_properties"), move |d| d.sharing(&sharing_id), move |r| Msg::Prop { id, update: PropUpdate::Sharing(r) });
    }
    if let [item] = items.as_slice() {
        s.name_edit = name_field(item);
    }
    let first = items[0].kind_label();
    let kind = if items.iter().all(|e| e.kind_label() == first) { first } else { t!("actions.various_types").into() };
    let listed_bytes = items.iter().filter_map(|e| e.size).sum();
    s.dialog = Some(Dialog::Properties(Box::new(Props {
        pane: p,
        loc,
        kind,
        listed_bytes,
        items,
        tab: PropTab::General,
        id,
        alive,
        local,
        totals: None,
        md5: None,
        md5_running: false,
        details: None,
        revisions: None,
        revisions_asked: false,
        sharing: None,
    })));
}

/// An answer for Propriedades number `id`.
pub fn props_update(s: &mut State, id: u64, update: PropUpdate) {
    let Some(p) = props_mut(s).filter(|p| p.id == id) else { return };
    match update {
        PropUpdate::Details(d) => p.details = Some(d),
        PropUpdate::Totals(t) => p.totals = Some(t),
        PropUpdate::Md5(m) => {
            p.md5 = Some(m);
            p.md5_running = false;
        }
        PropUpdate::Revisions(r) => p.revisions = Some(r),
        PropUpdate::Sharing(r) => p.sharing = Some(r),
    }
}

pub fn props_tab(s: &mut State, tab: PropTab) {
    let Some(p) = props_mut(s) else { return };
    p.tab = tab;
    // Versions load the first time their tab opens.
    if tab != PropTab::Versions || p.revisions_asked {
        return;
    }
    p.revisions_asked = true;
    let id = p.id;
    let Some(item) = p.single() else { return };
    let item_id = item.id.clone();
    let Some(email) = item_account(&p.loc, item).map(str::to_string) else { return };
    let email = email.as_str();
    drive_task(s, email, t!("actions.read_the_versions"), move |d| d.revisions(&item_id), move |r| Msg::Prop { id, update: PropUpdate::Revisions(r) });
}

/// Works out a local file's MD5 on request: reading a large file takes a while.
pub fn props_md5(s: &mut State) {
    let Some(p) = props_mut(s) else { return };
    let Some(path) = p.local.as_ref().map(|l| l.path.clone()) else { return };
    p.md5_running = true;
    let (id, alive) = (p.id, p.alive.clone());
    props_job(s, id, |e| PropUpdate::Md5(Err(e)), move || PropUpdate::Md5(ops::md5_file(&path, &|| !alive.load(Ordering::Relaxed))));
}

/// OK: renames when the name was changed, then closes.
pub fn props_ok(s: &mut State) {
    let Some(Dialog::Properties(p)) = &s.dialog else { return };
    let rename = p.renamable().then(|| (p.pane, p.loc.clone(), p.single().cloned())).and_then(|(pane, loc, e)| e.map(|e| (pane, loc, e)));
    let name = s.name_edit.text.trim().to_string();
    if let Some((pane, loc, item)) = rename
        && name != shown(&item.name)
    {
        if let Some(why) = name_problem(&loc, &name) {
            s.status = why;
            return;
        }
        close_properties(s);
        apply_name_in(s, pane, loc, Some(item), name);
        return;
    }
    close_properties(s);
}

/// Closes Propriedades and stops what it still had running.
pub fn close_properties(s: &mut State) {
    if let Some(Dialog::Properties(p)) = &s.dialog {
        p.alive.store(false, Ordering::Relaxed);
        s.dialog = None;
    }
}

/// Opens the Compare modal for two selected files in `pane` or across dual panes.
pub fn compare(s: &mut State, pane: usize) {
    crate::compare::open_from_panes(s, pane);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Drive name's `/` shows as `／` in the rename field, its stem selected by bytes, and
    /// what's typed goes back to `/` for Drive.
    #[test]
    fn a_slash_in_a_name_is_edited_as_shown() {
        let e = Entry { id: "f1".into(), name: "a/b.txt".into(), is_dir: false, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
        let edit = name_field(&e);
        assert_eq!(edit.text, "a／b.txt");
        assert_eq!((edit.anchor.min(edit.focus), edit.anchor.max(edit.focus)), (0, "a／b".len()));
        assert_eq!(typed(&edit.text), "a/b.txt");
        assert_eq!(shown("Relatório 2025.pdf"), "Relatório 2025.pdf");
    }

    fn drive(space: Space, path: &[&str]) -> Location {
        Location::Drive { email: "a@b".into(), space, path: path.iter().map(|id| (id.to_string(), id.to_string())).collect() }
    }

    /// What each account's places allow, written down before the questions went through
    /// `crate::accounts`: the top, an area, a folder in it, the bins, a search; and a plain
    /// server beside them.
    #[test]
    fn each_accounts_places_allow_what_they_did() {
        const WAS: &str = r#"mega [] find=false: editable=0 items=0 trash=0 why="O topo da conta MEGA só tem Drive na nuv"
mega [] find=true: editable=0 items=0 trash=0 why="O topo da conta MEGA só tem Drive na nuv"
mega ["Drive na nuvem"] find=false: editable=1 items=1 trash=0 why="Não dá para fazer isso aqui."
mega ["Drive na nuvem"] find=true: editable=0 items=1 trash=0 why="Os resultados da pesquisa não são uma pa"
mega ["Drive na nuvem", "x"] find=false: editable=1 items=1 trash=0 why="Não dá para fazer isso aqui."
mega ["Drive na nuvem", "x"] find=true: editable=0 items=1 trash=0 why="Os resultados da pesquisa não são uma pa"
mega ["Lixeira"] find=false: editable=0 items=1 trash=1 why="A Lixeira do MEGA não recebe itens: excl"
mega ["Lixeira"] find=true: editable=0 items=1 trash=0 why="A Lixeira do MEGA não recebe itens: excl"
mega ["Lixeira", "x"] find=false: editable=0 items=1 trash=0 why="A Lixeira do MEGA não recebe itens: excl"
mega ["Lixeira", "x"] find=true: editable=0 items=1 trash=0 why="A Lixeira do MEGA não recebe itens: excl"
mega ["Compartilhados comigo"] find=false: editable=0 items=0 trash=0 why="Compartilhados comigo lista as pastas qu"
mega ["Compartilhados comigo"] find=true: editable=0 items=0 trash=0 why="Compartilhados comigo lista as pastas qu"
mega ["Compartilhados comigo", "x"] find=false: editable=1 items=1 trash=0 why="Não dá para fazer isso aqui."
mega ["Compartilhados comigo", "x"] find=true: editable=0 items=1 trash=0 why="Os resultados da pesquisa não são uma pa"
mega ["Compartilhados comigo", "x", "y"] find=false: editable=1 items=1 trash=0 why="Não dá para fazer isso aqui."
mega ["Compartilhados comigo", "x", "y"] find=true: editable=0 items=1 trash=0 why="Os resultados da pesquisa não são uma pa"
dropbox [] find=false: editable=1 items=1 trash=0 why="Não dá para fazer isso aqui."
dropbox [] find=true: editable=0 items=1 trash=0 why="Os resultados da pesquisa não são uma pa"
dropbox ["x"] find=false: editable=1 items=1 trash=0 why="Não dá para fazer isso aqui."
dropbox ["x"] find=true: editable=0 items=1 trash=0 why="Os resultados da pesquisa não são uma pa"
dropbox ["x", "y"] find=false: editable=1 items=1 trash=0 why="Não dá para fazer isso aqui."
dropbox ["x", "y"] find=true: editable=0 items=1 trash=0 why="Os resultados da pesquisa não são uma pa"
b2 [] find=false: editable=0 items=0 trash=0 why="O topo da conta B2 só lista os buckets: "
b2 [] find=true: editable=0 items=0 trash=0 why="O topo da conta B2 só lista os buckets: "
b2 ["bucket"] find=false: editable=1 items=1 trash=0 why="Não dá para fazer isso aqui."
b2 ["bucket"] find=true: editable=0 items=1 trash=0 why="Os resultados da pesquisa não são uma pa"
b2 ["bucket", "x"] find=false: editable=1 items=1 trash=0 why="Não dá para fazer isso aqui."
b2 ["bucket", "x"] find=true: editable=0 items=1 trash=0 why="Os resultados da pesquisa não são uma pa"
onedrive [] find=false: editable=0 items=0 trash=0 why="O topo da conta OneDrive só tem as pasta"
onedrive [] find=true: editable=0 items=0 trash=0 why="O topo da conta OneDrive só tem as pasta"
onedrive ["Meus arquivos"] find=false: editable=1 items=1 trash=0 why="Não dá para fazer isso aqui."
onedrive ["Meus arquivos"] find=true: editable=0 items=1 trash=0 why="Os resultados da pesquisa não são uma pa"
onedrive ["Meus arquivos", "x"] find=false: editable=1 items=1 trash=0 why="Não dá para fazer isso aqui."
onedrive ["Meus arquivos", "x"] find=true: editable=0 items=1 trash=0 why="Os resultados da pesquisa não são uma pa"
onedrive ["Lixeira"] find=false: editable=0 items=1 trash=1 why="A Lixeira do OneDrive não recebe itens n"
onedrive ["Lixeira"] find=true: editable=0 items=1 trash=0 why="A Lixeira do OneDrive não recebe itens n"
onedrive ["Lixeira", "x"] find=false: editable=0 items=1 trash=0 why="A Lixeira do OneDrive não recebe itens n"
onedrive ["Lixeira", "x"] find=true: editable=0 items=1 trash=0 why="A Lixeira do OneDrive não recebe itens n"
sftp [] find=false: editable=1 items=1 trash=0 why="Não dá para fazer isso aqui."
sftp [] find=true: editable=0 items=1 trash=0 why="Os resultados da pesquisa não são uma pa"
sftp ["x"] find=false: editable=1 items=1 trash=0 why="Não dá para fazer isso aqui."
sftp ["x"] find=true: editable=0 items=1 trash=0 why="Os resultados da pesquisa não são uma pa"
"#;
        use openexplorer_remote::Server;
        let servers = [
            ("mega", Server::mega("ana@exemplo.com"), vec![vec![], vec!["Drive na nuvem"], vec!["Drive na nuvem", "x"], vec!["Lixeira"], vec!["Lixeira", "x"], vec!["Compartilhados comigo"], vec!["Compartilhados comigo", "x"], vec!["Compartilhados comigo", "x", "y"]]),
            ("dropbox", Server::dropbox("ana@exemplo.com"), vec![vec![], vec!["x"], vec!["x", "y"]]),
            ("b2", Server::b2("000ab12cd", "chave"), vec![vec![], vec!["bucket"], vec!["bucket", "x"]]),
            ("onedrive", Server::onedrive("d1", "ana@exemplo.com"), vec![vec![], vec!["Meus arquivos"], vec!["Meus arquivos", "x"], vec!["Lixeira"], vec!["Lixeira", "x"]]),
            ("sftp", Server { id: "s1".into(), protocol: openexplorer_remote::Protocol::Sftp, host: "nas".into(), port: 22, ..Server::mega("x") }, vec![vec![], vec!["x"]]),
        ];
        let mut table = String::new();
        for (name, server, paths) in servers {
            for path in paths {
                for find in [false, true] {
                    let path: Vec<String> = path.iter().map(|p| p.to_string()).collect();
                    let mut loc = crate::servers::folder(&server, path.clone());
                    if find && let Location::Server { find: f, .. } = &mut loc {
                        *f = Some("x".into());
                    }
                    let why: String = why_not(&loc).chars().take(40).collect();
                    table.push_str(&format!("{name} {path:?} find={find}: editable={} items={} trash={} why={why:?}\n", editable(&loc) as u8, items_editable(&loc) as u8, in_trash(&loc) as u8));
                }
            }
        }
        assert_eq!(table, WAS);
    }

    /// A search looks where the pane is: under a folder (in its shared drive when it sits in
    /// one), a whole shared drive, My Drive; from views and Lixeira, everywhere. Searching from
    /// results keeps their scope; blank words search nothing.
    #[test]
    fn a_search_looks_where_the_pane_is() {
        use openexplorer_gdrive::search::Within;
        let scope = |loc: &Location, text: &str| match search_from(loc, text) {
            Some(Location::Drive { space: Space::Search(q), path, .. }) if path.is_empty() => Some((q.text, q.within, q.place)),
            other => panic!("not a search: {other:?}"),
        };
        let shared = Space::Shared { id: "0AA".into(), name: "Equipe".into() };
        assert_eq!(search_from(&drive(Space::MyDrive, &[]), "  "), None);
        assert_eq!(search_from(&Location::Local("C:\\".into()), "x"), None);
        assert_eq!(scope(&drive(Space::MyDrive, &[]), " relatório   2025 "), Some(("relatório 2025".into(), Within::MyDrive, "Meu Drive".into())));
        assert_eq!(scope(&drive(Space::MyDrive, &["f1", "f2"]), "x").map(|q| q.1), Some(Within::Folder { id: "f2".into(), shared_drive: None }));
        assert_eq!(scope(&drive(shared.clone(), &[]), "x").map(|q| q.1), Some(Within::SharedDrive("0AA".into())));
        assert_eq!(scope(&drive(shared, &["f1"]), "x").map(|q| q.1), Some(Within::Folder { id: "f1".into(), shared_drive: Some("0AA".into()) }));
        assert_eq!(scope(&drive(Space::Starred, &["f1"]), "x").map(|q| q.1), Some(Within::Folder { id: "f1".into(), shared_drive: None }));
        for everywhere in [drive(Space::Starred, &[]), drive(Space::SharedDrives, &[]), drive(Space::Trash, &[]), drive(Space::Trash, &["f1"])] {
            assert_eq!(scope(&everywhere, "x").map(|q| q.1), Some(Within::Everything));
        }
        let results = search_from(&drive(Space::MyDrive, &["f1"]), "a").unwrap();
        assert_eq!(scope(&results, "b"), Some(("b".into(), Within::Folder { id: "f1".into(), shared_drive: None }, "f1".into())));
        // A folder opened from the results searches under it.
        let Location::Drive { email, space, .. } = results else { unreachable!() };
        let inside = Location::Drive { email, space, path: vec![("f9".into(), "Nove".into())] };
        assert_eq!(scope(&inside, "c").map(|q| (q.1, q.2)), Some((Within::Folder { id: "f9".into(), shared_drive: None }, "Nove".into())));
    }

    #[test]
    fn drive_folders_resolve_to_the_id_to_write_into() {
        assert_eq!(drive_folder(&drive(Space::MyDrive, &[])), Some(("a@b".into(), "root".into())));
        assert_eq!(drive_folder(&drive(Space::MyDrive, &["f1", "f2"])), Some(("a@b".into(), "f2".into())));
        let shared = Space::Shared { id: "0AA".into(), name: "Equipe".into() };
        assert_eq!(drive_folder(&drive(shared.clone(), &[])), Some(("a@b".into(), "0AA".into())));
        assert_eq!(drive_folder(&drive(Space::SharedDrives, &[])), None);
        // Drive's views aren't folders, but a folder opened from one is; nothing in Lixeira is.
        for view in [Space::SharedWithMe, Space::Starred, Space::Recent, Space::Trash] {
            assert_eq!(drive_folder(&drive(view, &[])), None);
        }
        assert_eq!(drive_folder(&drive(Space::Starred, &["f1"])), Some(("a@b".into(), "f1".into())));
        assert_eq!(drive_folder(&drive(Space::Trash, &["f1"])), None);
        // Items listed in a view download like any others; Lixeira's and the drives list don't.
        let local = Location::Local("C:\\".into());
        assert!(fits(&drive(Space::Starred, &[]), &local));
        assert!(fits(&drive(Space::SharedWithMe, &[]), &local));
        assert!(!fits(&drive(Space::Trash, &[]), &local));
        assert!(!fits(&drive(Space::SharedDrives, &[]), &local));
    }

    #[test]
    fn views_take_no_paste_or_new_folder_and_say_why() {
        let mut s = crate::init();
        s.cache = crate::cache::Cache::memory_only();
        s.panes[1].go(drive(Space::Starred, &[]));
        ask_new_folder(&mut s, 1, &mut Tx::default());
        assert!(s.dialog.is_none());
        assert!(s.status.starts_with("Com estrela é uma lista do Google Drive"), "{}", s.status);
        s.clip = Some(Clip { mode: ClipMode::Copy, from: drive(Space::MyDrive, &[]), items: vec![], picked_at: 0.0 });
        s.status.clear();
        paste(&mut s, 1);
        assert!(s.status.starts_with("Com estrela é uma lista"), "{}", s.status);
        assert!(s.transfers.is_empty());
        s.panes[1].go(drive(Space::Trash, &[]));
        paste(&mut s, 1);
        assert!(s.status.contains("Restaurar"), "{}", s.status);
        // Items in a view can still be copied, starred, renamed and trashed; in Lixeira not.
        assert!(items_editable(&drive(Space::Recent, &[])) && !editable(&drive(Space::Recent, &[])));
        assert!(!items_editable(&drive(Space::Trash, &[])));
        assert!(in_trash(&drive(Space::Trash, &[])) && !in_trash(&drive(Space::Trash, &["f1"])));
    }

    /// In a MEGA account, Excluir sends to its Rubbish Bin (no "for good" question), and in the
    /// Rubbish Bin it asks before deleting for good; the bin's top offers Restaurar and Esvaziar.
    /// The account's top and Compartilhados comigo take nothing new.
    #[test]
    fn mega_deletes_to_its_rubbish_bin() {
        let mut s = crate::init();
        s.cache = crate::cache::Cache::memory_only();
        let sv = openexplorer_remote::Server::mega("ana@exemplo.com");
        let at = |path: &[&str]| crate::servers::folder(&sv, path.iter().map(|p| p.to_string()).collect());
        let e = |id: &str| Entry { id: id.into(), name: id.into(), is_dir: false, size: Some(1), modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
        for (path, purge) in [(&["Drive na nuvem"][..], false), (&["Drive na nuvem", "Fotos"], false), (&["Lixeira"], true), (&["Lixeira", "Velha"], true), (&["Compartilhados comigo", "Deles"], true)] {
            s.dialog = None;
            s.panes[1].go(at(path));
            s.panes[1].set_entries(Ok(vec![e("a.txt")]));
            s.panes[1].selected = ["a.txt".to_string()].into();
            ask_delete(&mut s, 1);
            match &s.dialog {
                Some(Dialog::Purge { .. }) => assert!(purge, "{path:?} deletes for good"),
                Some(Dialog::Delete { .. }) => assert!(!purge, "{path:?} sends to the bin"),
                _ => panic!("no dialog at {path:?}"),
            }
        }
        assert!(in_trash(&at(&["Lixeira"])) && !in_trash(&at(&["Lixeira", "Velha"])));
        s.dialog = None;
        s.panes[1].go(at(&["Lixeira"]));
        ask_empty_trash(&mut s, 1);
        assert!(matches!(&s.dialog, Some(Dialog::EmptyTrash { email }) if email == "mega:ana@exemplo.com"));
        assert!(editable(&at(&["Drive na nuvem"])) && editable(&at(&["Compartilhados comigo", "Deles"])));
        assert!(!editable(&at(&[])) && !editable(&at(&["Compartilhados comigo"])) && !editable(&at(&["Lixeira"])));
        assert!(!items_editable(&at(&[])) && items_editable(&at(&["Drive na nuvem"])));
        assert!(why_not(&at(&["Lixeira"])).contains("Lixeira do MEGA"));
    }

    /// A work OneDrive account's Lixeira: Del asks before deleting for good, Esvaziar goes to
    /// the account, and nothing is put in it.
    #[test]
    fn a_onedrive_lixeira_is_a_trash() {
        let mut s = crate::init();
        s.cache = crate::cache::Cache::memory_only();
        let sv = openexplorer_remote::Server::onedrive("b!x", "ana@contoso.com");
        let at = |path: &[&str]| crate::servers::folder(&sv, path.iter().map(|p| p.to_string()).collect());
        assert!(in_trash(&at(&["Lixeira"])) && !in_trash(&at(&["Lixeira", "Velha"])) && !in_trash(&at(&["Meus arquivos"])));
        assert!(!editable(&at(&["Lixeira"])) && editable(&at(&["Meus arquivos"])));
        s.panes[1].go(at(&["Lixeira"]));
        let e = Entry { id: "a.txt".into(), name: "a.txt".into(), is_dir: false, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
        s.panes[1].set_entries(Ok(vec![e]));
        s.panes[1].selected = ["a.txt".to_string()].into();
        ask_delete(&mut s, 1);
        assert!(matches!(&s.dialog, Some(Dialog::Purge { loc, .. }) if *loc == s.panes[1].loc));
        s.dialog = None;
        ask_empty_trash(&mut s, 1);
        assert!(matches!(&s.dialog, Some(Dialog::EmptyTrash { email }) if email == "onedrive:b!x"));
    }

    #[test]
    fn lixeira_asks_before_deleting_for_good() {
        let mut s = crate::init();
        s.cache = crate::cache::Cache::memory_only();
        s.panes[1].go(drive(Space::Trash, &[]));
        let e = |id: &str| Entry { id: id.into(), name: id.into(), is_dir: false, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
        s.panes[1].set_entries(Ok(vec![e("a"), e("b")]));
        s.panes[1].selected = ["a".to_string()].into();
        // Del in Lixeira opens Excluir permanentemente, not the move to the trash.
        ask_delete(&mut s, 1);
        assert!(matches!(&s.dialog, Some(Dialog::Purge { loc, items }) if items.len() == 1 && *loc == s.panes[1].loc));
        s.dialog = None;
        ask_empty_trash(&mut s, 1);
        assert!(matches!(&s.dialog, Some(Dialog::EmptyTrash { email }) if email == "a@b"));
        // Elsewhere neither applies.
        s.dialog = None;
        s.panes[1].go(drive(Space::MyDrive, &[]));
        ask_empty_trash(&mut s, 1);
        assert!(s.dialog.is_none());

        // On the computer's disks a folder's items, and a search's results there, go to the
        // Lixeira; on the network and in WSL (Windows' own) there's none: they are deleted for
        // good after asking.
        let found = |text: &str, at: PathBuf| Location::Found(Box::new(crate::finder::found(text, Some(at))));
        let fotos = crate::test_path("Fotos");
        let mut cases = vec![(Location::Local(fotos.clone()), "a.jpg".to_string(), false), (found("a", fotos.clone()), fotos.join("a.jpg").display().to_string(), false)];
        if cfg!(windows) {
            cases.extend([
                (Location::Local(r"\\nas\Fotos".into()), "a.jpg".to_string(), true),
                (found("a", r"\\wsl.localhost\Ubuntu\home".into()), r"\\wsl.localhost\Ubuntu\home\a.txt".to_string(), true),
            ]);
        }
        for (loc, id, purge) in cases {
            s.dialog = None;
            s.panes[0].go(loc);
            s.panes[0].set_entries(Ok(vec![e(&id)]));
            s.panes[0].selected = [id.clone()].into();
            ask_delete(&mut s, 0);
            assert_eq!(matches!(s.dialog, Some(Dialog::Purge { .. })), purge, "{id}");
            assert_eq!(matches!(s.dialog, Some(Dialog::Delete { .. })), !purge, "{id}");
        }
        // A shared folder or a distribution found by a search of its computer or of Linux is
        // neither deleted nor renamed.
        #[cfg(windows)]
        for (within, id) in [(r"\\nas", r"\\nas\Fotos"), (r"\\wsl.localhost", r"\\wsl.localhost\Ubuntu")] {
            s.dialog = None;
            s.panes[0].go(found("x", within.into()));
            s.panes[0].set_entries(Ok(vec![Entry { is_dir: true, ..e(id) }]));
            s.panes[0].selected = [id.to_string()].into();
            ask_delete(&mut s, 0);
            assert!(s.dialog.is_none() && s.status == share_stays(), "{id}");
            ask_rename(&mut s, 0, &mut Tx::default());
            assert!(s.renaming.is_none(), "{id}");
        }
    }

    /// The tree's menu works on the folder right-clicked, wherever the pane is, and leaves the
    /// pane where it is.
    #[test]
    fn the_tree_menu_works_where_the_folder_is() {
        let mut s = crate::init();
        s.cache = crate::cache::Cache::memory_only();
        s.settings.skip_recycle_bin = false;
        let local = |p: &str| Location::Local(crate::test_path(p));
        let here = local("A");
        s.panes[0].go(here.clone());
        let fotos = local("B/Fotos");
        let (parent, item) = parent_and_entry(&fotos).unwrap();
        assert_eq!(parent, local("B"));
        // Propriedades shows, and renames in, the folder's own place.
        properties_of(&mut s, 0, parent.clone(), vec![item.clone()]);
        assert!(matches!(&s.dialog, Some(Dialog::Properties(p)) if p.loc == parent));
        close_properties(&mut s);
        // Excluir and Nova pasta ask without moving the pane.
        ask_delete_item(&mut s, 0, parent.clone(), item.clone());
        assert!(matches!(&s.dialog, Some(Dialog::Delete { loc, .. } | Dialog::Purge { loc, .. }) if *loc == parent));
        assert_eq!(s.panes[0].loc, here);
        s.dialog = None;
        ask_new_folder_in(&mut s, 0, fotos.clone(), &mut Tx::default());
        assert!(matches!(&s.dialog, Some(Dialog::NewFolder { loc, .. }) if *loc == fotos));
        assert_eq!(s.panes[0].loc, here);
        s.dialog = None;
        // A pane in the folder being deleted goes up to the folder it was in.
        s.panes[1].go(local("B/Fotos/2024"));
        leave_deleted(&mut s, &parent, std::slice::from_ref(&item));
        assert_eq!(s.panes[1].loc, parent);
        assert_eq!(s.panes[0].loc, here);
        // Windows' folders for the user are special; their subfolders aren't.
        let documents = crate::test_path("Users/ana/Documents");
        s.places.user.push((documents.clone(), "Documentos".into()));
        assert!(s.places.is_special(&documents));
        assert!(!s.places.is_special(&documents.join("Notas")));
    }

    #[test]
    fn the_star_item_adds_unless_all_have_one() {
        let mut s = crate::init();
        s.panes[1].go(drive(Space::MyDrive, &[]));
        let e = |id: &str, starred| Entry { id: id.into(), name: id.into(), is_dir: false, size: None, modified: None, target: None, mime: None, md5: None, starred, drive_origin: None };
        s.panes[1].set_entries(Ok(vec![e("a", true), e("b", false)]));
        s.panes[1].selected = ["a".to_string()].into();
        assert!(!stars_to_add(&s, 1));
        s.panes[1].selected.insert("b".into());
        assert!(stars_to_add(&s, 1));
    }

    #[test]
    fn rename_selects_the_name_before_its_extension() {
        fn pick(name: &str, dir: bool) -> &str {
            &name[..stem_len(name, dir)]
        }
        assert_eq!(pick("Relatório.pdf", false), "Relatório");
        assert_eq!(pick("arquivo.tar.gz", false), "arquivo.tar");
        assert_eq!(pick(".bashrc", false), ".bashrc");
        assert_eq!(pick("Fotos 2.0", true), "Fotos 2.0");
        assert_eq!(pick("LEIAME", false), "LEIAME");
    }

    #[test]
    fn drive_names_are_not_held_to_windows_rules() {
        assert!(name_problem(&drive(Space::MyDrive, &[]), "Reunião: pauta?").is_none());
        assert!(name_problem(&Location::Local("C:\\".into()), "Reunião: pauta?").is_some());
        assert!(name_problem(&drive(Space::MyDrive, &[]), "  ").is_some());
    }

    #[test]
    fn only_real_folders_are_editable() {
        assert!(editable(&Location::Local("C:\\\\".into())));
        assert!(editable(&drive(Space::MyDrive, &[])));
        assert!(!editable(&drive(Space::SharedDrives, &[])));
        assert!(!editable(&Location::Mock(vec![])));
    }

    #[test]
    fn arrows_copy_the_selection_across_and_keep_the_clip() {
        let root = std::env::temp_dir().join(format!("openexplorer-across-{}", std::process::id()));
        let (a, b) = (root.join("a"), root.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("nota.txt"), "oi").unwrap();
        let mut s = crate::init();
        s.panes[0] = crate::model::Pane::new(Location::Local(a.clone()));
        s.panes[1] = crate::model::Pane::new(Location::Local(b.clone()));
        for p in &mut s.panes {
            p.load_now(&s.mock, s.settings.show_hidden);
        }
        s.clip = Some(Clip { mode: ClipMode::Cut, from: Location::Local(b.clone()), items: Vec::new(), picked_at: 0.0 });

        copy_across(&mut s, 1, 0);
        assert!(s.status.contains("Selecione"), "nothing selected on the right: {}", s.status);

        s.panes[0].selected.insert("nota.txt".into());
        copy_across(&mut s, 0, 1);
        let done = s.inbox.recv_timeout(std::time::Duration::from_secs(10)).expect("the copy answers");
        // Desfazer would send the copy to the Recycle Bin.
        let Msg::Undo(undo::Answer::Did { result: Ok(_), record: Some(record), .. }) = done else { panic!("the copy ends well, kept for Desfazer") };
        assert_eq!(record.steps, [Step::Recycle { path: b.join("nota.txt") }]);
        assert_eq!(record.what, "copiar 1 item");
        // Its row in the queue sized the file, filled up and is done.
        let [t] = s.transfers.as_slice() else { panic!("one transfer: {}", s.transfers.len()) };
        assert_eq!((t.op, &t.from, &t.to), (Op::Copy, &End::local(&a.join("nota.txt")), &End::local(&b)));
        let p = &t.progress;
        assert_eq!(p.stage(), crate::ops::Stage::Done);
        assert_eq!((p.bytes.load(Ordering::Relaxed), p.total.load(Ordering::Relaxed)), (2, 2));
        assert_eq!(std::fs::read_to_string(b.join("nota.txt")).unwrap(), "oi");
        assert!(a.join("nota.txt").exists(), "a copy leaves the original");
        assert!(matches!(&s.clip, Some(Clip { mode: ClipMode::Cut, .. })), "what Recortar picked up stays");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A drag moves only within one place: Google Drive folders one account sees both of, one
    /// server or cloud account. Between accounts that each see only their own, services or the
    /// computer, the originals stay.
    #[test]
    fn drags_move_only_within_one_place() {
        let mut s = crate::init();
        let server = |s: openexplorer_remote::Server| Location::Server { server: Box::new(s), path: vec!["Fotos".into()], find: None };
        let (mega_a, mega_b) = (server(openexplorer_remote::Server::mega("a@b")), server(openexplorer_remote::Server::mega("c@d")));
        let dropbox_a = server(openexplorer_remote::Server::dropbox("a@b"));
        let in_account = |email: &str, space: Space| Location::Drive { email: email.into(), space, path: vec![("x".into(), "x".into())] };
        let filmes = || Space::Shared { id: "0AA".into(), name: "Filmes".into() };
        let series = || Space::Shared { id: "0BB".into(), name: "Séries".into() };
        let (mine, theirs) = (in_account("a@b", Space::MyDrive), in_account("c@d", Space::MyDrive));

        assert!(moves_in_place(&s, &mine, &drive(Space::MyDrive, &["y"])));
        assert!(moves_in_place(&s, &mine, &in_account("a@b", filmes())), "My Drive and a shared drive of one account");
        assert!(!moves_in_place(&s, &mine, &theirs), "each account's own: carried across, a copy");
        // Both accounts in one shared drive: Google moves it, as an account whose role there
        // lets it move items (a viewer's doesn't), else it's a copy.
        use openexplorer_gdrive::DriveCapabilities as Role;
        let (viewer, contributor) = (Role::default(), Role { can_add_children: true, ..Role::default() });
        let manager = Role { can_add_children: true, can_trash_children: true };
        let (a_filmes, c_filmes) = (in_account("a@b", filmes()), in_account("c@d", filmes()));
        assert!(!moves_in_place(&s, &a_filmes, &c_filmes), "no role known: a copy");
        s.shared_drive_roles.insert("a@b".into(), [("0AA".to_string(), viewer.clone())].into());
        s.shared_drive_roles.insert("c@d".into(), [("0AA".to_string(), manager.clone())].into());
        assert_eq!(drive_acting(&s, &a_filmes, "a@b", &c_filmes, true).as_deref(), Some("c@d"), "a@b only views Filmes");
        s.shared_drive_roles.insert("a@b".into(), [("0AA".to_string(), manager.clone()), ("0BB".to_string(), manager.clone())].into());
        assert_eq!(drive_acting(&s, &a_filmes, "a@b", &c_filmes, true).as_deref(), Some("a@b"));
        // One account that may move items in the other's shared drive: that account moves them.
        assert_eq!(drive_acting(&s, &mine, "a@b", &in_account("c@d", series()), true).as_deref(), Some("a@b"));
        assert_eq!(drive_acting(&s, &in_account("c@d", series()), "c@d", &mine, true).as_deref(), Some("a@b"));
        assert_eq!(drive_acting(&s, &theirs, "c@d", &in_account("a@b", series()), true).as_deref(), None, "c@d isn't in Séries");
        // A copy needs less: to read where the items are, and to add where they go.
        s.shared_drive_roles.insert("a@b".into(), [("0AA".to_string(), viewer), ("0BB".to_string(), contributor)].into());
        assert_eq!(drive_acting(&s, &mine, "a@b", &in_account("c@d", series()), false).as_deref(), Some("a@b"), "a contributor adds");
        assert_eq!(drive_acting(&s, &mine, "a@b", &in_account("c@d", series()), true), None, "but takes nothing out");
        assert_eq!(drive_acting(&s, &c_filmes, "c@d", &mine, false).as_deref(), Some("a@b"), "a viewer reads");
        assert_eq!(drive_acting(&s, &mine, "a@b", &c_filmes, false), None, "a viewer adds nothing, and c@d can't read My Drive");
        assert_eq!(drive_acting(&s, &theirs, "c@d", &a_filmes, false).as_deref(), Some("c@d"), "c@d, a manager there, adds it");
        s.shared_drive_roles.insert("a@b".into(), [("0AA".to_string(), manager.clone()), ("0BB".to_string(), manager)].into());
        assert!(moves_in_place(&s, &a_filmes, &in_account("c@d", series())), "a@b may move in both shared drives");
        let novelas = Space::Shared { id: "0CC".into(), name: "Novelas".into() };
        assert!(!moves_in_place(&s, &in_account("c@d", novelas), &mine), "a@b isn't in Novelas");

        // Search results move too: Drive tells each item's folder as it moves. A view doesn't.
        let found = Location::Drive {
            email: "a@b".into(),
            space: Space::Search(Box::new(crate::model::Search { text: "nota".into(), within: openexplorer_gdrive::search::Within::Everything, place: all_of_drive() })),
            path: Vec::new(),
        };
        assert!(moves_in_place(&s, &found, &mine) && cuttable(&found) && !editable(&found));
        assert!(cuttable(&Location::DriveSearch(Box::new(crate::model::DriveSearch { text: "nota".into() }))));
        assert!(!cuttable(&Location::drive("a@b", Space::Starred)), "Starred lists, it holds nothing");
        assert!(cuttable(&mine));

        assert!(moves_in_place(&s, &mega_a, &server(openexplorer_remote::Server::mega("a@b"))));
        assert!(!moves_in_place(&s, &mega_a, &mega_b), "another MEGA account");
        assert!(!moves_in_place(&s, &mega_a, &dropbox_a), "another service");
        assert!(!moves_in_place(&s, &mine, &mega_a));
        assert!(!moves_in_place(&s, &mega_a, &mine));
        assert!(!moves_in_place(&s, &mine, &Location::Local("C:\\".into())));
        assert!(!moves_in_place(&s, &mega_a, &Location::Local("C:\\".into())));
    }

    /// Sending from the computer into a Drive or server folder a file a row is still taking
    /// there queues nothing new, and the status line says it was left out. Every source here
    /// is left out, so no job starts and no account is opened.
    #[test]
    fn a_second_send_into_a_folder_leaves_out_what_is_on_its_way() {
        let mut s = crate::init();
        s.cache = crate::cache::Cache::memory_only();
        let file = crate::test_path("Episódio 01.mkv");
        let folder = drive(Space::MyDrive, &["f1"]);
        let mega = Location::Server { server: Box::new(openexplorer_remote::Server::mega("a@b")), path: vec!["Fotos".into()], find: None };
        for (to, dest) in [(folder.clone(), End::drive(&folder, None)), (mega.clone(), crate::servers::end(&mega, None))] {
            s.transfers.clear();
            std::mem::forget(transfers::queue(&mut s.transfers, None, Op::Move, [(End::local(&file), dest)]));
            s.status.clear();
            if matches!(to, Location::Drive { .. }) {
                upload(&mut s, vec![file.clone()], &to, false, vec![]);
            } else {
                crate::servers::upload(&mut s, vec![file.clone()], &to, false, vec![]);
            }
            assert_eq!(s.transfers.len(), 1, "{to:?}");
            assert_eq!(s.status, "1 item já está a caminho desta pasta e ficou de fora.", "{to:?}");
        }
    }

    /// An upload into a Drive folder checks names against the pane's list, unless another send
    /// into that folder is under way (running, even cancelled): the pane lacks what it put
    /// there, so the job lists the folder itself.
    #[test]
    fn an_upload_lists_the_drive_folder_while_another_send_goes_there() {
        let mut s = crate::init();
        s.cache = crate::cache::Cache::memory_only();
        let to = drive(Space::MyDrive, &["f1"]);
        let dest = End::drive(&to, None);
        s.panes[1].go(to.clone());
        let e = Entry { id: "e1".into(), name: "Episódio 01.mkv".into(), is_dir: false, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
        s.panes[1].set_entries(Ok(vec![e]));
        let listed = |s: &State| known_listing(s, &to, &dest).map(|l| l.len());
        assert_eq!(listed(&s), Some(1));
        let elsewhere = transfers::queue(&mut s.transfers, None, Op::Upload, [(End::local(&crate::test_path("Episódio 03.mkv")), End::drive(&drive(Space::MyDrive, &["f2"]), None))]);
        assert_eq!(listed(&s), Some(1), "a send into another folder doesn't count");
        drop(elsewhere);
        s.transfers.clear();

        let other = transfers::queue(&mut s.transfers, None, Op::Upload, [(End::local(&crate::test_path("Episódio 02.mkv")), dest.clone())]);
        assert_eq!(listed(&s), None, "waiting");
        s.transfers[0].progress.begin();
        s.transfers[0].progress.cancel();
        assert_eq!(listed(&s), None, "cancelled while running, it may still arrive");
        drop(other);
        assert_eq!(listed(&s), Some(1), "over");
    }

    /// Jobs into one folder go one after another, in their order, whatever order their threads
    /// start in; one dropped without running lets the next go.
    #[test]
    fn jobs_into_one_folder_take_turns() {
        let log = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut turns = Turn::queue(4).into_iter();
        let (first, second, third, fourth) = (turns.next().unwrap(), turns.next().unwrap(), turns.next().unwrap(), turns.next().unwrap());
        let job = |turn: Turn, n: usize| {
            let log = log.clone();
            std::thread::spawn(move || {
                turn.wait();
                log.lock().unwrap().push(n);
                std::thread::sleep(std::time::Duration::from_millis(20));
            })
        };
        let last = job(fourth, 4);
        let later = job(second, 2);
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(log.lock().unwrap().is_empty(), "waiting for the first");
        let early = job(first, 1);
        drop(third);
        for t in [last, later, early] {
            t.join().unwrap();
        }
        assert_eq!(*log.lock().unwrap(), [1, 2, 4]);
    }

    #[test]
    fn a_drag_across_moves_the_selection_and_keeps_the_clip() {
        let root = std::env::temp_dir().join(format!("openexplorer-move-across-{}", std::process::id()));
        let (a, b) = (root.join("a"), root.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("nota.txt"), "oi").unwrap();
        let mut s = crate::init();
        s.panes[0] = crate::model::Pane::new(Location::Local(a.clone()));
        s.panes[1] = crate::model::Pane::new(Location::Local(b.clone()));
        for p in &mut s.panes {
            p.load_now(&s.mock, s.settings.show_hidden);
        }
        s.clip = Some(Clip { mode: ClipMode::Copy, from: Location::Local(b.clone()), items: Vec::new(), picked_at: 0.0 });

        s.panes[0].selected.insert("nota.txt".into());
        move_across(&mut s, 0, 1);
        let done = s.inbox.recv_timeout(std::time::Duration::from_secs(10)).expect("the move answers");
        let Msg::Undo(undo::Answer::Did { result: Ok(_), record: Some(record), .. }) = done else { panic!("the move ends well, kept for Desfazer") };
        assert_eq!(record.what, "mover 1 item");
        let [t] = s.transfers.as_slice() else { panic!("one transfer: {}", s.transfers.len()) };
        assert_eq!((t.op, &t.from, &t.to), (Op::Move, &End::local(&a.join("nota.txt")), &End::local(&b)));
        assert_eq!(std::fs::read_to_string(b.join("nota.txt")).unwrap(), "oi");
        assert!(!a.join("nota.txt").exists(), "a move takes the original");
        assert!(matches!(&s.clip, Some(Clip { mode: ClipMode::Copy, .. })), "what Copiar picked up stays");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A search of the newest words, brought back with ↑, starts ↑ again: words typed after it
    /// don't take the newest entry's place, and ↑ brings it back.
    #[test]
    fn a_search_starts_the_history_again() {
        let mut s = crate::init();
        s.cache = crate::cache::Cache::memory_only();
        s.panes[0].go(drive(Space::MyDrive, &["f1"]));
        s.history.add_search("dois");
        s.history.add_search("três");
        s.search[0] = TextEdit::new("x");
        let up = rune::KeyEvent { key: rune::Key::Up, mods: Default::default() };
        assert!(crate::history::search_key(&mut s, 0, &up));
        assert_eq!(s.search[0].text, "três");
        search(&mut s, 0);
        s.search[0].insert(" abc");
        assert!(crate::history::search_key(&mut s, 0, &up));
        assert_eq!(s.search[0].text, "três", "↑ after a search: the newest words");
    }

    #[test]
    fn search_scopes_and_multi_account_search_operations() {
        use crate::model::{DriveOrigin, DriveSearch, DriveSearchScope};
        use openexplorer_gdrive::search::Within;
        use openexplorer_gdrive::store::StoredAccount;

        let mut s = crate::init();
        s.cache = crate::cache::Cache::memory_only();
        s.accounts = vec![
            StoredAccount { email: "a@b".into(), name: "A".into(), client_id: String::new() },
            StoredAccount { email: "c@d".into(), name: "C".into(), client_id: String::new() },
        ];
        s.panes[0].go(drive(Space::MyDrive, &[("f1")]));
        s.search[0] = TextEdit::new("serie");

        // Default scope searches only within current folder.
        search(&mut s, 0);
        assert!(matches!(
            &s.panes[0].loc,
            Location::Drive { email, space: Space::Search(q), path }
                if email == "a@b" && path.is_empty() && q.text == "serie" && matches!(&q.within, Within::Folder { id, .. } if id == "f1")
        ));

        // Switching scope to Account searches whole current account (`Within::Everything`).
        set_search_scope(&mut s, 0, DriveSearchScope::Account, &mut Tx::default());
        assert!(matches!(
            &s.panes[0].loc,
            Location::Drive { email, space: Space::Search(q), path }
                if email == "a@b" && path.is_empty() && q.text == "serie" && q.within == Within::Everything
        ));

        // Switching scope to AllAccounts navigates to Location::DriveSearch.
        set_search_scope(&mut s, 0, DriveSearchScope::AllAccounts, &mut Tx::default());
        assert_eq!(s.panes[0].loc, Location::DriveSearch(Box::new(DriveSearch { text: "serie".into() })));
        assert!(!editable(&s.panes[0].loc));
        assert!(items_editable(&s.panes[0].loc));
        assert!(shows_results(&s.panes[0].loc));

        // Narrowing from AllAccounts to one account switches to that account's general search.
        search_in_account(&mut s, 0, "c@d".into(), &mut Tx::default());
        assert!(matches!(
            &s.panes[0].loc,
            Location::Drive { email, space: Space::Search(q), .. }
                if email == "c@d" && q.text == "serie" && q.within == Within::Everything
        ));

        // Multi-account item origin, account grouping, and paste compatibility.
        let global = Location::DriveSearch(Box::new(DriveSearch { text: "serie".into() }));
        let item_a = Entry {
            id: "id1".into(),
            name: "ep1.mkv".into(),
            is_dir: false,
            size: Some(10),
            modified: None,
            target: None,
            mime: None,
            md5: None,
            starred: false,
            drive_origin: Some(Box::new(DriveOrigin {
                email: "a@b".into(),
                shared_drive: Some(("0AA".into(), "Séries".into())),
                owned_by_me: false,
                label: "a@b · Séries".into(),
            })),
        };
        let item_c = Entry {
            id: "id2".into(),
            name: "ep2.mkv".into(),
            is_dir: false,
            size: Some(10),
            modified: None,
            target: None,
            mime: None,
            md5: None,
            starred: false,
            drive_origin: Some(Box::new(DriveOrigin {
                email: "c@d".into(),
                shared_drive: None,
                owned_by_me: true,
                label: "c@d · Meu Drive".into(),
            })),
        };
        assert_eq!(item_account(&global, &item_a), Some("a@b"));
        assert_eq!(item_account(&global, &item_c), Some("c@d"));
        let groups = group_by_account(&global, vec![item_a.clone(), item_c.clone()]);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].0, "a@b");
        assert_eq!(groups[1].0, "c@d");

        let clip_a = Clip { mode: ClipMode::Copy, from: global.clone(), items: vec![item_a], picked_at: 0.0 };
        assert!(clip_fits(&clip_a, &Location::Local("C:\\".into())));
        assert!(clip_fits(&clip_a, &Location::drive("a@b", Space::MyDrive)));
        // Another account's folder takes it too: Google copies on its side when one account
        // sees both, else the app carries the files across.
        assert!(clip_fits(&clip_a, &Location::drive("c@d", Space::MyDrive)));
        assert!(!clip_fits(&clip_a, &Location::drive("c@d", Space::Trash)));
    }

    /// Enter on an emptied field over Drive's results goes back to where the searching started,
    /// past every search and scope change made from there, which Avançar brings back. A folder
    /// stays put; a folder opened from the results goes back to them first. With nothing behind
    /// the results, the account's My Drive or the shared drive searched, or Este Computador with
    /// no account left.
    #[test]
    fn an_emptied_field_leaves_drive_results() {
        use crate::model::{DriveSearch, DriveSearchScope};
        use openexplorer_gdrive::search::Within;
        use openexplorer_gdrive::store::StoredAccount;

        let mut s = crate::init();
        s.cache = crate::cache::Cache::memory_only();
        s.accounts = vec![
            StoredAccount { email: "a@b".into(), name: "A".into(), client_id: String::new() },
            StoredAccount { email: "c@d".into(), name: "C".into(), client_id: String::new() },
        ];
        let run = |s: &mut State, words: &str| {
            s.search[0] = TextEdit::new(words);
            search(s, 0);
        };
        let folder = drive(Space::MyDrive, &["f1"]);
        s.panes[0].go(folder.clone());
        run(&mut s, "  ");
        assert_eq!(s.panes[0].loc, folder);
        assert!(s.panes[0].back.is_empty());
        // One search, then the field emptied.
        run(&mut s, "a");
        assert!(s.panes[0].loc.is_drive_search());
        run(&mut s, "");
        assert_eq!(s.panes[0].loc, folder);
        // Two searches and a scope change: back to the folder, not to the earlier results.
        run(&mut s, "a");
        let first = s.panes[0].loc.clone();
        run(&mut s, "b");
        let second = s.panes[0].loc.clone();
        set_search_scope(&mut s, 0, DriveSearchScope::AllAccounts, &mut Tx::default());
        let all = s.panes[0].loc.clone();
        assert_eq!(all, Location::DriveSearch(Box::new(DriveSearch { text: "b".into() })));
        run(&mut s, " ");
        assert_eq!(s.panes[0].loc, folder);
        assert!(s.panes[0].back.is_empty());
        for next in [&first, &second, &all] {
            crate::go_forward(&mut s, 0);
            assert_eq!(&s.panes[0].loc, next);
        }
        // From a folder opened among the results, two deep, a step out as Explorer goes: back to
        // the results, their words in the field again, the folders in Avançar; then the folder.
        let Location::Drive { email, space, .. } = first else { unreachable!() };
        let inside = Location::Drive { email: email.clone(), space: space.clone(), path: vec![("f9".into(), "Nove".into())] };
        let deeper = Location::Drive { email, space, path: vec![("f9".into(), "Nove".into()), ("f10".into(), "Dez".into())] };
        crate::navigate(&mut s, 0, inside.clone());
        crate::navigate(&mut s, 0, deeper.clone());
        assert!(deeper.in_drive_search() && !deeper.is_drive_search());
        run(&mut s, "");
        assert_eq!((s.panes[0].loc.clone(), s.search[0].text.as_str()), (all.clone(), "b"));
        assert_eq!(s.panes[0].forward, vec![deeper.clone(), inside.clone()]);
        run(&mut s, "");
        assert_eq!(s.panes[0].loc, folder);
        // A tab that opened on such a folder: the results of the search it came from.
        s.panes[0].back.clear();
        s.panes[0].forward.clear();
        s.panes[0].go(inside.clone());
        clear_search(&mut s, 0);
        let Location::Drive { space: Space::Search(q), path, .. } = s.panes[0].loc.clone() else { panic!("results") };
        assert!(path.is_empty() && q.text == "a" && s.search[0].text == "a");
        assert_eq!(s.panes[0].forward, vec![inside]);
        // A tab that opened on the results has nothing behind them.
        let results = |within: Within, place: &str| Location::Drive {
            email: "a@b".into(),
            space: Space::Search(Box::new(crate::model::Search { text: "x".into(), within, place: place.into() })),
            path: Vec::new(),
        };
        for (from, to) in [
            (results(Within::Folder { id: "f1".into(), shared_drive: None }, "f1"), Location::drive("a@b", Space::MyDrive)),
            (results(Within::SharedDrive("0AA".into()), "Equipe"), Location::drive("a@b", Space::Shared { id: "0AA".into(), name: "Equipe".into() })),
            (Location::DriveSearch(Box::new(DriveSearch { text: "x".into() })), Location::drive("a@b", Space::MyDrive)),
        ] {
            s.panes[0].back.clear();
            s.panes[0].forward.clear();
            s.panes[0].go(from.clone());
            run(&mut s, "");
            assert_eq!(s.panes[0].loc, to);
            assert_eq!(s.panes[0].forward, vec![from]);
        }
        // Only results behind: past all of them to My Drive, not to the earlier ones.
        let earlier = results(Within::MyDrive, "Meu Drive");
        let later = results(Within::Everything, "todo o Drive");
        s.panes[0].back = vec![earlier.clone()];
        s.panes[0].forward.clear();
        s.panes[0].go(later.clone());
        run(&mut s, "");
        assert_eq!(s.panes[0].loc, Location::drive("a@b", Space::MyDrive));
        assert!(s.panes[0].back.is_empty());
        assert_eq!(s.panes[0].forward, vec![later, earlier]);
        // Every account's results with no account left: Este Computador.
        let accounts = std::mem::take(&mut s.accounts);
        s.panes[0].back.clear();
        s.panes[0].go(Location::DriveSearch(Box::new(DriveSearch { text: "x".into() })));
        run(&mut s, "");
        assert_eq!(s.panes[0].loc, Location::Computer);
        s.accounts = accounts;
        // The × in the field: emptied, and out of the results as with Enter.
        s.panes[0].back.clear();
        s.panes[0].go(folder.clone());
        run(&mut s, "a");
        clear_search(&mut s, 0);
        assert_eq!(s.panes[0].loc, folder);
        assert!(s.search[0].text.is_empty());
    }

    fn clean_test_state() -> State {
        let mut s = crate::init();
        s.cache = crate::cache::Cache::memory_only();
        s.bookmarks = crate::tree_bookmarks::TreeBookmarks::default();
        s.missing_bookmarks.clear();
        s
    }

    fn file_entry(name: &str) -> Entry {
        Entry {
            id: name.to_string(),
            name: name.to_string(),
            is_dir: false,
            size: Some(12),
            modified: None,
            target: None,
            mime: Some("text/plain".into()),
            md5: None,
            starred: false,
            drive_origin: None,
        }
    }

    fn dir_entry(name: &str) -> Entry {
        Entry {
            id: name.to_string(),
            name: name.to_string(),
            is_dir: true,
            size: None,
            modified: None,
            target: None,
            mime: None,
            md5: None,
            starred: false,
            drive_origin: None,
        }
    }

    #[test]
    fn in_any_trash_covers_drive_mega_and_onedrive_bins() {
        use openexplorer_remote::{Protocol, Server};

        assert!(in_any_trash(&Location::drive("a@b", Space::Trash)));
        assert!(in_any_trash(&Location::Drive {
            email: "a@b".into(),
            space: Space::Trash,
            path: vec![("id1".into(), "Sub".into())],
        }));
        assert!(!in_any_trash(&Location::drive("a@b", Space::MyDrive)));
        assert!(!in_any_trash(&Location::Local(PathBuf::from("."))));

        let mega_sv = Server {
            id: "m1".into(),
            name: "MEGA".into(),
            protocol: Protocol::Mega,
            brand: None,
            host: String::new(),
            port: 0,
            user: "u@e".into(),
            root: "/".into(),
            key: None,
            host_key: None,
            cert: None,
            implicit: false,
            connections: 0,
            base_id: String::new(),
            base_path: Vec::new(),
            base: None,
        };
        assert!(in_any_trash(&crate::servers::folder(
            &mega_sv,
            vec!["Rubbish Bin".into()]
        )));
        assert!(!in_any_trash(&crate::servers::folder(
            &mega_sv,
            vec!["Cloud Drive".into()]
        )));
    }

    #[test]
    fn new_file_guards_validation_and_local_creation() {
        let dir = TempDirGuard::new("actions-newfile").unwrap();
        std::fs::write(dir.path().join("existing.txt"), b"hi").unwrap();

        assert!(!editable(&Location::Mock(vec![])));
        assert!(!can_new_file(&Location::Mock(vec![])));
        assert!(!can_new_file(&Location::Computer));
        assert!(!can_new_file(&Location::drive("a@b", Space::Trash)));
        assert!(!can_new_file(&Location::drive("a@b", Space::SharedWithMe)));
        assert!(can_new_file(&Location::Local(dir.path().to_path_buf())));
        assert!(can_new_file(&Location::drive("a@b", Space::MyDrive)));

        let mut s = clean_test_state();
        let loc = Location::Local(dir.path().to_path_buf());
        s.panes[0].go(loc.clone());
        s.panes[0].entries = vec![file_entry("existing.txt")];

        // Validation refuses empty and invalid names.
        assert!(new_file_problem(&s, 0, &loc, "   ").is_some());
        assert!(new_file_problem(&s, 0, &loc, "bad/name.txt").is_some());
        assert!(new_file_problem(&s, 0, &loc, "..").is_some());

        // Live collision hint shows when pane is at `loc`, not when pane is elsewhere.
        let expected_clash = tr!("actions.already_exists_name", name = "existing.txt");
        assert_eq!(
            new_file_problem(&s, 0, &loc, "existing.txt"),
            Some(expected_clash)
        );
        s.panes[0].go(Location::Computer);
        assert_eq!(new_file_problem(&s, 0, &loc, "existing.txt"), None);
        s.panes[0].go(loc.clone());

        // Creating a new local file succeeds atomically and leaves a 0-byte file.
        let mut tx = Tx::default();
        ask_new_file(&mut s, 0, &mut tx);
        assert!(matches!(s.dialog, Some(Dialog::NewFile { pane: 0, .. })));
        s.name_edit = TextEdit::new("notes.txt");
        submit_name(&mut s);
        assert!(s.dialog.is_none());
        assert!(dir.path().join("notes.txt").is_file());
        assert_eq!(std::fs::metadata(dir.path().join("notes.txt")).unwrap().len(), 0);

        // Submitting an existing name keeps dialog open with error and does not overwrite.
        std::fs::write(dir.path().join("existing.txt"), b"keep").unwrap();
        ask_new_file(&mut s, 0, &mut tx);
        s.name_edit = TextEdit::new("existing.txt");
        submit_name(&mut s);
        assert!(matches!(
            s.dialog,
            Some(Dialog::NewFile { error: Some(_), .. })
        ));
        assert_eq!(std::fs::read(dir.path().join("existing.txt")).unwrap(), b"keep");
    }

    #[test]
    fn bookmarks_pin_recent_and_missing_target_behavior() {
        let dir = TempDirGuard::new("actions-bookmarks").unwrap();
        let pinned_dir = dir.path().join("Docs");
        let missing_dir = dir.path().join("GoneDir");
        let existing_file = dir.path().join("readme.txt");
        std::fs::create_dir_all(&pinned_dir).unwrap();
        std::fs::create_dir_all(&missing_dir).unwrap();
        std::fs::write(&existing_file, b"ok").unwrap();

        let mut s = clean_test_state();
        let mut tx = Tx::default();

        // Trash, Search, Computer, empty Local, network::is_server, empty SharedWithMe, Starred, and Server find cannot be pinned; Mock is allowed.
        assert!(!can_pin_location(&Location::drive("a@b", Space::Trash)));
        assert!(!can_pin_location(&Location::Computer));
        assert!(!can_pin_location(&Location::Local(PathBuf::new())));
        assert!(!can_pin_location(&Location::Local(PathBuf::from("\\\\server"))));
        assert!(!can_pin_location(&Location::drive("a@b", Space::SharedWithMe)));
        assert!(can_pin_location(&Location::Drive {
            email: "a@b".into(),
            space: Space::SharedWithMe,
            path: vec![("f1".into(), "SharedFolder".into())],
        }));
        assert!(!can_pin_location(&Location::drive("a@b", Space::Starred)));
        assert!(!can_pin_location(&Location::Drive {
            email: "a@b".into(),
            space: Space::Starred,
            path: vec![("f1".into(), "StarredFolder".into())],
        }));
        let srv = openexplorer_remote::Server {
            id: "s1".into(),
            name: "NAS".into(),
            protocol: openexplorer_remote::Protocol::Sftp,
            brand: None,
            host: "127.0.0.1".into(),
            port: 22,
            user: "u".into(),
            root: "/".into(),
            key: None,
            host_key: None,
            cert: None,
            implicit: false,
            connections: 0,
            base_id: String::new(),
            base_path: Vec::new(),
            base: None,
        };
        assert!(can_pin_location(&Location::Server {
            server: Box::new(srv.clone()),
            path: vec!["Docs".into()],
            find: None,
        }));
        assert!(!can_pin_location(&Location::Server {
            server: Box::new(srv),
            path: vec!["Docs".into()],
            find: Some("q".into()),
        }));
        assert!(can_pin_location(&Location::Mock(vec!["Folder".into()])));

        let pin_loc = Location::Local(pinned_dir.clone());
        assert!(can_pin_location(&pin_loc));
        pin_folder(&mut s, &pin_loc);
        assert!(is_location_pinned(&s, &pin_loc));
        assert_eq!(s.bookmarks.pinned.len(), 1);
        let pin_id = s.bookmarks.pinned[0].id.clone();

        // Duplicate pin does not add a second entry.
        pin_folder(&mut s, &pin_loc);
        assert_eq!(s.bookmarks.pinned.len(), 1);

        // Missing pinned folder marks missing_bookmarks instead of panicking or navigating.
        let missing_loc = Location::Local(missing_dir.clone());
        pin_folder(&mut s, &missing_loc);
        let missing_pin_id = s.bookmarks.pinned[1].id.clone();
        std::fs::remove_dir_all(&missing_dir).unwrap();
        let prev_ver = s.tree.version;
        open_pinned(&mut s, 0, &missing_pin_id, &mut tx);
        assert!(s.missing_bookmarks.contains(&missing_pin_id));
        assert!(s.tree.version > prev_ver);
        assert_ne!(s.panes[0].loc, missing_loc);

        // Valid pinned folder navigates pane and clears missing marker.
        open_pinned(&mut s, 0, &pin_id, &mut tx);
        assert_eq!(s.panes[0].loc, pin_loc);
        assert!(!s.missing_bookmarks.contains(&pin_id));

        // Unpin removes bookmark and missing flag.
        unpin_location(&mut s, &missing_loc);
        assert!(!s.missing_bookmarks.contains(&missing_pin_id));
        unpin_folder(&mut s, &pin_id);
        assert!(s.bookmarks.pinned.is_empty());

        // Recent ignores directories and items in Trash.
        let local_root = Location::Local(dir.path().to_path_buf());
        record_recent_entry(&mut s, &local_root, &dir_entry("Docs"));
        assert!(s.bookmarks.recent.is_empty());
        record_recent_entry(
            &mut s,
            &Location::drive("a@b", Space::Trash),
            &file_entry("trashed.txt"),
        );
        assert!(s.bookmarks.recent.is_empty());

        // Recording an existing file works; missing recent file marks missing_bookmarks.
        record_recent_entry(&mut s, &local_root, &file_entry("readme.txt"));
        assert_eq!(s.bookmarks.recent.len(), 1);
        let rec_id = s.bookmarks.recent[0].id.clone();
        std::fs::remove_file(&existing_file).unwrap();
        open_recent(&mut s, 0, &rec_id, &mut tx);
        assert!(s.missing_bookmarks.contains(&rec_id));

        remove_recent_file(&mut s, &rec_id);
        assert!(s.bookmarks.recent.is_empty());
        assert!(!s.missing_bookmarks.contains(&rec_id));

        record_recent_entry(&mut s, &local_root, &file_entry("readme.txt"));
        clear_recent_files(&mut s);
        assert!(s.bookmarks.recent.is_empty());
    }

    #[test]
    fn archive_guards_local_only_and_open_context_menu() {
        let local = Location::Local(crate::test_path("tmp"));
        let drive = Location::drive("a@b", Space::MyDrive);
        let trash = Location::drive("a@b", Space::Trash);

        assert!(can_extract_selected(&local, &[file_entry("a.zip")]));
        assert!(can_extract_selected(&local, &[file_entry("a.tar.gz")]));
        assert!(can_extract_selected(&local, &[file_entry("a.rar")]));
        assert!(can_extract_selected(&local, &[file_entry("a.7z")]));
        assert!(!can_extract_selected(&drive, &[file_entry("a.zip")]));
        assert!(!can_extract_selected(&local, &[file_entry("a.txt")]));
        assert!(!can_extract_selected(&local, &[dir_entry("folder")]));
        assert!(!can_extract_selected(
            &local,
            &[file_entry("a.zip"), file_entry("b.zip")]
        ));
        assert!(!can_extract_selected(&trash, &[file_entry("a.zip")]));

        assert_eq!(why_not_extract(&local, &[file_entry("a.rar")]), None);
        assert_eq!(
            why_not_extract(&local, &[file_entry("a.txt")]),
            Some(t!("archive.not_an_archive").into())
        );
        assert!(why_not_extract(&drive, &[file_entry("a.zip")]).is_some());

        assert!(can_compress_selected(&local, &[file_entry("a.txt")]));
        assert!(!can_compress_selected(&drive, &[file_entry("a.txt")]));
        assert!(!can_compress_selected(&local, &[]));
        assert!(!can_compress_selected(&trash, &[file_entry("a.txt")]));
        assert!(!can_compress_selected(
            &Location::Mock(vec![]),
            &[file_entry("a.txt")]
        ));

        assert_eq!(archive_zip_name(&local, &[file_entry("notes.txt")]), "notes.zip");
        assert_eq!(archive_zip_name(&local, &[dir_entry("Photos")]), "Photos.zip");
        assert_eq!(
            archive_zip_name(&local, &[file_entry("a.txt"), file_entry("b.txt")]),
            "tmp.zip"
        );

        let dir = TempDirGuard::new("actions-ctx-menu").unwrap();
        let file = dir.path().join("pack.zip");
        std::fs::write(&file, b"").unwrap();
        let mut s = clean_test_state();
        s.settings.archive_extractor = crate::settings::ArchiveExtractor::Custom;
        s.settings.custom_extractor_path = dir.path().join("missing.exe").display().to_string();
        s.panes[0].go(Location::Local(dir.path().to_path_buf()));
        s.panes[0].entries = vec![file_entry("pack.zip")];
        s.panes[0].selected.insert("pack.zip".into());
        open_context_menu(&mut s, 0, rune::PointerPress { x: 10.0, y: 20.0 });
        assert_eq!(
            s.menu_extract_disabled_reason.as_deref(),
            Some(t!("archive.custom_extractor_missing"))
        );
        close_context_menu(&mut s);
        assert!(s.menu.is_none());
        assert!(s.menu_extract_disabled_reason.is_none());
    }

    #[test]
    fn copy_path_duplicate_terminal_reveal_and_selection_actions() {
        let dir = TempDirGuard::new("actions-r3").unwrap();
        let sub = dir.path().join("Sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(dir.path().join("a.txt"), b"alpha").unwrap();

        let mut s = clean_test_state();
        let mut tx = Tx::default();
        let loc = Location::Local(dir.path().to_path_buf());
        s.panes[0].go(loc.clone());
        s.panes[0].entries = vec![file_entry("a.txt"), dir_entry("Sub")];

        // CopyPath with 0 selection copies current folder path.
        copy_path(&mut s, 0, &mut tx);
        assert_eq!(s.last_copied.as_deref(), Some(dir.path().to_string_lossy().as_ref()));

        // SelectAll + CopyPath copies every item path joined by newline.
        select_all(&mut s, 0);
        assert_eq!(s.panes[0].selected.len(), 2);
        copy_path(&mut s, 0, &mut tx);
        let copied = s.last_copied.clone().unwrap();
        assert!(copied.contains(&dir.path().join("a.txt").to_string_lossy().to_string()));
        assert!(copied.contains(&sub.to_string_lossy().to_string()));

        // InvertSelection flips partial selection accurately.
        s.panes[0].selected.clear();
        s.panes[0].selected.insert("a.txt".into());
        invert_selection(&mut s, 0);
        assert!(!s.panes[0].selected.contains("a.txt"));
        assert!(s.panes[0].selected.contains("Sub"));

        // Duplicate preserves `s.clip` (does not overwrite clipboard state).
        let sentinel_clip = Clip {
            mode: ClipMode::Cut,
            from: Location::drive("a@b", Space::MyDrive),
            items: vec![file_entry("keep_me.txt")],
            picked_at: 1.0,
        };
        s.clip = Some(sentinel_clip);
        s.panes[0].selected.clear();
        s.panes[0].selected.insert("a.txt".into());
        duplicate(&mut s, 0);
        assert!(
            matches!(&s.clip, Some(c) if c.mode == ClipMode::Cut && c.items[0].name == "keep_me.txt"),
            "Ctrl+D duplicate must never modify s.clip"
        );

        // Terminal & Reveal refuse non-local locations with clear messages.
        s.panes[0].go(Location::drive("a@b", Space::MyDrive));
        open_in_terminal(&mut s, 0);
        assert_eq!(s.status, t!("actions.terminal_local_only"));
        reveal_in_os(&mut s, 0);
        assert_eq!(s.status, t!("actions.reveal_local_only"));

        // Terminal & Reveal also refuse network::is_server paths.
        s.panes[0].go(Location::Local(PathBuf::from("\\\\nas")));
        open_in_terminal(&mut s, 0);
        assert_eq!(s.status, t!("actions.terminal_local_only"));
        reveal_in_os(&mut s, 0);
        assert_eq!(s.status, t!("actions.reveal_local_only"));

        // CopyPath on empty Computer reports nothing_to_copy_path instead of copying "This PC".
        s.last_copied = None;
        s.panes[0].go(Location::Computer);
        copy_path(&mut s, 0, &mut tx);
        assert_eq!(s.last_copied, None);
        assert_eq!(s.status, t!("actions.nothing_to_copy_path"));
    }

    #[test]
    fn next_copy_name_case_variant_and_local_unique_archive_resolution() {
        // Case-insensitive next_copy_name detects existing uppercase numbered collisions.
        let mut taken = std::collections::HashSet::new();
        let copy1 = tr!("actions.copy_of_name", name = "a.txt");
        taken.insert(copy1.to_lowercase());
        let numbered2 = copy1.replace(".txt", " (2).txt").to_lowercase();
        taken.insert(numbered2);
        let picked = next_copy_name("a.txt", false, true, &taken);
        assert!(picked.ends_with(" (3).txt"), "expected (3) avoiding case-variant (2), got {picked:?}");

        // Local compress_to_zip_local + extract_cli with unique destination folder.
        let dir = TempDirGuard::new("actions-unique-archive").unwrap();
        let src_file = dir.path().join("hello.txt");
        std::fs::write(&src_file, b"hi").unwrap();
        let zip_path = dir.path().join("pack.zip");
        crate::archive::compress_to_zip_local(&[src_file], &zip_path).unwrap();
        assert!(zip_path.is_file());

        std::fs::create_dir_all(dir.path().join("pack")).unwrap();
        let made_dir = crate::ops::unique_in(dir.path(), "pack");
        assert_ne!(made_dir, dir.path().join("pack"));
        let mut settings = crate::settings::Settings::default();
        settings.archive_extractor = crate::settings::ArchiveExtractor::System;
        crate::archive::extract_cli(&zip_path, dir.path(), Some("pack"), &settings).unwrap();
        assert!(made_dir.is_dir());
        assert_eq!(std::fs::read(made_dir.join("hello.txt")).unwrap(), b"hi");

        let unique_zip = crate::ops::unique_in(dir.path(), "pack.zip");
        assert_ne!(unique_zip, zip_path);
        crate::archive::compress_to_zip_local(&[made_dir.join("hello.txt")], &unique_zip).unwrap();
        assert!(unique_zip.is_file());
    }
}
