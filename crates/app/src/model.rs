//! What the panes show: a folder listing on the local disk, in a simulated drive kept in memory,
//! or in a connected Google Drive account, and the selection and sort of each pane.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use openexplorer_i18n::{t, tr};

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Entry {
    /// Unique in its folder: the name on disk and in the simulated drive, the file id in Google
    /// Drive (where two files can share a name).
    pub id: String,
    pub name: String,
    pub is_dir: bool,
    pub size: Option<u64>,
    #[serde(with = "unix_ms")]
    pub modified: Option<SystemTime>,
    /// For a Drive shortcut to a folder: the folder it opens, instead of `id`.
    pub target: Option<String>,
    /// Drive's MIME type, which names Google's own formats (Docs, Sheets...) that have no
    /// extension.
    #[serde(default)]
    pub mime: Option<String>,
    /// Drive's MD5 of the file, from the listing, so Propriedades shows it at once.
    #[serde(default)]
    pub md5: Option<String>,
    /// Starred in Google Drive, for the menu to offer Adicionar or Remover estrela.
    #[serde(default)]
    pub starred: bool,
    /// Where a Google Drive search result came from (not persisted in disk folder caches).
    #[serde(skip)]
    pub drive_origin: Option<Box<DriveOrigin>>,
}

/// Where a Google Drive search result comes from: its account, shared drive (if any),
/// ownership flag, and formatted label for the 4th column ("Local").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriveOrigin {
    pub email: String,
    /// `(drive_id, drive_name)` when the item is in a shared drive.
    pub shared_drive: Option<(String, String)>,
    pub owned_by_me: bool,
    /// Column text: e.g. "Séries HD", "Meu Drive", "Compartilhados comigo",
    /// or in multi-account search: "conta@gmail.com · Séries HD".
    pub label: String,
}

/// What a file is, for its icon and the Tipo column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Folder,
    FolderLink,
    Image,
    Video,
    Audio,
    Pdf,
    Doc,
    Sheet,
    Slides,
    Archive,
    Code,
    Text,
    App,
    Torrent,
    Other,
}

impl Entry {
    /// The raw extension slice, if the name has a plausible one.
    pub fn ext_raw(&self) -> Option<&str> {
        let (stem, ext) = self.name.rsplit_once('.')?;
        (!stem.is_empty() && !ext.is_empty() && ext.len() <= 8 && !ext.contains(' ')).then_some(ext)
    }

    /// Writes the ASCII-lowercased extension into `buf` without allocating.
    /// Returns `None` if there is no plausible extension or if it contains non-ASCII bytes.
    pub(crate) fn ext_ascii_lower<'a>(&self, buf: &'a mut [u8; 8]) -> Option<&'a str> {
        let bytes = self.ext_raw()?.as_bytes();
        if !bytes.is_ascii() {
            return None;
        }
        for (dst, &b) in buf.iter_mut().zip(bytes) {
            *dst = b.to_ascii_lowercase();
        }
        std::str::from_utf8(&buf[..bytes.len()]).ok()
    }

    /// The lowercased extension, if the name has a plausible one.
    pub fn ext(&self) -> Option<String> {
        self.ext_raw().map(str::to_ascii_lowercase)
    }

    pub fn kind(&self) -> Kind {
        if self.is_dir {
            return if self.target.is_some() { Kind::FolderLink } else { Kind::Folder };
        }
        match self.mime.as_deref() {
            Some("application/vnd.google-apps.document") => return Kind::Doc,
            Some("application/vnd.google-apps.spreadsheet") => return Kind::Sheet,
            Some("application/vnd.google-apps.presentation") => return Kind::Slides,
            _ => {}
        }
        let mut buf = [0u8; 8];
        match self.ext_ascii_lower(&mut buf) {
            Some("jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "heic" | "heif" | "svg" | "tif" | "tiff" | "raw" | "ico" | "avif" | "jxl" | "exr" | "cr2" | "cr3" | "nef" | "arw" | "dng" | "raf" | "orf" | "rw2") => Kind::Image,
            Some("mp4" | "mkv" | "avi" | "mov" | "wmv" | "webm" | "m4v" | "flv" | "mpg" | "mpeg" | "m2ts") => Kind::Video,
            Some("mp3" | "wav" | "flac" | "aac" | "ogg" | "oga" | "m4a" | "opus" | "mka" | "weba" | "wma") => Kind::Audio,
            Some("pdf") => Kind::Pdf,
            Some("doc" | "docx" | "odt" | "rtf") => Kind::Doc,
            Some("xls" | "xlsx" | "xlsm" | "ods" | "csv") => Kind::Sheet,
            Some("ppt" | "pptx" | "odp" | "key") => Kind::Slides,
            Some("zip" | "rar" | "7z" | "tar" | "gz" | "bz2" | "xz" | "zst" | "iso") => Kind::Archive,
            Some("rs" | "js" | "ts" | "tsx" | "jsx" | "py" | "java" | "c" | "cpp" | "h" | "cs" | "go" | "html" | "css" | "json" | "toml" | "yaml" | "yml" | "xml" | "sh" | "ps1" | "bat" | "sql" | "ipynb") => Kind::Code,
            Some("txt" | "md" | "log" | "ini" | "cfg" | "srt") => Kind::Text,
            Some("exe" | "msi" | "apk" | "dmg" | "appimage" | "deb" | "rpm" | "lnk") => Kind::App,
            Some("torrent") => Kind::Torrent,
            _ => Kind::Other,
        }
    }

    /// The Tipo column: "Pasta de arquivos", "Arquivo JPG", "Documento Google"...
    pub fn kind_label(&self) -> String {
        if self.is_dir {
            return if self.target.is_some() { t!("model.folder_shortcut").into() } else { t!("model.file_folder").into() };
        }
        let google = match self.mime.as_deref() {
            Some("application/vnd.google-apps.document") => Some(t!("model.google_doc")),
            Some("application/vnd.google-apps.spreadsheet") => Some(t!("model.google_sheet")),
            Some("application/vnd.google-apps.presentation") => Some(t!("model.google_slides")),
            Some("application/vnd.google-apps.form") => Some(t!("model.google_form")),
            Some("application/vnd.google-apps.drawing") => Some(t!("model.google_drawing")),
            Some("application/vnd.google-apps.shortcut") => Some(t!("model.shortcut")),
            Some(m) if m.starts_with("application/vnd.google-apps.") => Some(t!("model.google_file")),
            _ => None,
        };
        if let Some(g) = google {
            return g.into();
        }
        match self.ext_raw() {
            Some(ext) if ext.is_ascii() => {
                let mut buf = [0u8; 8];
                let bytes = ext.as_bytes();
                for (dst, &b) in buf.iter_mut().zip(bytes) {
                    *dst = b.to_ascii_uppercase();
                }
                let upper = std::str::from_utf8(&buf[..bytes.len()]).unwrap_or(ext);
                tr!("model.ext_file", ext = upper)
            }
            Some(ext) => {
                let upper = ext.to_ascii_uppercase();
                tr!("model.ext_file", ext = upper)
            }
            None => t!("common.file").into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Location {
    Local(PathBuf),
    /// Este Computador: the disks, each entry's id its root (`C:\`, `/media/ana/PEN`).
    Computer,
    /// What the search index found on the computer: files from many folders, each entry's id
    /// its full path (see [`crate::finder`]).
    Found(Box<Found>),
    /// A folder in the simulated drive, as its path segments from the root.
    Mock(Vec<String>),
    /// A folder in a connected account: the (id, name) of each folder from the top of `space`
    /// down.
    Drive { email: String, space: Space, path: Vec<(String, String)> },
    /// A search across all connected Google Drive accounts.
    DriveSearch(Box<DriveSearch>),
    /// A folder on an FTP, SFTP or WebDAV server the user added: the server, and the folders
    /// from its root down. With `find`, the search for those words in that folder and below,
    /// each result's id its path from the folder searched (see [`crate::servers`]).
    Server { server: Box<openexplorer_remote::Server>, path: Vec<String>, find: Option<String> },
}

/// A search across all connected Google Drive accounts.
#[derive(Clone, Debug, PartialEq)]
pub struct DriveSearch {
    pub text: String,
}

/// Explicit Google Drive search scope chosen in a pane's search bar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DriveSearchScope {
    /// Scope to the pane's current Drive location (folder, shared drive, My Drive, or whole account for views).
    #[default]
    Here,
    /// Whole current Google Drive account (`Within::Everything`: My Drive + Shared with me + all Shared Drives).
    Account,
    /// All connected Google Drive accounts (`Location::DriveSearch`).
    AllAccounts,
}

/// A search of the computer: its words, the folder it looks under (everywhere when `None`), and
/// that place in words.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub text: String,
    pub within: Option<PathBuf>,
    pub place: String,
}

/// Where a Drive location's folders hang from.
#[derive(Clone, Debug, PartialEq)]
pub enum Space {
    MyDrive,
    /// The list of the account's shared drives; its "folders" are the drives. `path` is empty.
    SharedDrives,
    /// Inside one shared drive.
    Shared { id: String, name: String },
    /// Drive's lists of files gathered by a property, not a place: Compartilhados comigo, Com
    /// estrela, Recentes and Lixeira. With an empty `path` the location is the list itself; a
    /// folder opened from it lists as any folder (in Lixeira, a trashed folder's contents).
    SharedWithMe,
    Starred,
    Recent,
    Trash,
    /// Results of a search; a folder opened from them lists as any folder.
    Search(Box<Search>),
}

/// A search's words and where it looks, as a pane shows its results.
#[derive(Clone, Debug, PartialEq)]
pub struct Search {
    pub text: String,
    pub within: openexplorer_gdrive::search::Within,
    /// Where it looks, in words: "Meu Drive", "Projetos", "todo o Drive".
    pub place: String,
}

impl Space {
    /// The Drive list a view shows, `None` for the spaces made of folders.
    pub fn view(&self) -> Option<openexplorer_gdrive::View> {
        use openexplorer_gdrive::View;
        match self {
            Space::SharedWithMe => Some(View::SharedWithMe),
            Space::Starred => Some(View::Starred),
            Space::Recent => Some(View::Recent),
            Space::Trash => Some(View::Trash),
            Space::MyDrive | Space::SharedDrives | Space::Shared { .. } | Space::Search(_) => None,
        }
    }

    /// Its name in the tree and the path bar.
    pub fn label(&self) -> &str {
        match self {
            Space::MyDrive => t!("common.my_drive"),
            Space::SharedDrives => t!("model.shared_drives"),
            Space::Shared { name, .. } => name,
            Space::SharedWithMe => t!("common.shared_with_me"),
            Space::Starred => t!("common.starred"),
            Space::Recent => t!("common.recent"),
            Space::Trash => t!("common.trash"),
            Space::Search(_) => t!("common.search"),
        }
    }
}

impl Location {
    pub fn drive(email: impl Into<String>, space: Space) -> Location {
        Location::Drive { email: email.into(), space, path: Vec::new() }
    }

    /// Whether what this lists is on the computer's disks: a folder, or search results.
    pub fn is_local(&self) -> bool {
        matches!(self, Location::Local(_) | Location::Found(_))
    }

    /// Where `e`, listed here, is on disk: in the folder shown or, for a search's results, where
    /// it was found. `None` off the computer.
    pub fn local_path(&self, e: &Entry) -> Option<PathBuf> {
        match self {
            Location::Local(dir) => Some(dir.join(&e.name)),
            Location::Found(_) => Some(PathBuf::from(&e.id)),
            _ => None,
        }
    }

    /// Whether this lists a search's results read from folders (the computer's, a server's):
    /// each entry's id is its path, and the Tipo column shows the folder it's in.
    pub fn finds(&self) -> bool {
        matches!(self, Location::Found(_) | Location::Server { find: Some(_), .. })
    }

    /// Whether this lists Google Drive search results (one account or all accounts),
    /// where the 4th column shows the item's Drive/account location.
    pub fn is_drive_search(&self) -> bool {
        matches!(self, Location::DriveSearch(_))
            || matches!(self, Location::Drive { space: Space::Search(_), path, .. } if path.is_empty())
    }

    /// Whether this is Google Drive search results or a folder opened from them, whose path
    /// still starts at the search: clearing the search goes a step back from either.
    pub fn in_drive_search(&self) -> bool {
        matches!(self, Location::DriveSearch(_) | Location::Drive { space: Space::Search(_), .. })
    }

    pub fn home() -> Location {
        let (var, fallback) = if cfg!(windows) { ("USERPROFILE", "C:\\") } else { ("HOME", "/") };
        Location::Local(std::env::var_os(var).map(PathBuf::from).unwrap_or_else(|| PathBuf::from(fallback)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortCol {
    Name,
    Size,
    Modified,
    Kind,
}

/// How a pane displays its folder's entries: the rows of Details, the columns of List, or
/// tiles in rows at one of [`ViewMode::GRID_STOPS`] sizes (0 the smallest): Cards (the icon at
/// the left of the name, the type and the size or date, as Windows Explorer's Tiles) and Grid
/// (the icon over the name).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ViewMode {
    #[default]
    Details,
    List,
    Cards(u8),
    Grid(u8),
    /// Este Computador's disks, each with its free space, as Explorer's Devices and drives.
    /// Never a pane's chosen mode, only the one it shows there (see [`Pane::shown_mode`]).
    Tiles,
}

/// `(tile_w, tile_h, icon_size)` of each Grid size. Stops 0, 2 and 4 are Windows Explorer's
/// Medium, Large and Extra large icons; 1 and 3 sit between them, with room for a name of two
/// lines under the icon.
const GRID_TILES: [(f32, f32, f32); ViewMode::GRID_STOPS] = [
    (96.0, 102.0, 48.0),
    (112.0, 122.0, 64.0),
    (128.0, 152.0, 96.0),
    (184.0, 206.0, 144.0),
    (236.0, 268.0, 200.0),
];

/// `(tile_w, tile_h, icon_size)` of each Cards size: wider as the icon grows, and as tall as the
/// icon or the card's three lines (the name, the type, the size or date: 58 pt), whichever is
/// taller, plus its 8 pt above and below.
const CARD_TILES: [(f32, f32, f32); ViewMode::GRID_STOPS] = [
    (240.0, 74.0, 32.0),
    (260.0, 74.0, 40.0),
    (280.0, 74.0, 48.0),
    (300.0, 80.0, 64.0),
    (340.0, 112.0, 96.0),
];

impl ViewMode {
    /// How many sizes Grid and Cards have (Details has as many: `anim::DETAILS_STOPS`).
    pub const GRID_STOPS: usize = 5;
    /// The size Grid and Cards take when chosen from another layout.
    pub const GRID_DEFAULT: u8 = 2;

    pub fn label(self) -> &'static str {
        match self {
            ViewMode::Details => t!("common.details"),
            ViewMode::List => t!("model.list"),
            ViewMode::Cards(_) => t!("model.cards"),
            ViewMode::Grid(_) => t!("model.grid"),
            ViewMode::Tiles => t!("ui.devices_and_drives"),
        }
    }

    pub fn icon(self) -> &'static rune::Icon {
        match self {
            ViewMode::Details => &crate::icons::VM_DETAILS,
            ViewMode::List => &crate::icons::VM_LIST,
            ViewMode::Cards(_) => &crate::icons::VM_CARDS,
            ViewMode::Grid(_) => &crate::icons::VM_GRID,
            ViewMode::Tiles => &crate::icons::VM_CARDS,
        }
    }

    pub fn is_grid(self) -> bool {
        matches!(self, ViewMode::Grid(_))
    }

    /// Whether this view mode shows content thumbnails for local photos and videos.
    pub fn shows_thumbnails(self) -> bool {
        matches!(self, ViewMode::Grid(_))
    }

    /// Logical square thumbnail icon size in points for this view mode.
    pub fn thumbnail_px(self) -> u32 {
        self.tile_metrics().2.round() as u32
    }

    /// Tiles laid out in rows, as many to a row as fit: Grid, Cards, and Este Computador's Tiles.
    pub fn is_tiled(self) -> bool {
        matches!(self, ViewMode::Grid(_) | ViewMode::Cards(_) | ViewMode::Tiles)
    }

    /// The size of Grid or Cards; Details' is its zoom, and List and Tiles have none.
    pub fn stop(self) -> Option<u8> {
        match self {
            ViewMode::Grid(stop) | ViewMode::Cards(stop) => Some(stop),
            ViewMode::Details | ViewMode::List | ViewMode::Tiles => None,
        }
    }

    /// The same layout at size `stop` (Grid and Cards; the others have no stops).
    pub fn at_stop(self, stop: u8) -> ViewMode {
        let stop = stop.min(Self::GRID_STOPS as u8 - 1);
        match self {
            ViewMode::Grid(_) => ViewMode::Grid(stop),
            ViewMode::Cards(_) => ViewMode::Cards(stop),
            other => other,
        }
    }

    /// `(tile_w, tile_h, icon_size)` for Grid and Cards at their size; Grid's sized to match
    /// Windows Explorer.
    pub fn tile_metrics(self) -> (f32, f32, f32) {
        match self {
            ViewMode::Grid(stop) => GRID_TILES[usize::from(stop).min(Self::GRID_STOPS - 1)],
            ViewMode::Cards(stop) => CARD_TILES[usize::from(stop).min(Self::GRID_STOPS - 1)],
            ViewMode::Tiles => (264.0, 66.0, 48.0),
            ViewMode::List | ViewMode::Details => (0.0, 0.0, 16.0),
        }
    }
}

pub struct Pane {
    pub loc: Location,
    pub entries: Vec<Entry>,
    /// Entry ids.
    pub selected: HashSet<String>,
    pub anchor: Option<String>,
    pub cursor: Option<String>,
    pub sort: (SortCol, bool),
    pub view_mode: ViewMode,
    /// Bumped whenever `entries` change, so the virtual list skips re-reading 50,000 keys.
    pub version: u64,
    pub drop_over: bool,
    pub error: Option<String>,
    /// A listing is on its way from a background thread.
    pub loading: bool,
    /// Where Voltar and Avançar go.
    pub back: Vec<Location>,
    pub forward: Vec<Location>,
    /// Free space on the local disk shown, read with each listing.
    pub free: Option<u64>,
    /// The entry (id, name) to select and scroll to once the listing brings it (Mostrar na
    /// pasta).
    pub reveal: Option<(String, String)>,
    /// Start inline rename automatically once [`Self::reveal`] selects the newly created item.
    pub rename_after_reveal: bool,
    /// Counts moves to another location (not reloads), so an answer looked up for where the pane
    /// was (Mostrar na pasta, the address) is dropped once it moved on.
    pub moves: u64,
    /// Where the cursor's item stood in the last listing that had it, and whether it was
    /// selected: once a new listing lacks it (deleted, moved, renamed elsewhere), the cursor
    /// goes to the item now there rather than pointing at nothing. Kept across a listing's
    /// pages, since the item may be on one still to come.
    pub cursor_was: Option<(usize, bool)>,
    /// The visit (`moves`) whose layout Adaptive layout already chose: a folder is decided once
    /// as it opens, and its reloads, or the pages after a cached listing, never change it again.
    pub adapted: Option<u64>,
    /// The local folder the listing was read from, and its modified time taken just before
    /// (None when it couldn't be read): once a second the panes compare it with the folder's
    /// time now, and list it again when another program changed what it holds. None while the
    /// listing wasn't read from the disk (another place, or rows put there by hand), and for a
    /// folder a server answers for (see [`crate::mounts::on_local_disk`]): Atualizar only there.
    /// Time of the local folder when last listed, if read from disk.
    pub folder_time: Option<(PathBuf, Option<SystemTime>)>,
    /// Active plugin view on this pane: `(plugin_index, command_index, pane_moves)`.
    pub plugin_view: Option<(usize, usize, u64)>,
    /// Captured scroll anchors (most recent visible rows in priority order) for tab switch / refresh restoration.
    pub scroll_anchors: Vec<rune::ScrollAnchor>,
    /// Fallback `[x, y]` scroll offset (used when the active view has no virtual list, e.g. horizontal List).
    pub scroll_fallback_xy: [f32; 2],
    /// Whether a captured scroll position is waiting to be restored once the pane's listing settles.
    pub pending_scroll_restore: bool,
    /// Stable unique identifier for this pane/tab instance's scroll scope.
    #[cfg_attr(not(test), allow(dead_code))]
    pub scroll_scope_id: u64,
    /// Inline expandable folder tree state for Details view.
    pub expand: crate::expand::ExpandState,
    /// Miller columns cascading panel state for Columns view.
    pub miller: crate::miller::MillerState,
}

/// How a pane orders entries: folders first, as in Explorer, then by the column (`by`), ties
/// by name; `asc` turns all but the folders-first around.
fn order(asc: bool, a: &Entry, b: &Entry, by: Ordering) -> Ordering {
    b.is_dir.cmp(&a.is_dir).then_with(|| {
        let o = if by == Ordering::Equal { rune_kit::natural_cmp(&a.name, &b.name) } else { by };
        if asc { o } else { o.reverse() }
    })
}

/// What the fourth column sorts by: the type, the folder (for computer/server searches),
/// or the Drive origin label (for Google Drive search results).
fn kind_key(found: bool, e: &Entry) -> String {
    if found {
        crate::finder::folder_of(e)
    } else if let Some(origin) = &e.drive_origin {
        origin.label.clone()
    } else {
        e.kind_label()
    }
}

fn by_column(col: SortCol, a: &Entry, b: &Entry) -> Ordering {
    match col {
        SortCol::Name => Ordering::Equal,
        SortCol::Size => a.size.cmp(&b.size),
        SortCol::Modified => a.modified.cmp(&b.modified),
        SortCol::Kind => a.kind_label().cmp(&b.kind_label()),
    }
}

/// Whether `a` may precede `b` under `sort` (folders first, column order, ties by natural name).
pub(crate) fn sorted_pair(sort: (SortCol, bool), a: &Entry, b: &Entry) -> bool {
    order(sort.1, a, b, by_column(sort.0, a, b)) != Ordering::Greater
}

/// Sorts `entries` for `loc` by `sort` (folders first, then column, ties by natural name).
pub fn sort_entries(loc: &Location, sort: (SortCol, bool), entries: &mut Vec<Entry>) {
    let (col, asc) = sort;
    #[cfg(windows)]
    if entries.len() >= 128 && sort_entries_win(loc, col, asc, entries) {
        return;
    }
    if col == SortCol::Name && *loc == Location::Computer {
        // The disks by letter, as Explorer has them: "AltMount (\\server) (X:)" after
        // "Disco Local (W:)".
        entries.sort_by(|a, b| order(asc, a, b, rune_kit::natural_cmp(&a.id, &b.id)));
    } else if col == SortCol::Kind {
        // The label is built once per entry rather than twice per comparison.
        let found = loc.finds();
        let mut keyed: Vec<(String, Entry)> = std::mem::take(entries).into_iter().map(|e| (kind_key(found, &e), e)).collect();
        keyed.sort_by(|(ka, a), (kb, b)| order(asc, a, b, ka.cmp(kb)));
        *entries = keyed.into_iter().map(|(_, e)| e).collect();
    } else {
        entries.sort_by(|a, b| order(asc, a, b, by_column(col, a, b)));
    }
}

/// Applies permutation `perm` (where `entries[perm[i]]` moves to position `i`) in place.
#[cfg(windows)]
fn apply_permutation<T>(entries: &mut [T], perm: &[usize]) {
    debug_assert_eq!(entries.len(), perm.len());
    let mut visited = vec![false; perm.len()];
    for start in 0..perm.len() {
        if visited[start] || perm[start] == start {
            visited[start] = true;
            continue;
        }
        let mut cur = start;
        while !visited[cur] {
            visited[cur] = true;
            let next = perm[cur];
            if !visited[next] {
                entries.swap(cur, next);
            }
            cur = next;
        }
    }
}

#[cfg(windows)]
type KeyChunk = (Vec<u8>, Vec<(u32, u32)>);
#[cfg(windows)]
type WinSortKeyArena = (Vec<Vec<u8>>, Vec<(usize, u32, u32)>);

/// Computes Win32 `LCMapStringEx` natural sort keys matching `rune::text::compare_names`
/// (`LINGUISTIC_IGNORECASE | NORM_LINGUISTIC_CASING | SORT_DIGITSASNUMBERS`, null/OS-default
/// locale because the app never calls `rune::text::set_language`).
/// Returns `None` on any OS error so callers fall back to `rune_kit::natural_cmp`.
#[cfg(windows)]
fn build_win_sort_keys(names: &[&str]) -> Option<WinSortKeyArena> {
    use windows_sys::Win32::Globalization::{
        LCMAP_SORTKEY, LCMapStringEx, LINGUISTIC_IGNORECASE, NORM_LINGUISTIC_CASING,
        SORT_DIGITSASNUMBERS,
    };

    const FLAGS: u32 = LCMAP_SORTKEY | LINGUISTIC_IGNORECASE | NORM_LINGUISTIC_CASING | SORT_DIGITSASNUMBERS;

    let encode_chunk = |chunk: &[&str]| -> Option<KeyChunk> {
        let mut arena = Vec::with_capacity(chunk.len().saturating_mul(24));
        let mut spans = Vec::with_capacity(chunk.len());
        let mut utf16 = Vec::with_capacity(128);
        let mut key_buf = [0u8; 512];
        let mut key_heap = Vec::new();
        for &s in chunk {
            utf16.clear();
            utf16.extend(s.encode_utf16());
            // Empty strings produce a fixed minimal sort key; still let LCMapStringEx handle non-empty.
            let src_ptr = if utf16.is_empty() { std::ptr::null() } else { utf16.as_ptr() };
            let src_len = i32::try_from(utf16.len()).ok()?;
            // SAFETY: null locale selects the user's default locale (matching Rune); `src_ptr`/`src_len`
            // cover `utf16`; `key_buf` is valid writable memory of 512 bytes.
            let mut written = unsafe {
                LCMapStringEx(
                    std::ptr::null(),
                    FLAGS,
                    src_ptr,
                    src_len,
                    key_buf.as_mut_ptr().cast(),
                    key_buf.len() as i32,
                    std::ptr::null(),
                    std::ptr::null(),
                    0,
                )
            };
            let key_bytes: &[u8] = if written > 0 {
                &key_buf[..written as usize]
            } else {
                // Retry with exact required size for long strings.
                let need = unsafe {
                    LCMapStringEx(
                        std::ptr::null(),
                        FLAGS,
                        src_ptr,
                        src_len,
                        std::ptr::null_mut(),
                        0,
                        std::ptr::null(),
                        std::ptr::null(),
                        0,
                    )
                };
                if need <= 0 {
                    return None;
                }
                key_heap.resize(need as usize, 0);
                written = unsafe {
                    LCMapStringEx(
                        std::ptr::null(),
                        FLAGS,
                        src_ptr,
                        src_len,
                        key_heap.as_mut_ptr().cast(),
                        need,
                        std::ptr::null(),
                        std::ptr::null(),
                        0,
                    )
                };
                if written <= 0 {
                    return None;
                }
                &key_heap[..written as usize]
            };
            let start = u32::try_from(arena.len()).ok()?;
            let len = u32::try_from(key_bytes.len()).ok()?;
            arena.extend_from_slice(key_bytes);
            spans.push((start, len));
        }
        Some((arena, spans))
    };

    let n = names.len();
    let workers = if n >= 4096 {
        std::thread::available_parallelism().map_or(1, |p| p.get().clamp(1, 8))
    } else {
        1
    };
    if workers <= 1 {
        let (arena, spans) = encode_chunk(names)?;
        let refs = spans.into_iter().map(|(st, ln)| (0usize, st, ln)).collect();
        return Some((vec![arena], refs));
    }
    let chunk_size = n.div_ceil(workers);
    let results: Vec<Option<KeyChunk>> = std::thread::scope(|scope| {
        let handles: Vec<_> = names
            .chunks(chunk_size)
            .map(|c| scope.spawn(move || encode_chunk(c)))
            .collect();
        handles.into_iter().map(|h| h.join().ok().flatten()).collect()
    });
    let mut arenas = Vec::with_capacity(results.len());
    let mut refs = Vec::with_capacity(n);
    for (ci, res) in results.into_iter().enumerate() {
        let (arena, spans) = res?;
        arenas.push(arena);
        for (st, ln) in spans {
            refs.push((ci, st, ln));
        }
    }
    Some((arenas, refs))
}

#[cfg(windows)]
fn sort_entries_win(loc: &Location, col: SortCol, asc: bool, entries: &mut [Entry]) -> bool {
    let n = entries.len();
    fn key_slice<'a>(arenas: &'a [Vec<u8>], refs: &[(usize, u32, u32)], i: usize) -> &'a [u8] {
        let (ci, st, ln) = refs[i];
        &arenas[ci][st as usize..(st + ln) as usize]
    }

    let mut perm: Vec<usize> = (0..n).collect();
    match col {
        SortCol::Name => {
            let by_id = *loc == Location::Computer;
            let names: Vec<&str> = if by_id {
                entries.iter().map(|e| e.id.as_str()).collect()
            } else {
                entries.iter().map(|e| e.name.as_str()).collect()
            };
            let Some((arenas, refs)) = build_win_sort_keys(&names) else {
                return false;
            };
            perm.sort_unstable_by(|&ia, &ib| {
                let (a, b) = (&entries[ia], &entries[ib]);
                b.is_dir
                    .cmp(&a.is_dir)
                    .then_with(|| {
                        let ka = key_slice(&arenas, &refs, ia);
                        let kb = key_slice(&arenas, &refs, ib);
                        let o = ka.cmp(kb).then_with(|| names[ia].cmp(names[ib]));
                        if asc { o } else { o.reverse() }
                    })
                    .then_with(|| ia.cmp(&ib))
            });
        }
        SortCol::Kind => {
            let found = loc.finds();
            let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
            let Some((arenas, refs)) = build_win_sort_keys(&names) else {
                return false;
            };
            let kinds: Vec<String> = entries.iter().map(|e| kind_key(found, e)).collect();
            perm.sort_unstable_by(|&ia, &ib| {
                let (a, b) = (&entries[ia], &entries[ib]);
                b.is_dir
                    .cmp(&a.is_dir)
                    .then_with(|| {
                        let o = kinds[ia]
                            .cmp(&kinds[ib])
                            .then_with(|| key_slice(&arenas, &refs, ia).cmp(key_slice(&arenas, &refs, ib)))
                            .then_with(|| a.name.cmp(&b.name));
                        if asc { o } else { o.reverse() }
                    })
                    .then_with(|| ia.cmp(&ib))
            });
        }
        SortCol::Size | SortCol::Modified => {
            let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
            let Some((arenas, refs)) = build_win_sort_keys(&names) else {
                return false;
            };
            perm.sort_unstable_by(|&ia, &ib| {
                let (a, b) = (&entries[ia], &entries[ib]);
                b.is_dir
                    .cmp(&a.is_dir)
                    .then_with(|| {
                        let primary = match col {
                            SortCol::Size => a.size.cmp(&b.size),
                            SortCol::Modified => a.modified.cmp(&b.modified),
                            _ => unreachable!(),
                        };
                        let o = primary
                            .then_with(|| key_slice(&arenas, &refs, ia).cmp(key_slice(&arenas, &refs, ib)))
                            .then_with(|| a.name.cmp(&b.name));
                        if asc { o } else { o.reverse() }
                    })
                    .then_with(|| ia.cmp(&ib))
            });
        }
    }
    apply_permutation(entries, &perm);
    true
}

impl Pane {
    /// Whether this pane is currently showing a plugin's custom view for its local folder.
    pub fn has_active_plugin_view(&self) -> bool {
        self.plugin_view.is_some_and(|(_, _, moves)| moves == self.moves)
            && self.error.is_none()
            && matches!(self.loc, Location::Local(_))
    }

    /// How the pane lays out its items: Este Computador's disks always as tiles with their
    /// free space, as Explorer shows them; any other folder as the pane's chosen mode.
    pub fn shown_mode(&self) -> ViewMode {
        if self.loc == Location::Computer { ViewMode::Tiles } else { self.view_mode }
    }

    /// Whether side-by-side Miller columns are currently open on this pane (`cols.len() >= 2`).
    /// Orthogonal to [`Self::view_mode`]: closing the split restores full-width rendering in
    /// `self.view_mode`.
    pub fn is_miller_split(&self) -> bool {
        self.miller.is_split()
    }

    pub fn new(loc: Location) -> Pane {
        static NEXT_SCROLL_SCOPE_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Pane {
            loc,
            entries: Vec::new(),
            selected: HashSet::new(),
            anchor: None,
            cursor: None,
            sort: (SortCol::Name, true),
            view_mode: ViewMode::Details,
            version: 0,
            drop_over: false,
            error: None,
            loading: false,
            back: Vec::new(),
            forward: Vec::new(),
            free: None,
            reveal: None,
            rename_after_reveal: false,
            moves: 0,
            cursor_was: None,
            adapted: None,
            folder_time: None,
            plugin_view: None,
            scroll_anchors: Vec::new(),
            scroll_fallback_xy: [0.0, 0.0],
            pending_scroll_restore: false,
            scroll_scope_id: NEXT_SCROLL_SCOPE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            expand: Default::default(),
            miller: Default::default(),
        }
    }

    pub fn index_of(&self, id: &str) -> Option<usize> {
        self.entries.iter().position(|e| e.id == id)
    }

    pub fn entry(&self, id: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.id == id)
    }

    /// Marks `(id, name)` to be selected and scrolled into view once listed, cancelling any
    /// pending old-position scroll restore on this pane.
    pub fn set_reveal(&mut self, reveal: Option<(String, String)>) {
        self.reveal = reveal;
        if self.reveal.is_some() {
            self.pending_scroll_restore = false;
        }
    }

    /// Moves to `loc`, forgetting the selection.
    pub fn go(&mut self, loc: Location) {
        self.loc = loc;
        self.selected.clear();
        self.cursor = None;
        self.anchor = None;
        self.reveal = None;
        self.rename_after_reveal = false;
        self.cursor_was = None;
        self.moves += 1;
        self.plugin_view = None;
        self.entries.clear();
        self.version += 1;
        self.folder_time = None;
        self.scroll_anchors.clear();
        self.scroll_fallback_xy = [0.0, 0.0];
        self.pending_scroll_restore = false;
        self.expand.clear();
        self.miller.clear();
    }

    /// Lists a local or simulated folder in place. Drive folders, and the network's, load in the
    /// background instead.
    pub fn load_now(&mut self, mock: &MockDrive, show_hidden: bool) {
        self.free = match &self.loc {
            Location::Local(dir) => free_space(dir),
            _ => None,
        };
        // Taken before the entries: a change made while they're read then shows at the next
        // check rather than being missed.
        self.folder_time = match &self.loc {
            Location::Local(dir) if crate::mounts::on_local_disk(dir) => Some((dir.clone(), folder_time(dir))),
            _ => None,
        };
        let entries = match &self.loc {
            Location::Local(dir) => read_local(dir, show_hidden).map_err(|e| format!("{}: {e}", dir.display())),
            Location::Mock(segs) => Ok(mock.list(segs)),
            // Listed from the disks the app keeps (see `crate::list`).
            Location::Computer | Location::Drive { .. } | Location::DriveSearch(_) | Location::Found(_) | Location::Server { .. } => return,
        };
        self.set_entries(entries);
    }

    pub fn set_entries(&mut self, entries: Result<Vec<Entry>, String>) {
        // A cursor not in the listing being replaced (one set for a folder still loading, or
        // the item of an earlier page) keeps the place noted before.
        if let Some(c) = &self.cursor
            && let Some(i) = self.index_of(c)
        {
            self.cursor_was = Some((i, self.selected.contains(c)));
        }
        self.loading = false;
        match entries {
            Ok(v) => {
                self.error = None;
                self.entries = v;
            }
            Err(e) => {
                self.error = Some(e);
                self.entries.clear();
            }
        }
        // Sorted first: the cursor falls back on the item shown at its old place.
        self.sort_entries();
        self.prune_selection();
    }

    /// Forgets selected ids the listing doesn't have (anymore). A cursor whose item went moves
    /// to the item now at its place, or the last one, and the selection follows it when it
    /// was that item, as in Explorer; the next arrow then goes on from there, not the top.
    pub fn prune_selection(&mut self) {
        let ids: HashSet<&str> = self.entries.iter().map(|e| e.id.as_str()).collect();
        self.selected.retain(|id| ids.contains(id.as_str()));
        if self.anchor.as_deref().is_some_and(|a| !ids.contains(a)) {
            self.anchor = None;
        }
        let Some(c) = &self.cursor else { return };
        if ids.contains(c.as_str()) {
            return;
        }
        let at = self.cursor_was.and_then(|(i, sel)| Some((self.entries.get(i).or(self.entries.last())?, sel)));
        let Some((e, was_selected)) = at else {
            self.cursor = None;
            return;
        };
        let id = e.id.clone();
        if was_selected && self.selected.is_empty() {
            self.selected.insert(id.clone());
            self.anchor = Some(id.clone());
        }
        self.anchor.get_or_insert_with(|| id.clone());
        self.cursor = Some(id);
    }

    /// Adds a later page of a listing that's still arriving: the page is sorted on its own and
    /// merged in, each of its entries finding its place by binary search, rather than sorting
    /// everything again, which a search's hundred thousand results made slow page after page.
    pub fn append_entries(&mut self, more: Vec<Entry>) {
        let (col, asc) = self.sort;
        // By Tipo, a new entry's label is built once, not at each comparison.
        let found = self.loc.finds();
        let label = |e: &Entry| (col == SortCol::Kind).then(|| kind_key(found, e));
        let cmp = |a: &Entry, ka: &Option<String>, b: &Entry, kb: &Option<String>| {
            let by = match (ka, kb) {
                (Some(x), Some(y)) => x.cmp(y),
                _ => by_column(col, a, b),
            };
            order(asc, a, b, by)
        };
        let mut more: Vec<(Option<String>, Entry)> = more.into_iter().map(|e| (label(&e), e)).collect();
        more.sort_by(|(ka, a), (kb, b)| cmp(a, ka, b, kb));
        let old = std::mem::take(&mut self.entries);
        // Where each new entry goes among the old ones, after any equal to it.
        let mut cuts = Vec::with_capacity(more.len());
        let mut at = 0;
        for (k, e) in &more {
            at += old[at..].partition_point(|o| cmp(o, &label(o), e, k) != Ordering::Greater);
            cuts.push(at);
        }
        let more = more.into_iter().map(|(_, e)| e);
        let mut merged = Vec::with_capacity(old.len() + more.len());
        let mut old = old.into_iter();
        let mut taken = 0;
        for (e, cut) in more.into_iter().zip(cuts) {
            merged.extend(old.by_ref().take(cut - taken));
            taken = cut;
            merged.push(e);
        }
        merged.extend(old);
        self.entries = merged;
        self.version += 1;
    }

    pub fn sort_entries(&mut self) {
        sort_entries(&self.loc, self.sort, &mut self.entries);
        self.version += 1;
    }

    pub fn title(&self) -> String {
        match &self.loc {
            Location::Local(p) => p.display().to_string(),
            Location::Computer => t!("common.this_pc").into(),
            Location::Found(f) => tr!("common.text_in_place", text = f.text, place = f.place),
            Location::Mock(segs) => tr!("model.my_drive_path", path = segs.join("/")),
            Location::Drive { space, path, .. } => {
                let mut parts: Vec<&str> = match space {
                    Space::Shared { name, .. } => vec![t!("model.shared_drives"), name],
                    other => vec![other.label()],
                };
                parts.extend(path.iter().map(|(_, n)| n.as_str()));
                parts.join("/")
            }
            Location::DriveSearch(q) => tr!("model.text_in_all_accounts", text = q.text),
            Location::Server { server, path, find } => {
                let place = std::iter::once(server.name.as_str()).chain(path.iter().map(String::as_str)).collect::<Vec<_>>().join("/");
                match find {
                    Some(text) => tr!("common.text_in_place", text, place),
                    None => place,
                }
            }
        }
    }
}

/// Whether `name` or its OS metadata marks it as hidden (`.` dotfiles, or Windows'
/// `FILE_ATTRIBUTE_HIDDEN`).
pub fn is_hidden(name: &str, meta: Option<&std::fs::Metadata>) -> bool {
    if name.starts_with('.') {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.is_some_and(|m| m.file_attributes() & 0x2 != 0) {
            return true;
        }
    }
    #[cfg(not(windows))]
    let _ = meta;
    false
}

/// When a folder on the computer was last changed: adding, renaming or deleting an entry in it
/// moves this time on NTFS, ext4 and APFS. None when it can't be read (the folder is gone).
pub fn folder_time(dir: &Path) -> Option<SystemTime> {
    std::fs::metadata(dir).and_then(|m| m.modified()).ok()
}

/// What a folder on the computer holds; a computer on the network (`\\servidor`) holds its
/// shared folders.
pub fn read_local(dir: &Path, show_hidden: bool) -> std::io::Result<Vec<Entry>> {
    let mut out = Vec::new();
    read_local_each(dir, show_hidden, |entry, _| out.push(entry))?;
    Ok(out)
}

/// [`read_local`], each entry with whether it is a link to a folder: a symbolic link or, on
/// Windows, a junction. Such an entry reads as no folder (its own size and date, not those of
/// what it points to), so a walk that takes folders by `is_dir` doesn't go through it; this
/// says which of those entries are such links, at no cost for the ones that are not.
pub fn read_local_each(dir: &Path, show_hidden: bool, mut each: impl FnMut(Entry, bool)) -> std::io::Result<()> {
    if let Some((server, _)) = crate::network::unc(dir).filter(|(_, share)| share.is_empty()) {
        let folder = |name: String| Entry { id: name.clone(), name, is_dir: true, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
        crate::network::shares(&server)?.into_iter().map(folder).for_each(|entry| each(entry, false));
        return Ok(());
    }
    #[cfg(windows)]
    if let Some(res) = read_local_each_win(dir, show_hidden, &mut each) {
        return res;
    }
    read_local_each_std(dir, show_hidden, &mut each)
}

fn read_local_each_std(dir: &Path, show_hidden: bool, each: &mut impl FnMut(Entry, bool)) -> std::io::Result<()> {
    for item in std::fs::read_dir(dir)? {
        let Ok(item) = item else { continue };
        let name = item.file_name().to_string_lossy().into_owned();
        let meta = item.metadata().ok();
        if !show_hidden && is_hidden(&name, meta.as_ref()) {
            continue;
        }
        let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
        // The entry's own type is the link's; what it points to is asked only of a link.
        let folder_link = meta.as_ref().is_some_and(|m| m.file_type().is_symlink()) && std::fs::metadata(item.path()).is_ok_and(|m| m.is_dir());
        let entry = Entry {
            id: name.clone(),
            name,
            is_dir,
            size: if is_dir { None } else { meta.as_ref().map(|m| m.len()) },
            modified: meta.and_then(|m| m.modified().ok()),
            target: None,
            mime: None,
            md5: None,
            starred: false,
            drive_origin: None,
        };
        each(entry, folder_link);
    }
    Ok(())
}

/// Fast Windows directory listing using `FindFirstFileExW` with `FindExInfoBasic` (skips 8.3
/// short names) and `FIND_FIRST_EX_LARGE_FETCH` (larger kernel buffer per syscall).
/// Returns `None` to fall back to [`read_local_each_std`] for long non-extended paths.
#[cfg(windows)]
fn read_local_each_win(dir: &Path, show_hidden: bool, each: &mut impl FnMut(Entry, bool)) -> Option<std::io::Result<()>> {
    use std::os::windows::ffi::OsStrExt;
    use std::time::UNIX_EPOCH;
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_FILES, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_REPARSE_POINT,
        FIND_FIRST_EX_LARGE_FETCH, FindClose, FindExInfoBasic, FindExSearchNameMatch,
        FindFirstFileExW, FindNextFileW, WIN32_FIND_DATAW,
    };

    const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;
    const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
    const EPOCH_DIFF_100NS: u64 = 116_444_736_000_000_000;

    let mut pattern: Vec<u16> = dir.as_os_str().encode_wide().collect();
    if pattern.is_empty() || (pattern.len() == 2 && pattern[1] == b':' as u16) {
        return None;
    }
    let has_verbatim = pattern.len() >= 4
        && pattern[0] == b'\\' as u16
        && pattern[1] == b'\\' as u16
        && pattern[2] == b'?' as u16
        && pattern[3] == b'\\' as u16;
    let last = *pattern.last().unwrap_or(&0);
    if last != b'\\' as u16 && last != b'/' as u16 {
        pattern.push(b'\\' as u16);
    }
    pattern.push(b'*' as u16);
    // Keep non-extended paths safely under MAX_PATH; fall back to std::fs::read_dir otherwise.
    if !has_verbatim && pattern.len() >= 248 {
        return None;
    }
    pattern.push(0);

    struct FindGuard(HANDLE);
    impl Drop for FindGuard {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a valid non-invalid search handle from `FindFirstFileExW`.
            unsafe {
                FindClose(self.0);
            }
        }
    }

    // SAFETY: `pattern` is NUL-terminated UTF-16 and `data` is initialized with the right size.
    let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
    let handle = unsafe {
        FindFirstFileExW(
            pattern.as_ptr(),
            FindExInfoBasic,
            (&raw mut data).cast(),
            FindExSearchNameMatch,
            std::ptr::null(),
            FIND_FIRST_EX_LARGE_FETCH,
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) {
            return Some(Ok(()));
        }
        return Some(Err(err));
    }
    let _guard = FindGuard(handle);

    loop {
        let len = data.cFileName.iter().position(|&c| c == 0).unwrap_or(data.cFileName.len());
        let wide = &data.cFileName[..len];
        let is_dot = wide == [b'.' as u16] || wide == [b'.' as u16, b'.' as u16];
        if !is_dot && !wide.is_empty() {
            let attrs = data.dwFileAttributes;
            let hidden = wide[0] == b'.' as u16 || (attrs & FILE_ATTRIBUTE_HIDDEN) != 0;
            if show_hidden || !hidden {
                let name = String::from_utf16_lossy(wide);
                let is_symlink = (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0
                    && matches!(data.dwReserved0, IO_REPARSE_TAG_SYMLINK | IO_REPARSE_TAG_MOUNT_POINT);
                let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0 && !is_symlink;
                let folder_link = is_symlink && std::fs::metadata(dir.join(&name)).is_ok_and(|m| m.is_dir());
                let size = if is_dir {
                    None
                } else {
                    Some((u64::from(data.nFileSizeHigh) << 32) | u64::from(data.nFileSizeLow))
                };
                let ticks = (u64::from(data.ftLastWriteTime.dwHighDateTime) << 32)
                    | u64::from(data.ftLastWriteTime.dwLowDateTime);
                let modified = if ticks == 0 {
                    None
                } else if ticks >= EPOCH_DIFF_100NS {
                    let delta = ticks - EPOCH_DIFF_100NS;
                    UNIX_EPOCH.checked_add(Duration::new(delta / 10_000_000, ((delta % 10_000_000) * 100) as u32))
                } else {
                    let delta = EPOCH_DIFF_100NS - ticks;
                    UNIX_EPOCH.checked_sub(Duration::new(delta / 10_000_000, ((delta % 10_000_000) * 100) as u32))
                };
                let entry = Entry {
                    id: name.clone(),
                    name,
                    is_dir,
                    size,
                    modified,
                    target: None,
                    mime: None,
                    md5: None,
                    starred: false,
                    drive_origin: None,
                };
                each(entry, folder_link);
            }
        }
        // SAFETY: `handle` is open and guarded; `data` is valid for writing.
        if unsafe { FindNextFileW(handle, &raw mut data) } == 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() != Some(ERROR_NO_MORE_FILES as i32) {
                return Some(Err(err));
            }
            break;
        }
    }
    Some(Ok(()))
}

/// A Google Drive stand-in held in memory, to try the panes without an account.
pub struct MockDrive {
    folders: HashMap<String, Vec<Entry>>,
}

impl MockDrive {
    /// No folders: the window stand-in's, which nothing lists.
    pub fn empty() -> MockDrive {
        MockDrive { folders: HashMap::new() }
    }

    pub fn new() -> MockDrive {
        let now = SystemTime::now();
        let ago = |days: u64| now - Duration::from_secs(days * 86_400);
        let dir = |name: &str, days| Entry { id: name.into(), name: name.into(), is_dir: true, size: None, modified: Some(ago(days)), target: None, mime: None, md5: None, starred: false, drive_origin: None };
        let file = |name: String, size: u64, days| Entry { id: name.clone(), name, is_dir: false, size: Some(size), modified: Some(ago(days)), target: None, mime: None, md5: None, starred: false, drive_origin: None };

        let mut folders = HashMap::new();
        folders.insert(
            String::new(),
            vec![
                dir("Documentos", 3),
                dir("Fotos", 10),
                dir("Teste 50.000 arquivos", 1),
                file("Leia-me.txt".into(), 2_310, 40),
                file("Planilha 2026.xlsx".into(), 184_220, 2),
            ],
        );
        folders.insert(
            "Documentos".into(),
            vec![file("Contrato.pdf".into(), 1_204_330, 12), file("Notas.md".into(), 8_120, 1), file("Orçamento.docx".into(), 54_002, 30)],
        );
        // A small xorshift keeps the generated data the same on every run.
        let mut x: u64 = 0x2545_f491_4f6c_dd1d;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        folders.insert("Fotos".into(), (1..=300).map(|i| file(format!("IMG_{i:04}.jpg"), 900_000 + next() % 6_000_000, next() % 900)).collect());
        folders.insert(
            "Teste 50.000 arquivos".into(),
            (1..=50_000).map(|i| file(format!("arquivo_{i:05}.dat"), next() % 50_000_000, next() % 2_000)).collect(),
        );
        MockDrive { folders }
    }

    pub fn list(&self, segs: &[String]) -> Vec<Entry> {
        self.folders.get(&segs.join("/")).cloned().unwrap_or_default()
    }

    /// Adds an entry to a folder unless one of that name is there. Returns whether it did.
    pub fn add(&mut self, segs: &[String], entry: Entry) -> bool {
        let key = segs.join("/");
        if entry.is_dir {
            let child = if key.is_empty() { entry.name.clone() } else { format!("{key}/{}", entry.name) };
            self.folders.entry(child).or_default();
        }
        let list = self.folders.entry(key).or_default();
        if list.iter().any(|e| e.name == entry.name) {
            return false;
        }
        list.push(entry);
        true
    }
}

pub fn format_size(b: u64) -> String {
    const UNITS: [&str; 5] = ["KB", "MB", "GB", "TB", "PB"];
    if b < 1024 {
        return format!("{b} B");
    }
    let mut v = b as f64 / 1024.0;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    openexplorer_i18n::decimal(format!("{v:.1} {}", UNITS[u]))
}

/// A date in full, as Windows' Properties shows it: "sexta-feira, 10 de fevereiro de 2023 20:19:35".
pub fn format_long(t: SystemTime) -> String {
    use chrono::{Datelike, Timelike};
    use openexplorer_i18n::{Key, key, text};
    const DAYS: [Key; 7] = [key!("date.monday"), key!("date.tuesday"), key!("date.wednesday"), key!("date.thursday"), key!("date.friday"), key!("date.saturday"), key!("date.sunday")];
    const MONTHS: [Key; 12] = [
        key!("date.january"),
        key!("date.february"),
        key!("date.march"),
        key!("date.april"),
        key!("date.may"),
        key!("date.june"),
        key!("date.july"),
        key!("date.august"),
        key!("date.september"),
        key!("date.october"),
        key!("date.november"),
        key!("date.december"),
    ];
    let d = chrono::DateTime::<chrono::Local>::from(t);
    let (day, month) = (d.weekday().num_days_from_monday() as usize, d.month0() as usize);
    let time = format!("{:02}:{:02}:{:02}", d.hour(), d.minute(), d.second());
    tr!("date.long", weekday = text(DAYS[day]), day = d.day(), month = text(MONTHS[month]), year = d.year(), time)
}

/// A size as "1,45 GB (1.553.451.055 bytes)", or just "512 bytes".
pub fn format_bytes(b: u64) -> String {
    let grouped = openexplorer_i18n::grouped(b);
    if b < 1024 {
        return format!("{grouped} bytes");
    }
    const UNITS: [&str; 5] = ["KB", "MB", "GB", "TB", "PB"];
    let (mut v, mut u) = (b as f64 / 1024.0, 0);
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    // Two decimals here, where the exact count follows; the list's one decimal is enough there.
    format!("{} ({grouped} bytes)", openexplorer_i18n::decimal(format!("{v:.2} {}", UNITS[u])))
}

pub fn format_time(t: SystemTime) -> String {
    chrono::DateTime::<chrono::Local>::from(t).format("%d/%m/%Y %H:%M").to_string()
}

/// [`format_time`]'s day alone: "01/12/2026".
pub fn format_date(t: SystemTime) -> String {
    chrono::DateTime::<chrono::Local>::from(t).format("%d/%m/%Y").to_string()
}

/// A size with two decimal places ("807,33 MB"), or `"512 B"` below 1 KB.
pub fn format_size_exact(b: u64) -> String {
    const UNITS: [&str; 5] = ["KB", "MB", "GB", "TB", "PB"];
    if b < 1024 {
        return format!("{b} B");
    }
    let mut v = b as f64 / 1024.0;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    openexplorer_i18n::decimal(format!("{v:.2} {}", UNITS[u]))
}

/// Where `text` holds the sizes [`format_size`], [`format_size_exact`] and [`format_bytes`]
/// write ("12,5 MB", "512 B", "1.024 bytes", "3,0 MB/s"), as byte ranges: a wrapped line keeps
/// each number with its unit (`El::no_wrap_ranges`), and the text itself stays as written.
pub fn size_spans(text: &str) -> Vec<std::ops::Range<usize>> {
    const UNITS: [&str; 8] = ["bytes", "byte", "KB", "MB", "GB", "TB", "PB", "B"];
    let b = text.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let starts = b[i].is_ascii_digit() && (i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'.' || b[i - 1] == b','));
        if !starts {
            i += 1;
            continue;
        }
        // The number, with its decimal point and thousands separators.
        let mut j = i;
        while j < b.len() && (b[j].is_ascii_digit() || ((b[j] == b'.' || b[j] == b',') && b.get(j + 1).is_some_and(u8::is_ascii_digit))) {
            j += 1;
        }
        let unit = (b.get(j) == Some(&b' '))
            .then(|| UNITS.iter().find(|u| text[j + 1..].starts_with(**u) && !b.get(j + 1 + u.len()).is_some_and(u8::is_ascii_alphanumeric)))
            .flatten();
        match unit {
            Some(u) => {
                let mut end = j + 1 + u.len();
                if text[end..].starts_with("/s") {
                    end += 2;
                }
                spans.push(i..end);
                i = end;
            }
            None => i = j,
        }
    }
    spans
}

/// Local date and time including seconds: `"17/08/2021 16:59:23"`.
pub fn format_time_secs(t: SystemTime) -> String {
    chrono::DateTime::<chrono::Local>::from(t).format("%d/%m/%Y %H:%M:%S").to_string()
}

/// `Option<SystemTime>` as signed milliseconds since 1970 for the disk cache: serde's own
/// `SystemTime` format can't hold a time before 1970, and Drive has files dated far earlier.
mod unix_ms {
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(t: &Option<SystemTime>, s: S) -> Result<S::Ok, S::Error> {
        let ms = t.map(|t| match t.duration_since(UNIX_EPOCH) {
            Ok(d) => d.as_millis() as i64,
            Err(e) => -(e.duration().as_millis() as i64),
        });
        match ms {
            Some(ms) => s.serialize_some(&ms),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<SystemTime>, D::Error> {
        Ok(Option::<i64>::deserialize(d)?.and_then(|ms| {
            let span = Duration::from_millis(ms.unsigned_abs());
            if ms >= 0 { UNIX_EPOCH.checked_add(span) } else { UNIX_EPOCH.checked_sub(span) }
        }))
    }
}

/// What a `/` in a Drive name shows as: U+FF0F, the full-width solidus. It looks like one but
/// separates nothing, in an address or on the computer (where a name can't hold `/`), as in
/// Air Explorer. Drive keeps the `/`.
pub const NAME_SLASH: char = '／';

/// A name as the app shows it, in lists, paths, dialogs and names given on the computer: each
/// `/` as [`NAME_SLASH`] (only Drive names have one).
pub fn shown(name: &str) -> String {
    name.replace('/', &NAME_SLASH.to_string())
}

/// What separates the folders of a place as the app writes it out ("Servidor\Pasta\item" in the
/// transfers): the system's own, `\` on Windows and `/` on macOS and Linux.
pub const SHOWN_SEP: &str = if cfg!(windows) { "\\" } else { "/" };

/// A name typed over a shown one, as Drive gets it: each [`NAME_SLASH`] back to `/`.
pub fn typed(name: &str) -> String {
    name.replace(NAME_SLASH, "/")
}

/// One step of a location's path, and where clicking it goes.
pub struct Crumb {
    pub label: String,
    pub to: Location,
}

/// The clickable path of a location: `C:\ › Users › Ana`, `ana@gmail.com › Meu Drive › Fotos`.
pub fn crumbs(loc: &Location) -> Vec<Crumb> {
    match loc {
        Location::Computer => vec![Crumb { label: t!("common.this_pc").into(), to: Location::Computer }],
        Location::Local(dir) if let Some((server, share)) = crate::network::unc(dir) => {
            use crate::network::{is_wsl, server_path, share_path};
            let label = if is_wsl(&server) { "Linux".to_string() } else { format!(r"\\{server}") };
            let mut out = vec![Crumb { label, to: Location::Local(server_path(&server)) }];
            if share.is_empty() {
                return out;
            }
            let mut at = share_path(&server, &share);
            out.push(Crumb { label: share, to: Location::Local(at.clone()) });
            for c in dir.strip_prefix(&at).map(|r| r.components().collect::<Vec<_>>()).unwrap_or_default() {
                at.push(c);
                out.push(Crumb { label: c.as_os_str().to_string_lossy().into_owned(), to: Location::Local(at.clone()) });
            }
            out
        }
        Location::Local(dir) => {
            let mut at = PathBuf::new();
            dir.components()
                .filter_map(|c| {
                    match c {
                        std::path::Component::Prefix(_) => {
                            at.push(c.as_os_str());
                            at.push(std::path::MAIN_SEPARATOR_STR);
                            return Some(Crumb { label: at.display().to_string(), to: Location::Local(at.clone()) });
                        }
                        std::path::Component::RootDir => {
                            if at.as_os_str().is_empty() {
                                at.push("/");
                                return Some(Crumb { label: "/".into(), to: Location::Local(at.clone()) });
                            }
                            return None;
                        }
                        _ => at.push(c.as_os_str()),
                    }
                    Some(Crumb { label: c.as_os_str().to_string_lossy().into_owned(), to: Location::Local(at.clone()) })
                })
                .collect()
        }
        // The folder searched, then the search.
        Location::Found(f) => {
            let mut out = f.within.as_ref().map(|w| crumbs(&Location::Local(w.clone()))).unwrap_or_default();
            out.push(Crumb { label: tr!("common.text_in_place", text = f.text, place = f.place), to: loc.clone() });
            out
        }
        Location::Mock(segs) => std::iter::once(Crumb { label: t!("common.simulated_drive").into(), to: Location::Mock(Vec::new()) })
            .chain((0..segs.len()).map(|i| Crumb { label: segs[i].clone(), to: Location::Mock(segs[..=i].to_vec()) }))
            .collect(),
        Location::Drive { email, space, path } => {
            let mut out = vec![Crumb { label: email.clone(), to: Location::drive(email.clone(), Space::MyDrive) }];
            if let Space::Shared { .. } = space {
                out.push(Crumb { label: t!("model.shared_drives").into(), to: Location::drive(email.clone(), Space::SharedDrives) });
            }
            let label = match space {
                Space::Search(q) => tr!("common.text_in_place", text = q.text, place = q.place),
                _ => shown(space.label()),
            };
            out.push(Crumb { label, to: Location::drive(email.clone(), space.clone()) });
            for i in 0..path.len() {
                out.push(Crumb { label: shown(&path[i].1), to: Location::Drive { email: email.clone(), space: space.clone(), path: path[..=i].to_vec() } });
            }
            out
        }
        Location::DriveSearch(q) => vec![Crumb {
            label: tr!("model.text_in_all_accounts", text = q.text),
            to: loc.clone(),
        }],
        Location::Server { server, path, find } => {
            let at = |path: &[String]| Location::Server { server: server.clone(), path: path.to_vec(), find: None };
            let mut out = match server.base.as_deref().filter(|_| server.protocol == openexplorer_remote::Protocol::Crypt) {
                // An encrypted folder: the path down to it where it's kept, its step its own.
                Some(base) => {
                    let mut out = crumbs(&Location::Server { server: Box::new(base.clone()), path: server.base_path.clone(), find: None });
                    out.pop();
                    out
                }
                None => Vec::new(),
            };
            out.push(Crumb { label: server.name.clone(), to: at(&[]) });
            for i in 0..path.len() {
                out.push(Crumb { label: path[i].clone(), to: at(&path[..=i]) });
            }
            if let Some(text) = find {
                let place = path.last().unwrap_or(&server.name);
                out.push(Crumb { label: tr!("common.text_in_place", text, place), to: loc.clone() });
            }
            out
        }
    }
}

/// What kind of drive a letter is, as Windows reports it without touching the media.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriveKind {
    Fixed,
    Removable,
    Network,
    Optical,
    /// Only Windows' answer about a drive makes it: elsewhere every disk is `Fixed`.
    #[cfg_attr(not(windows), allow(dead_code))]
    Other,
}

impl DriveKind {
    pub fn label(self, letter: &str) -> String {
        match self {
            DriveKind::Fixed => tr!("model.local_disk_letter", letter),
            DriveKind::Removable => tr!("model.removable_disk_letter", letter),
            DriveKind::Network => tr!("model.network_drive_letter", letter),
            DriveKind::Optical => tr!("model.dvd_drive_letter", letter),
            DriveKind::Other => tr!("model.drive_letter", letter),
        }
    }
}

/// The kind of drive `dir` is on. Answers from Windows' own records, so it doesn't wait on a
/// slow network share or an empty DVD drive.
pub fn drive_kind(dir: &Path) -> DriveKind {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let Some(std::path::Component::Prefix(prefix)) = dir.components().next() else { return DriveKind::Other };
        let mut root = prefix.as_os_str().to_os_string();
        root.push("\\");
        let wide: Vec<u16> = root.encode_wide().chain([0]).collect();
        // SAFETY: a NUL-terminated path.
        // The DRIVE_* values of GetDriveTypeW: 2 removable, 3 fixed, 4 remote, 5 CD-ROM, 6 RAM disk.
        match unsafe { windows_sys::Win32::Storage::FileSystem::GetDriveTypeW(wide.as_ptr()) } {
            2 => DriveKind::Removable,
            3 | 6 => DriveKind::Fixed,
            4 => DriveKind::Network,
            5 => DriveKind::Optical,
            _ => DriveKind::Other,
        }
    }
    #[cfg(not(windows))]
    {
        let _ = dir;
        DriveKind::Fixed
    }
}

/// Free bytes on the disk holding `dir`, for the status bar. Only asked of fixed disks on
/// Windows, as it runs on the window's thread: on a network share (and on Linux and macOS,
/// where any folder may be a network mount) it could block the window for as long as the
/// server takes to answer.
pub fn free_space(dir: &Path) -> Option<u64> {
    if !cfg!(windows) || drive_kind(dir) != DriveKind::Fixed {
        return None;
    }
    crate::mounts::space(dir).map(|s| s.free)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str) -> Entry {
        Entry { id: name.into(), name: name.into(), is_dir: false, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None }
    }

    /// The sizes the app writes are found whole in a sentence, in either language's digits;
    /// numbers that aren't sizes, and units glued to a word, aren't.
    #[test]
    fn sizes_are_found_whole_in_text() {
        let found = |t: &str| size_spans(t).into_iter().map(|r| t[r].to_string()).collect::<Vec<_>>();
        assert_eq!(found("12,5 MB de 300 MB enviados, 4 partes"), ["12,5 MB", "300 MB"]);
        assert_eq!(found("1.5 GB (1,610,612,736 bytes) at 3.0 MB/s"), ["1.5 GB", "1,610,612,736 bytes", "3.0 MB/s"]);
        assert_eq!(found("512 B free, v2 BETA, 3 MBit, 10 files"), ["512 B"]);
        let text = format!("{} e {}", format_size(5 * 1024 * 1024), format_bytes(1024));
        // format_bytes writes two: the rounded size and the exact count.
        assert_eq!(size_spans(&text).len(), 3, "{text}");
    }

    /// A letter mounted while the app runs (here with `subst`) is in the next reading.
    /// Ignored: it mounts a drive on the computer it runs on.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn a_drive_mounted_later_is_read() {
        let before = crate::mounts::list();
        let letter = (b'D'..=b'Z').rev().map(|c| c as char).find(|c| !before.iter().any(|(d, _)| d.to_string_lossy().starts_with(*c))).expect("no free letter");
        let dir = std::env::temp_dir().join("openexplorer-subst-test");
        std::fs::create_dir_all(&dir).unwrap();
        let ok = std::process::Command::new("subst").arg(format!("{letter}:")).arg(&dir).status().unwrap().success();
        assert!(ok, "subst failed");
        let root = PathBuf::from(format!("{letter}:\\"));
        let after = crate::mounts::list();
        let _ = std::process::Command::new("subst").arg(format!("{letter}:")).arg("/d").status();
        assert!(after.iter().any(|(d, _)| *d == root), "{letter}: not in {after:?}");
        assert!(!crate::mounts::list().iter().any(|(d, _)| *d == root));
    }

    /// Pages merged in one by one end in the order a full sort gives, for every column and
    /// direction, folders first.
    #[test]
    fn pages_merge_into_the_sorted_order() {
        let mut seed = 7u64;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            seed >> 33
        };
        let pages: Vec<Vec<Entry>> = (0..6)
            .map(|_| {
                (0..50)
                    .map(|_| {
                        let n = next();
                        let ext = ["txt", "pdf", "mkv"][(n % 3) as usize];
                        Entry { is_dir: n % 7 == 0, size: Some(n % 5), modified: Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(n % 11)), ..file(&format!("item {} {}.{ext}", n % 40, n)) }
                    })
                    .collect()
            })
            .collect();
        for col in [SortCol::Name, SortCol::Size, SortCol::Modified, SortCol::Kind] {
            for asc in [true, false] {
                let mut merged = Pane::new(Location::Local("C:\\".into()));
                merged.sort = (col, asc);
                for page in &pages {
                    merged.append_entries(page.clone());
                }
                let mut whole = Pane::new(Location::Local("C:\\".into()));
                whole.sort = (col, asc);
                whole.entries = pages.concat();
                whole.sort_entries();
                let names = |p: &Pane| p.entries.iter().map(|e| e.id.clone()).collect::<Vec<_>>();
                assert_eq!(names(&merged), names(&whole), "{col:?} {asc}");
            }
        }
    }

    /// The UI thread's share of a big search: 110 pages of a thousand results, in no order,
    /// each added to the pane as it lands.
    /// `cargo test -p openexplorer --release absorbing_a_big_search -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn absorbing_a_big_search() {
        let mut pane = Pane::new(Location::Local("C:\\".into()));
        let mut seed = 12345u64;
        let mut name = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            format!("Episódio {} - Anime {}.mkv", seed >> 54, (seed >> 20) % 100_000)
        };
        let t = std::time::Instant::now();
        let mut worst = std::time::Duration::ZERO;
        for _ in 0..110 {
            let page: Vec<Entry> = (0..1000).map(|_| file(&name())).collect();
            let p = std::time::Instant::now();
            pane.append_entries(page);
            worst = worst.max(p.elapsed());
        }
        println!("{} itens em {:.0} ms, pior página {:.1} ms", pane.entries.len(), t.elapsed().as_secs_f64() * 1000.0, worst.as_secs_f64() * 1000.0);
    }

    #[test]
    fn kinds_come_from_the_extension_or_google_mime() {
        assert_eq!(file("photo_2025.JPG").kind(), Kind::Image);
        assert_eq!(file("photo_2025.JPG").kind_label(), "Arquivo JPG");
        assert_eq!(file("IMG_2041.HEIC").kind(), Kind::Image);
        assert_eq!(file("photo.heif").kind(), Kind::Image);
        assert_eq!(file("render.exr").kind(), Kind::Image);
        assert_eq!(file("Life.Is.Beautiful.mkv").kind(), Kind::Video);
        assert_eq!(file("Assinantes Plex").kind_label(), "Arquivo");
        assert_eq!(file(".bashrc").kind_label(), "Arquivo");
        let doc = Entry { mime: Some("application/vnd.google-apps.spreadsheet".into()), ..file("Planilha sem título") };
        assert_eq!((doc.kind(), doc.kind_label().as_str()), (Kind::Sheet, "Planilha Google"));
        let dir = Entry { is_dir: true, ..file("Fotos") };
        assert_eq!(dir.kind_label(), "Pasta de arquivos");
    }

    #[test]
    fn sorting_by_kind_keeps_folders_first_then_groups_types() {
        let mut p = Pane::new(Location::Mock(Vec::new()));
        p.set_entries(Ok(["b.png", "a.pdf", "c.png", "z.pdf"].map(file).into_iter().chain([Entry { is_dir: true, ..file("Fotos") }]).collect()));
        p.sort = (SortCol::Kind, true);
        p.sort_entries();
        let names: Vec<&str> = p.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["Fotos", "a.pdf", "z.pdf", "b.png", "c.png"]);
        p.sort = (SortCol::Kind, false);
        p.sort_entries();
        let names: Vec<&str> = p.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["Fotos", "c.png", "b.png", "z.pdf", "a.pdf"]);
    }

    #[test]
    fn long_dates_and_byte_counts_read_as_in_windows() {
        use chrono::TimeZone;
        let t: SystemTime = chrono::Local.with_ymd_and_hms(2023, 2, 10, 20, 19, 35).unwrap().into();
        assert_eq!(format_long(t), "sexta-feira, 10 de fevereiro de 2023 20:19:35");
        assert_eq!(format_bytes(1_553_451_055), "1,45 GB (1.553.451.055 bytes)");
        assert_eq!(format_bytes(512), "512 bytes");
    }

    #[test]
    fn crumbs_lead_back_to_each_step() {
        let c = crumbs(&Location::Drive {
            email: "a@b".into(),
            space: Space::Shared { id: "0A".into(), name: "Equipe".into() },
            path: vec![("f1".into(), "Fotos".into()), ("f2".into(), "2026".into())],
        });
        let labels: Vec<&str> = c.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(labels, ["a@b", "Drives compartilhados", "Equipe", "Fotos", "2026"]);
        assert!(matches!(&c[3].to, Location::Drive { path, .. } if path.len() == 1));
        // A folder opened from Com estrela leads back to the list it came from.
        let c = crumbs(&Location::Drive { email: "a@b".into(), space: Space::Starred, path: vec![("f1".into(), "Fotos".into())] });
        let labels: Vec<&str> = c.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(labels, ["a@b", "Com estrela", "Fotos"]);
        assert_eq!(c[1].to, Location::drive("a@b", Space::Starred));
        let p = Pane::new(Location::Drive { email: "a@b".into(), space: Space::Trash, path: vec![("f1".into(), "Velha".into())] });
        assert_eq!(p.title(), "Lixeira/Velha");
        #[cfg(windows)]
        {
            let c = crumbs(&Location::Local(PathBuf::from(r"C:\Users\Ana")));
            let labels: Vec<&str> = c.iter().map(|c| c.label.as_str()).collect();
            assert_eq!(labels, [r"C:\", "Users", "Ana"]);
            assert_eq!(c[1].to, Location::Local(PathBuf::from(r"C:\Users")));
        }
    }

    #[test]
    fn hidden_entries_follow_show_hidden() {
        let dir = std::env::temp_dir().join(format!("oe-hidden-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".segredo")).unwrap();
        std::fs::write(dir.join("visivel.txt"), "oi").unwrap();
        std::fs::write(dir.join(".oculto"), "x").unwrap();
        let names = |show: bool| -> Vec<String> {
            let mut v: Vec<String> = read_local(&dir, show).unwrap().into_iter().map(|e| e.name).collect();
            v.sort();
            v
        };
        assert_eq!(names(false), ["visivel.txt"]);
        assert_eq!(names(true), [".oculto", ".segredo", "visivel.txt"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn grid_sizes_grow_stop_by_stop_and_only_grid_is_a_grid() {
        assert_eq!(ViewMode::default(), ViewMode::Details);
        let tiles: Vec<(f32, f32, f32)> = (0..ViewMode::GRID_STOPS as u8).map(|i| ViewMode::Grid(i).tile_metrics()).collect();
        assert_eq!(tiles[0], (96.0, 102.0, 48.0));
        assert_eq!(tiles[2], (128.0, 152.0, 96.0));
        assert_eq!(tiles[4], (236.0, 268.0, 200.0));
        assert_eq!(tiles.iter().map(|t| t.2).collect::<Vec<_>>(), [48.0, 64.0, 96.0, 144.0, 200.0]);
        assert!(tiles.windows(2).all(|w| w[0].0 < w[1].0 && w[0].1 < w[1].1), "{tiles:?}");
        assert!(ViewMode::Grid(0).is_grid() && ViewMode::Grid(4).is_grid());
        assert!(!ViewMode::List.is_grid());
        assert!(!ViewMode::Details.is_grid());
        assert!(ViewMode::Grid(0).shows_thumbnails());
        assert!(ViewMode::Grid(2).shows_thumbnails());
        assert!(ViewMode::Grid(4).shows_thumbnails());
        assert!(!ViewMode::Cards(2).shows_thumbnails());
        assert!(!ViewMode::List.shows_thumbnails());
        assert!(!ViewMode::Details.shows_thumbnails());
        assert!(!ViewMode::Tiles.shows_thumbnails());
        assert_eq!(ViewMode::Grid(0).thumbnail_px(), 48);
        assert_eq!(ViewMode::Grid(2).thumbnail_px(), 96);
        assert_eq!(ViewMode::Grid(4).thumbnail_px(), 200);
    }

    #[test]
    fn cards_grow_stop_by_stop_and_keep_their_three_lines() {
        let cards: Vec<(f32, f32, f32)> = (0..ViewMode::GRID_STOPS as u8).map(|i| ViewMode::Cards(i).tile_metrics()).collect();
        assert_eq!(cards.iter().map(|t| t.2).collect::<Vec<_>>(), [32.0, 40.0, 48.0, 64.0, 96.0]);
        assert_eq!((cards[0].0, cards[4].0), (240.0, 340.0));
        assert!(cards.windows(2).all(|w| w[0].0 < w[1].0 && w[0].1 <= w[1].1), "{cards:?}");
        // The icon or the three lines (58 pt), and 8 pt above and below.
        assert!(cards.iter().all(|t| t.1 >= t.2.max(58.0) + 16.0), "{cards:?}");
        assert!(ViewMode::Cards(3).is_tiled() && ViewMode::Grid(0).is_tiled() && !ViewMode::Cards(3).is_grid());
        assert!(!ViewMode::List.is_tiled() && !ViewMode::Details.is_tiled());
        assert_eq!((ViewMode::Cards(1).stop(), ViewMode::Grid(4).stop(), ViewMode::Details.stop()), (Some(1), Some(4), None));
        assert_eq!((ViewMode::Cards(1).at_stop(3), ViewMode::Grid(1).at_stop(9), ViewMode::List.at_stop(2)), (ViewMode::Cards(3), ViewMode::Grid(4), ViewMode::List));
    }

    #[test]
    fn drive_search_results_sort_by_location_and_show_title_and_crumbs() {
        let loc = Location::DriveSearch(Box::new(DriveSearch { text: "batman".into() }));
        assert!(loc.is_drive_search());
        assert!(!Location::drive("a@b", Space::MyDrive).is_drive_search());
        let search_one = Location::drive("a@b", Space::Search(Box::new(Search {
            text: "batman".into(),
            within: openexplorer_gdrive::search::Within::Everything,
            place: "todo o Drive".into(),
        })));
        assert!(search_one.is_drive_search());

        let with_origin = |id: &str, label: &str, is_dir: bool| Entry {
            id: id.into(),
            name: id.into(),
            is_dir,
            size: None,
            modified: None,
            target: None,
            mime: None,
            md5: None,
            starred: false,
            drive_origin: Some(Box::new(DriveOrigin {
                email: "a@b".into(),
                shared_drive: None,
                owned_by_me: true,
                label: label.into(),
            })),
        };

        let mut p = Pane::new(loc.clone());
        assert_eq!(p.title(), "“batman” em todas as contas");
        assert_eq!(crumbs(&loc).len(), 1);
        assert_eq!(crumbs(&loc)[0].label, "“batman” em todas as contas");

        p.sort = (SortCol::Kind, true);
        p.set_entries(Ok(vec![
            with_origin("f1", "Zebra", false),
            with_origin("f2", "Alfa", false),
            with_origin("d1", "Zebra", true),
        ]));
        let ids: Vec<&str> = p.entries.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["d1", "f2", "f1"]);

        p.append_entries(vec![with_origin("f3", "Meio", false)]);
        let ids: Vec<&str> = p.entries.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["d1", "f2", "f3", "f1"]);
    }

    #[test]
    #[ignore = "benchmark"]
    fn read_local_cost() {
        let dir = std::env::temp_dir().join(format!("oe-bench-read-local-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for d in 0..200 {
            std::fs::create_dir(dir.join(format!("dir_{d:03}"))).unwrap();
        }
        for i in 0..5_000 {
            std::fs::write(dir.join(format!("file_{i:04}.txt")), b"x").unwrap();
        }
        // Warm up OS directory cache once.
        let _ = read_local(&dir, true).unwrap();
        let mut samples = Vec::with_capacity(9);
        let mut count = 0;
        for _ in 0..9 {
            let t = std::time::Instant::now();
            count = read_local(&dir, true).unwrap().len();
            samples.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        let _ = std::fs::remove_dir_all(&dir);
        samples.sort_by(f64::total_cmp);
        println!("read_local_cost: {count} entries, {:.2} ms best, {:.2} ms median of 9", samples[0], samples[4]);
        assert_eq!(count, 5_200);
    }

    fn bench_entries_50k() -> Vec<Entry> {
        let exts = ["jpg", "mp4", "pdf", "rs", "zip", "png", "txt", "mkv", "docx", "xlsx"];
        let bases = ["Foto_Férias", "relatório", "IMG", "Arquivo", "Vídeo", "planilha", "nota", "Backup", "Cópia", "módulo"];
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let now = SystemTime::now();
        (0..50_000usize)
            .map(|i| {
                let r = next();
                let is_dir = i % 10 == 0;
                let base = bases[(r as usize) % bases.len()];
                let name = if is_dir {
                    format!("{base} {}", r % 10_000)
                } else {
                    let ext = exts[((r >> 8) as usize) % exts.len()];
                    format!("{base}_{}.{ext}", r % 50_000)
                };
                Entry {
                    id: name.clone(),
                    name,
                    is_dir,
                    size: if is_dir { None } else { Some(r % 50_000_000) },
                    modified: Some(now - Duration::from_secs(r % 10_000_000)),
                    target: None,
                    mime: None,
                    md5: None,
                    starred: false,
                    drive_origin: None,
                }
            })
            .collect()
    }

    #[test]
    #[ignore = "benchmark"]
    fn sort_entries_cost() {
        let template = bench_entries_50k();
        let loc = Location::Local(PathBuf::from("C:\\bench"));
        for col in [SortCol::Name, SortCol::Size, SortCol::Modified, SortCol::Kind] {
            // Warm up once.
            let mut warm = template.clone();
            sort_entries(&loc, (col, true), &mut warm);
            let mut samples = Vec::with_capacity(9);
            for round in 0..9u64 {
                let mut data = template.clone();
                // Deterministic Fisher-Yates shuffle so we never sort already-sorted data.
                let mut s = 0x1234_5678_9abc_def0u64.wrapping_add(round.wrapping_mul(0x9e37_79b9));
                for i in (1..data.len()).rev() {
                    s ^= s << 13;
                    s ^= s >> 7;
                    s ^= s << 17;
                    let j = (s as usize) % (i + 1);
                    data.swap(i, j);
                }
                let t = std::time::Instant::now();
                sort_entries(&loc, (col, true), &mut data);
                samples.push(t.elapsed().as_secs_f64() * 1000.0);
                std::hint::black_box(&data);
            }
            samples.sort_by(f64::total_cmp);
            println!("sort_entries_cost ({col:?}): 50000 items, {:.2} ms best, {:.2} ms median of 9", samples[0], samples[4]);
        }
    }

    #[test]
    #[ignore = "benchmark"]
    fn entry_ext_kind_cost() {
        let data = bench_entries_50k();
        // Warm up once.
        let mut acc = 0usize;
        for e in &data {
            acc += e.kind() as usize + e.kind_label().len();
        }
        let mut samples = Vec::with_capacity(9);
        for _ in 0..9 {
            let t = std::time::Instant::now();
            let mut s = 0usize;
            for e in &data {
                s += e.kind() as usize + e.kind_label().len();
            }
            samples.push(t.elapsed().as_secs_f64() * 1000.0);
            acc = acc.wrapping_add(s);
        }
        samples.sort_by(f64::total_cmp);
        println!("entry_ext_kind_cost: 50000 items, {:.2} ms best, {:.2} ms median of 9 (acc={})", samples[0], samples[4], std::hint::black_box(acc));
    }

    #[test]
    fn read_local_each_matches_std_read_dir() {
        let dir = std::env::temp_dir().join(format!("oe-read-local-parity-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::create_dir_all(dir.join(".dotdir")).unwrap();
        std::fs::write(dir.join("hello.txt"), b"hello world").unwrap();
        std::fs::write(dir.join("empty.bin"), b"").unwrap();
        std::fs::write(dir.join(".dotfile"), b"secret").unwrap();
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, SetFileAttributesW};
            let hidden = dir.join("win_hidden.txt");
            std::fs::write(&hidden, b"hidden").unwrap();
            let wide: Vec<u16> = hidden.as_os_str().encode_wide().chain([0]).collect();
            unsafe {
                SetFileAttributesW(wide.as_ptr(), FILE_ATTRIBUTE_HIDDEN);
            }
        }
        let collect = |show_hidden: bool, via_std: bool| {
            let mut out = Vec::new();
            let res = if via_std {
                read_local_each_std(&dir, show_hidden, &mut |e, link| out.push((e, link)))
            } else {
                read_local_each(&dir, show_hidden, |e, link| out.push((e, link)))
            };
            res.unwrap();
            out.sort_by(|a, b| a.0.name.cmp(&b.0.name));
            out
        };
        for show_hidden in [false, true] {
            let a = collect(show_hidden, false);
            let b = collect(show_hidden, true);
            assert_eq!(a, b, "mismatch for show_hidden={show_hidden}");
        }
        let empty = dir.join("sub");
        assert!(read_local(&empty, true).unwrap().is_empty());
        assert!(read_local(&dir.join("does_not_exist"), true).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn natural_sort_keys_match_rune_natural_cmp() {
        let base_names = [
            "file1.txt", "file2.txt", "file10.txt", "file02.txt", "file002.txt", "file00010.txt",
            "FILE2.TXT", "File10.txt", "a.pdf", "á.pdf", "à.pdf", "â.pdf", "ã.pdf", "A.pdf", "Á.pdf",
            "c.doc", "ç.doc", "Ç.doc", "e.rs", "é.rs", "ê.rs", "i.jpg", "í.jpg", "o.png", "ó.png",
            "ô.png", "õ.png", "u.zip", "ú.zip", "ä.txt", "ö.txt", "ü.txt", "ß.txt", "ss.txt",
            "a_b.txt", "a-b.txt", "a b.txt", "a.b.txt", "a(1).txt", "a(2).txt", "a(10).txt",
            "9999999999999999999999999.bin", "9999999999999999999999998.bin", "10000000000000000000000000.bin",
            "日本語.txt", "中文.txt", "한국어.txt", "😀.txt", "🎉.txt", "item", "item.txt", "item 2",
        ];
        let now = SystemTime::now();
        let entries_tpl: Vec<Entry> = (0..520usize)
            .map(|i| {
                let name = if i < base_names.len() {
                    base_names[i].to_string()
                } else {
                    format!("{}_{}", base_names[i % base_names.len()], i)
                };
                let is_dir = i % 7 == 0;
                Entry {
                    id: format!("id-{i}"),
                    name,
                    is_dir,
                    size: if is_dir { None } else { Some((i as u64 % 5) * 1024) },
                    modified: Some(now - Duration::from_secs((i as u64 % 6) * 3600)),
                    target: None,
                    mime: None,
                    md5: None,
                    starred: false,
                    drive_origin: None,
                }
            })
            .collect();
        let loc = Location::Local(PathBuf::from("C:\\sort-parity"));
        for col in [SortCol::Name, SortCol::Kind, SortCol::Size, SortCol::Modified] {
            for asc in [true, false] {
                let mut fast = entries_tpl.clone();
                assert!(sort_entries_win(&loc, col, asc, &mut fast));

                let mut reference = entries_tpl.clone();
                if col == SortCol::Kind {
                    let found = loc.finds();
                    let mut keyed: Vec<(String, Entry)> = std::mem::take(&mut reference)
                        .into_iter()
                        .map(|e| (kind_key(found, &e), e))
                        .collect();
                    keyed.sort_by(|(ka, a), (kb, b)| order(asc, a, b, ka.cmp(kb)));
                    reference = keyed.into_iter().map(|(_, e)| e).collect();
                } else {
                    reference.sort_by(|a, b| order(asc, a, b, by_column(col, a, b)));
                }
                let fast_ids: Vec<(&str, &str)> = fast.iter().map(|e| (e.id.as_str(), e.name.as_str())).collect();
                let ref_ids: Vec<(&str, &str)> = reference.iter().map(|e| (e.id.as_str(), e.name.as_str())).collect();
                assert_eq!(fast_ids, ref_ids, "mismatch for col={col:?} asc={asc}");
            }
        }
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "benchmark"]
    fn read_local_windows_cost() {
        for path in [r"C:\Windows\System32", r"C:\Windows\WinSxS"] {
            let dir = Path::new(path);
            let mut warm = 0usize;
            read_local_each(dir, true, |_, _| warm += 1).unwrap();
            read_local_each_std(dir, true, &mut |_, _| warm += 1).unwrap();
            let mut win_ms = Vec::with_capacity(9);
            let mut std_ms = Vec::with_capacity(9);
            let (mut win_n, mut std_n) = (0usize, 0usize);
            for r in 0..9 {
                let first_win = r % 2 == 0;
                for is_win in [first_win, !first_win] {
                    let mut n = 0usize;
                    let t = std::time::Instant::now();
                    if is_win {
                        read_local_each(dir, true, |_, _| n += 1).unwrap();
                        win_ms.push(t.elapsed().as_secs_f64() * 1000.0);
                        win_n = n;
                    } else {
                        read_local_each_std(dir, true, &mut |_, _| n += 1).unwrap();
                        std_ms.push(t.elapsed().as_secs_f64() * 1000.0);
                        std_n = n;
                    }
                }
            }
            win_ms.sort_by(f64::total_cmp);
            std_ms.sort_by(f64::total_cmp);
            println!("read_local_windows_cost {path}: win {win_n} entries {:.2} ms (best {:.2}) vs std {std_n} entries {:.2} ms (best {:.2}) [warm={warm}]", win_ms[4], win_ms[0], std_ms[4], std_ms[0]);
        }
    }
}
