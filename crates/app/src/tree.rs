//! The tree beside each pane, as in Air Explorer and Explorer's navigation pane: Área de
//! Trabalho, holding the desktop's folders, the user's folders, the home folder, Este
//! Computador with its disks, Linux with WSL's distributions and Rede with the computers on the
//! network and their shared folders; then each Google Drive account with Meu Drive, its shared
//! drives and Drive's lists; then the simulated drive.
//!
//! A folder's arrow opens it. Its folders are read the first time it opens (from the disk on a
//! thread, or from Drive) and kept, and refreshed whenever a pane lists that folder. Each pane
//! opens its own tree down to the folder it shows and marks it.
//!
//! The tree is one Tab stop and goes by keyboard as a WAI-ARIA tree does: the arrows move a
//! highlighted row (opening and closing nodes sideways), Home and End reach the ends, Enter and
//! Space go where a click goes, and typing a name's first letters jumps to it (see [`key`]).

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use openexplorer_i18n::{t, tn};
use rune::{Icon, Key, KeyEvent, Tx};

use crate::model::{DriveKind, Entry, Location, Space, shown};
use crate::network::{self, WSL, is_wsl, server_path, share_path};
use crate::places::Places;
use crate::sysicons::IconKey;
use crate::tree_bookmarks::{BookmarkLocation, PinnedDriveSpace, PinnedFolder, RecentFile};
use crate::{Msg, State, background, drive_task, icons};

/// Which node: also what its folders are kept by.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum NodeId {
    /// A quick-access special folder in `Places` (Desktop, Documents, Downloads, etc.).
    Place(PathBuf),
    Computer,
    /// Rede: the computers on the network (each a `Local` node, `\\servidor`).
    Network,
    /// A disk under `Storage`: goes there, doesn't open in the tree (`This PC`'s does).
    Disk(PathBuf),
    /// Collapsible `Clouds & Servers` drawer under `Storage`.
    CloudsGroup,
    /// WSL's distributions, `\\wsl.localhost`.
    Linux,
    Local(PathBuf),
    Account(String),
    /// In an account: `"root"` (Meu Drive), `"shared-drives"`, `"view:…"` for Drive's lists,
    /// else a folder's or a shared drive's id.
    Drive(String, String),
    /// The simulated drive's folders, from its top.
    Mock(Vec<String>),
    /// A server added, by id, and its folders from its root.
    Server(String, Vec<String>),
    /// A pinned folder entry by bookmark id.
    Pinned(String),
    /// Collapsible row for recently opened files.
    RecentGroup,
    /// A recent file entry by bookmark id.
    Recent(String),
}

impl NodeId {
    /// Its row's key, unique in a pane's tree.
    pub fn key(&self) -> String {
        match self {
            NodeId::Place(p) => format!("pl:{}", p.display()),
            NodeId::Computer => "computer".into(),
            NodeId::Network => "network".into(),
            NodeId::Disk(p) => format!("dr:{}", p.display()),
            NodeId::CloudsGroup => "clouds-group".into(),
            NodeId::Linux => "linux".into(),
            NodeId::Local(p) => format!("l:{}", p.display()),
            NodeId::Account(e) => format!("a:{e}"),
            NodeId::Drive(e, id) => format!("d:{e}:{id}"),
            NodeId::Mock(segs) => format!("m:{}", segs.join("/")),
            NodeId::Server(id, segs) => format!("s:{id}:{}", segs.join("/")),
            NodeId::Pinned(id) => format!("pin:{id}"),
            NodeId::RecentGroup => "recent-group".into(),
            NodeId::Recent(id) => format!("rec:{id}"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Node {
    pub id: NodeId,
    pub label: String,
    /// Windows' icon, when there's one to ask for; else `fallback`.
    pub icon: Option<IconKey>,
    pub fallback: &'static Icon,
    /// Where a click goes; `None` for Este Computador, which only opens and closes.
    pub to: Option<Location>,
    /// Whether it may hold folders: it has an arrow.
    pub opens: bool,
}

/// A node's folders as the tree knows them.
#[derive(Clone)]
pub enum Kids {
    /// Not asked for yet.
    Unknown,
    Loading,
    Ready(Vec<Node>),
    Failed(String),
}

#[derive(Default)]
pub struct Tree {
    /// Folders read so far, of the nodes whose folders aren't known without asking.
    kids: HashMap<NodeId, Kids>,
    /// Each pane's open nodes.
    pub(crate) open: [HashSet<NodeId>; crate::layout::MAX_PANES],
    /// Bumped on every change to what the trees show, so the view skips re-reading its rows.
    pub version: u64,
    /// Per pane: bring the node of the folder shown into view once it's in the tree.
    follow: [bool; crate::layout::MAX_PANES],
    /// Rede's computers, by name: those the network search found, those of the network drives,
    /// and those reached by address this session.
    servers: Vec<String>,
    /// Rede was searched, and the search is still going.
    searched: bool,
    searching: bool,
    /// Per pane: the row the keyboard is on, by its line's key.
    cursor: [Option<String>; crate::layout::MAX_PANES],
    /// Per pane: the letters typed to jump to a row, and when the last one came (app clock).
    typed: [(String, f64); crate::layout::MAX_PANES],
    /// Per pane: whether the tree has keyboard focus, so its row under the keyboard shows a ring.
    pub focused: [bool; crate::layout::MAX_PANES],
}

/// A row of a pane's tree.
pub enum Line {
    Section {
        section: crate::sidebar::SidebarSection,
        label: &'static str,
        count: usize,
        collapsed: bool,
        show_customize: bool,
        primary_customize: bool,
        divider: bool,
    },
    Divider {
        key: String,
    },
    Node {
        /// Unique in the tree: a folder that shows twice (e.g. a disk under Storage and under
        /// This PC) gets its id's key, then that key and `#2`.
        key: String,
        depth: usize,
        node: Box<Node>,
        open: bool,
        /// Opened and holds no folders: no arrow.
        empty: bool,
        /// The node of the folder the pane shows.
        on: bool,
        /// A bar under its name (a disk under Storage, an account whose service reports a
        /// quota): a taller row.
        meter: bool,
    },
    /// Under an open node whose folders are on their way (`loading`), or failed.
    Note { key: String, depth: usize, text: String, loading: bool },
}

/// How tall a row with a bar under its name is, as Explorer's Storage rows.
pub const METER_ROW_H: f32 = 30.0;

/// How tall a section header row is in the tree (`Places`, `Storage`, `Tests`).
pub const HEADING_H: f32 = 24.0;

/// How tall a thin divider row is between unheaded sections.
pub const SECTION_DIVIDER_H: f32 = 9.0;

/// The line at `y` points down the tree's rows, which aren't all one height.
pub fn line_at(lines: &[Line], y: f32) -> Option<&Line> {
    let mut bottom = 0.0;
    lines.iter().find(|l| {
        bottom += l.height();
        y < bottom
    })
}

impl Line {
    /// How tall the row is.
    pub fn height(&self) -> f32 {
        match self {
            Line::Section { divider, .. } => HEADING_H + if *divider { SECTION_DIVIDER_H } else { 0.0 },
            Line::Divider { .. } => SECTION_DIVIDER_H,
            Line::Node { meter: true, .. } => METER_ROW_H,
            _ => crate::ROW_H,
        }
    }

    pub fn key(&self) -> String {
        match self {
            Line::Section { section, .. } => format!("sec:{}", section.key()),
            Line::Divider { key } => key.clone(),
            Line::Node { key, .. } | Line::Note { key, .. } => key.clone(),
        }
    }
}

impl Tree {
    /// `This PC` and `Clouds & Servers` start collapsed by default; connected accounts inside
    /// `Clouds & Servers` start expanded so opening the drawer shows their spaces right away.
    pub fn new(accounts: impl IntoIterator<Item = String>) -> Tree {
        let open: HashSet<NodeId> = accounts.into_iter().map(NodeId::Account).collect();
        Tree { open: std::array::from_fn(|_| open.clone()), ..Tree::default() }
    }

    /// A newly connected account shows open.
    pub fn account_added(&mut self, email: &str) {
        for open in &mut self.open {
            open.insert(NodeId::Account(email.to_string()));
        }
        self.version += 1;
    }

    /// Drops what the trees read and opened of a disconnected account, so connecting it again
    /// reads its folders afresh.
    pub fn forget(&mut self, email: &str) {
        let of = |id: &NodeId| matches!(id, NodeId::Account(e) | NodeId::Drive(e, _) if e == email);
        self.kids.retain(|id, _| !of(id));
        for open in &mut self.open {
            open.retain(|id| !of(id));
        }
        self.version += 1;
    }

    /// Drops what the trees read and opened of a server changed or removed.
    pub fn server_changed(&mut self, id: &str) {
        let of = |n: &NodeId| matches!(n, NodeId::Server(s, _) if s == id);
        self.kids.retain(|n, _| !of(n));
        for open in &mut self.open {
            open.retain(|n| !of(n));
        }
        self.version += 1;
    }

    /// A newly connected MEGA account shows open, with its three areas.
    pub fn server_opened(&mut self, id: &str) {
        for open in &mut self.open {
            open.insert(NodeId::Server(id.to_string(), Vec::new()));
        }
        self.version += 1;
    }

    /// Adds a computer to Rede, unless it's there by another spelling.
    fn saw_server(&mut self, server: &str) {
        if !self.servers.iter().any(|s| s.eq_ignore_ascii_case(server)) {
            self.servers.push(server.to_string());
            self.version += 1;
        }
    }

    /// A computer's name as Rede spells it ("NAS" for a typed `\\nas`), so they're one node.
    fn spelled(&self, server: &str) -> String {
        self.servers.iter().find(|s| s.eq_ignore_ascii_case(server)).cloned().unwrap_or_else(|| server.to_string())
    }
}

/// The cloud accounts left out of Este Computador's Clouds, by the Accounts hub's key
/// (`gdrive:<e-mail>`, `srv:<id>`): the user unticks Show in Drives on an account. Every
/// account shows until then. Kept in `drives.json` under the config folder.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct DrivesShown {
    pub hidden: Vec<String>,
}

impl DrivesShown {
    fn file() -> PathBuf {
        openexplorer_gdrive::config_dir().join("drives.json")
    }

    /// The choices saved; in tests none, never written (as [`crate::settings::Settings`]).
    pub fn load() -> DrivesShown {
        if cfg!(test) {
            return DrivesShown::default();
        }
        std::fs::read(Self::file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    /// Whether the account of hub key `key` shows under Clouds.
    pub fn shows(&self, key: &str) -> bool {
        !self.hidden.iter().any(|k| k == key)
    }

    /// Show in Drives, ticked or unticked on the account of hub key `key`; saved at once.
    pub fn flip(&mut self, key: &str) {
        if self.shows(key) {
            self.hidden.push(key.to_string());
        } else {
            self.hidden.retain(|k| k != key);
        }
        if cfg!(test) {
            return;
        }
        let Ok(text) = serde_json::to_vec_pretty(self) else { return };
        let _ = std::fs::create_dir_all(openexplorer_gdrive::config_dir());
        let _ = std::fs::write(Self::file(), text);
    }
}

/// The Accounts hub's key of an account's node in the tree: a Google account, or a cloud or
/// server account (not an encrypted folder's top); `None` for any other node.
pub fn account_key(s: &State, id: &NodeId) -> Option<String> {
    match id {
        NodeId::Account(email) => Some(format!("gdrive:{email}")),
        NodeId::Server(id, path) if path.is_empty() && s.servers.list.iter().any(|sv| &sv.id == id && !crate::servers::is_encrypted(sv)) => Some(format!("srv:{id}")),
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------------
// Nodes

fn place_node(path: PathBuf, label: String, fallback: &'static Icon) -> Node {
    Node {
        id: NodeId::Place(path.clone()),
        label,
        icon: Some(IconKey::Path(path.clone())),
        fallback,
        to: Some(Location::Local(path)),
        opens: false,
    }
}

fn place_nodes(s: &State) -> Vec<Node> {
    let fold = |p: &Path| -> String {
        let normalized: PathBuf = p.components().collect();
        let text = normalized.to_string_lossy();
        if crate::ops::IGNORES_CASE { text.to_lowercase() } else { text.into_owned() }
    };
    let mut seen: HashSet<String> = s
        .bookmarks
        .pinned
        .iter()
        .filter_map(|pin| match &pin.target {
            BookmarkLocation::Local { path } => Some(fold(path)),
            _ => None,
        })
        .collect();
    let mut out = Vec::new();
    if let Some((path, label)) = &s.places.desktop
        && seen.insert(fold(path))
    {
        out.push(place_node(path.clone(), label.clone(), &icons::DESKTOP));
    }
    for (path, label) in &s.places.user {
        if seen.insert(fold(path)) {
            out.push(place_node(path.clone(), label.clone(), &icons::FOLDER));
        }
    }
    out
}

/// All `Places` entries (user-pinned folders and OS quick-access shortcuts) in the user's
/// customized order (`SidebarConfig::places_order`).
pub(crate) fn ordered_place_nodes(s: &State) -> Vec<(String, Node)> {
    let os_places = place_nodes(s);
    let mut items = Vec::with_capacity(s.bookmarks.pinned.len() + os_places.len());
    for pin in &s.bookmarks.pinned {
        let node = pinned_node(s, pin);
        if let Some(key) = crate::sidebar::place_item_key(&node.id) {
            items.push((key, node));
        }
    }
    for node in os_places {
        if let Some(key) = crate::sidebar::place_item_key(&node.id) {
            items.push((key, node));
        }
    }
    s.settings.sidebar.order_places(items)
}

fn computer_node() -> Node {
    Node { id: NodeId::Computer, label: t!("common.this_pc").into(), icon: Some(IconKey::Computer), fallback: &icons::COMPUTER, to: Some(Location::Computer), opens: true }
}

/// A disk under Storage, named as Explorer names it; its bar shows its free space.
fn drives_disk_node(s: &State, path: &Path, kind: DriveKind) -> Node {
    let label = disk_name(s, path, kind);
    Node { id: NodeId::Disk(path.to_path_buf()), label, icon: Some(IconKey::Path(path.to_path_buf())), fallback: &icons::DISK, to: Some(Location::Local(path.to_path_buf())), opens: false }
}

fn clouds_group_node() -> Node {
    Node {
        id: NodeId::CloudsGroup,
        label: t!("sidebar.clouds_and_servers").into(),
        icon: None,
        fallback: &icons::CLOUD,
        to: None,
        opens: true,
    }
}

fn network_node() -> Node {
    Node { id: NodeId::Network, label: t!("tree.network").into(), icon: None, fallback: &icons::NETWORK, to: None, opens: true }
}

fn linux_node() -> Node {
    Node { id: NodeId::Linux, label: "Linux".into(), icon: None, fallback: &icons::LINUX, to: Some(Location::Local(server_path(WSL))), opens: true }
}

/// A computer on the network, `\\servidor`, which holds its shared folders. Windows' icon for
/// it would ask the computer, so it's the app's own.
fn server_node(server: &str) -> Node {
    let path = server_path(server);
    Node { id: NodeId::Local(path.clone()), label: server.into(), icon: None, fallback: &icons::COMPUTER, to: Some(Location::Local(path)), opens: true }
}

/// A folder on the computer, a shared folder or a distribution: one of the user's folders by
/// its Windows name and icon, any other by its own name.
fn local_node(places: &Places, path: PathBuf) -> Node {
    let (label, icon, fallback): (String, Option<IconKey>, &'static Icon) = match places.name_of(&path) {
        Some(name) => (name.to_string(), Some(IconKey::Path(path.clone())), &icons::FOLDER),
        None => {
            let label = network::name(&path).unwrap_or_else(|| path.display().to_string());
            match network::unc(&path) {
                Some((server, _)) if is_wsl(&server) && path.parent().is_none() => (label, None, &icons::LINUX),
                _ => (label, Some(IconKey::Folder), &icons::FOLDER),
            }
        }
    };
    Node { id: NodeId::Local(path.clone()), label, icon, fallback, to: Some(Location::Local(path)), opens: true }
}

/// A disk's name as Explorer has it ("Disco Local (C:)", "AltMount (\\server) (X:)"), once
/// the system said it, else by its kind.
pub fn disk_name(s: &State, path: &Path, kind: DriveKind) -> String {
    s.drive_names.get(path).cloned().unwrap_or_else(|| crate::mounts::fallback_name(path, kind))
}

/// A disk, named as Explorer names it.
fn disk_node(s: &State, path: &Path, kind: DriveKind) -> Node {
    let label = disk_name(s, path, kind);
    Node { id: NodeId::Local(path.to_path_buf()), label, icon: Some(IconKey::Path(path.to_path_buf())), fallback: &icons::DISK, to: Some(Location::Local(path.to_path_buf())), opens: true }
}

fn account_node(email: &str) -> Node {
    Node { id: NodeId::Account(email.into()), label: email.into(), icon: None, fallback: &icons::PROVIDER_GDRIVE, to: Some(Location::drive(email, Space::MyDrive)), opens: true }
}

/// One of an account's spaces: Meu Drive and Drives compartilhados open; Drive's lists don't.
fn space_node(email: &str, space: Space) -> Node {
    let (id, fallback, icon, opens): (&str, &'static Icon, Option<IconKey>, bool) = match space {
        Space::MyDrive => ("root", &icons::FOLDER, Some(IconKey::Folder), true),
        Space::SharedDrives => ("shared-drives", &icons::FOLDER, Some(IconKey::Folder), true),
        Space::SharedWithMe => ("view:shared-with-me", &icons::SHARED_WITH_ME, None, false),
        Space::Starred => ("view:starred", &icons::STAR, None, false),
        Space::Recent => ("view:recent", &icons::RECENT, None, false),
        Space::Trash => ("view:trash", &icons::TRASH, None, false),
        Space::Shared { .. } | Space::Search(_) => unreachable!("not one of an account's spaces"),
    };
    Node { id: NodeId::Drive(email.into(), id.into()), label: space.label().into(), icon, fallback, to: Some(Location::drive(email, space)), opens }
}

fn shared_drive_node(email: &str, id: String, name: String) -> Node {
    let label = shown(&name);
    Node { id: NodeId::Drive(email.into(), id.clone()), label, icon: Some(IconKey::Folder), fallback: &icons::FOLDER, to: Some(Location::drive(email, Space::Shared { id, name })), opens: true }
}

/// The last folder of a Drive location (`path` not empty).
fn drive_folder_node(email: &str, space: Space, path: Vec<(String, String)>) -> Node {
    let (id, name) = path.last().cloned().unwrap_or_default();
    let to = Location::Drive { email: email.into(), space, path };
    Node { id: NodeId::Drive(email.into(), id), label: shown(&name), icon: Some(IconKey::Folder), fallback: &icons::FOLDER, to: Some(to), opens: true }
}

fn mock_node(segs: Vec<String>) -> Node {
    let (label, fallback): (String, &'static Icon) = match segs.last() {
        Some(name) => (name.clone(), &icons::FOLDER),
        None => (t!("common.simulated_drive").into(), &icons::LAB),
    };
    let icon = (!segs.is_empty()).then_some(IconKey::Folder);
    Node { id: NodeId::Mock(segs.clone()), label, icon, fallback, to: Some(Location::Mock(segs)), opens: true }
}

/// A server's folder at `path` under its root; the server itself with an empty `path`.
fn remote_node(server: &openexplorer_remote::Server, path: Vec<String>) -> Node {
    let (label, icon, fallback): (String, Option<IconKey>, &'static Icon) = match path.last() {
        // A MEGA account's Rubbish Bin and Incoming shares, with icons of their own.
        Some(name) if server.is_mega() && path.len() == 1 && crate::mega::area_of(&path) == Some(openexplorer_mega::Area::Rubbish) => (name.clone(), None, &icons::TRASH),
        Some(name) if server.is_mega() && path.len() == 1 && crate::mega::area_of(&path) == Some(openexplorer_mega::Area::Incoming) => (name.clone(), None, &icons::SHARED_WITH_ME),
        Some(name) if crate::onedrive::bin_node(server, &path) || crate::box_cloud::bin_node(server, &path) => (name.clone(), None, &icons::TRASH),
        Some(name) => (name.clone(), Some(IconKey::Folder), &icons::FOLDER),
        // An encrypted folder's top, where the folder that holds it would be.
        None if crate::servers::is_encrypted(server) => (server.name.clone(), None, &icons::FOLDER_LOCK),
        None => (server.name.clone(), None, crate::servers::Provider::of_server(server).icon()),
    };
    let to = crate::servers::folder(server, path.clone());
    // A OneDrive or Box Trash folder's items don't open.
    let opens = !crate::onedrive::bin_node(server, &path) && !crate::box_cloud::bin_node(server, &path);
    Node { id: NodeId::Server(server.id.clone(), path), label, icon, fallback, to: Some(to), opens }
}

/// `nodes`, each folder holding an encrypted folder standing as that encrypted folder's top:
/// a click opens it, and its folders are the encrypted folder's.
fn with_encrypted(list: &[openexplorer_remote::Server], nodes: Vec<Node>) -> Vec<Node> {
    nodes
        .into_iter()
        .map(|n| match &n.id {
            NodeId::Server(id, path) => crate::encrypted::at(list, id, path).map_or(n, |f| remote_node(f, Vec::new())),
            _ => n,
        })
        .collect()
}

fn recent_group_node() -> Node {
    Node {
        id: NodeId::RecentGroup,
        label: t!("tree.recent").into(),
        icon: None,
        fallback: &icons::M_CLOCK,
        to: None,
        opens: true,
    }
}

pub fn resolve_bookmark_location(s: &State, target: &BookmarkLocation) -> Option<Location> {
    match target {
        BookmarkLocation::Local { path } => Some(Location::Local(path.clone())),
        BookmarkLocation::Drive { email, space, item_id, path_names } => {
            if !s.accounts.iter().any(|a| a.email == *email) {
                return None;
            }
            let target_space = match space {
                PinnedDriveSpace::MyDrive => Space::MyDrive,
                PinnedDriveSpace::Shared { drive_id, drive_name } => Space::Shared {
                    id: drive_id.clone(),
                    name: drive_name.clone(),
                },
                PinnedDriveSpace::SharedWithMe => Space::SharedWithMe,
            };
            let is_space_root = item_id.is_empty()
                || matches!(space, PinnedDriveSpace::Shared { drive_id, .. } if drive_id == item_id);
            if is_space_root {
                Some(Location::drive(email, target_space))
            } else {
                let name = path_names.last().cloned().unwrap_or_default();
                Some(Location::Drive {
                    email: email.clone(),
                    space: target_space,
                    path: vec![(item_id.clone(), name)],
                })
            }
        }
        BookmarkLocation::Server { server_id, path, .. } => {
            let sv = s.servers.list.iter().find(|sv| sv.id == *server_id)?;
            Some(crate::servers::folder(sv, path.clone()))
        }
        BookmarkLocation::Mock { path } => Some(Location::Mock(path.clone())),
    }
}

fn pinned_node(s: &State, pin: &PinnedFolder) -> Node {
    let to = resolve_bookmark_location(s, &pin.target);
    let icon = match &pin.target {
        BookmarkLocation::Local { path }
            if s.places.name_of(path).is_some() || s.local_drives.iter().any(|(d, _)| d == path) =>
        {
            Some(IconKey::Path(path.clone()))
        }
        _ => Some(IconKey::Folder),
    };
    Node {
        id: NodeId::Pinned(pin.id.clone()),
        label: pin.label.clone(),
        icon,
        fallback: &icons::FOLDER,
        to,
        opens: false,
    }
}

fn recent_node(rec: &RecentFile) -> Node {
    Node {
        id: NodeId::Recent(rec.id.clone()),
        label: rec.name.clone(),
        icon: None,
        fallback: &icons::FILE,
        to: None,
        opens: false,
    }
}

fn bookmark_path_text(s: &State, target: &BookmarkLocation) -> String {
    match target {
        BookmarkLocation::Server { .. } => resolve_bookmark_location(s, target)
            .map(|loc| crate::servers::address_text(&loc))
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| target.display_path()),
        BookmarkLocation::Drive { .. } => target.display_path(),
        BookmarkLocation::Local { .. } | BookmarkLocation::Mock { .. } => resolve_bookmark_location(s, target)
            .map(|loc| crate::address::text(&loc))
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| target.display_path()),
    }
}

pub fn node_path_text(s: &State, node: &Node) -> Option<String> {
    match &node.id {
        NodeId::CloudsGroup | NodeId::RecentGroup | NodeId::Computer | NodeId::Network => None,
        NodeId::Pinned(id) => s.bookmarks.pinned_by_id(id).map(|pin| bookmark_path_text(s, &pin.target)),
        NodeId::Recent(id) => s.bookmarks.recent_by_id(id).map(|rec| bookmark_path_text(s, &rec.target)),
        _ => node.to.as_ref().map(crate::address::text).filter(|text| !text.is_empty()),
    }
}

pub fn open_pinned_in_new_tab(s: &mut State, p: usize, id: &str, tx: &mut Tx) {
    let Some(pin) = s.bookmarks.pinned_by_id(id).cloned() else { return };
    match &pin.target {
        BookmarkLocation::Local { path } if !path.is_dir() => {
            crate::actions::open_pinned(s, p, id, tx);
        }
        BookmarkLocation::Drive { email, space, item_id, .. } => {
            if !s.accounts.iter().any(|a| a.email == *email) {
                crate::actions::open_pinned(s, p, id, tx);
                return;
            }
            let target_space = match space {
                PinnedDriveSpace::MyDrive => Space::MyDrive,
                PinnedDriveSpace::Shared { drive_id, drive_name } => Space::Shared {
                    id: drive_id.clone(),
                    name: drive_name.clone(),
                },
                PinnedDriveSpace::SharedWithMe => Space::SharedWithMe,
            };
            let is_space_root = item_id.is_empty()
                || matches!(space, PinnedDriveSpace::Shared { drive_id, .. } if drive_id == item_id);
            crate::tabs::open_new_tab(s, p, Location::drive(email, target_space));
            if is_space_root {
                crate::actions::clear_bookmark_missing(s, id);
            } else {
                crate::actions::open_pinned(s, p, id, tx);
            }
        }
        BookmarkLocation::Server { server_id, .. } if !s.servers.list.iter().any(|sv| sv.id == *server_id) => {
            crate::actions::open_pinned(s, p, id, tx);
        }
        _ => {
            if let Some(to) = resolve_bookmark_location(s, &pin.target) {
                crate::tabs::open_new_tab(s, p, to);
            }
        }
    }
}

fn sorted(mut nodes: Vec<Node>) -> Vec<Node> {
    nodes.sort_by(|a, b| rune_kit::natural_cmp(&a.label.to_lowercase(), &b.label.to_lowercase()));
    nodes
}

// ---------------------------------------------------------------------------------------------
// Folders of a node

/// A node's folders: worked out at once where nothing is read (Este Computador, an account,
/// the simulated drive), else as kept (borrowed, not copied, as the tree redraws often).
fn kids_of<'a>(s: &'a State, node: &Node) -> Cow<'a, Kids> {
    Cow::Owned(match &node.id {
        NodeId::Computer => Kids::Ready(s.local_drives.iter().map(|(d, kind)| disk_node(s, d, *kind)).collect()),
        NodeId::Linux => Kids::Ready(s.places.wsl.iter().map(|d| local_node(&s.places, share_path(WSL, d))).collect()),
        NodeId::Network if !s.tree.searched => Kids::Unknown,
        NodeId::Network => Kids::Ready(sorted(s.tree.servers.iter().map(|sv| server_node(sv)).collect())),
        NodeId::CloudsGroup => {
            let mut nodes: Vec<Node> = s.accounts.iter().map(|a| account_node(&a.email)).collect();
            for sv in s.servers.list.iter().filter(|sv| !crate::servers::is_encrypted(sv)) {
                nodes.push(remote_node(sv, Vec::new()));
            }
            Kids::Ready(nodes)
        }
        NodeId::Account(email) => Kids::Ready([Space::MyDrive, Space::SharedDrives, Space::SharedWithMe, Space::Starred, Space::Recent, Space::Trash].into_iter().map(|sp| space_node(email, sp)).collect()),
        NodeId::Mock(segs) => Kids::Ready(sorted(s.mock.list(segs).into_iter().filter(|e| e.is_dir).map(|e| mock_node(segs.iter().cloned().chain([e.name]).collect())).collect())),
        NodeId::RecentGroup => Kids::Ready(s.bookmarks.displayed_recent().iter().map(recent_node).collect()),
        id => return s.tree.kids.get(id).map_or(Cow::Owned(Kids::Unknown), Cow::Borrowed),
    })
}

/// Asks for `node`'s folders if they aren't known yet: the disk's on a thread, Drive's through
/// the account.
fn load(s: &mut State, node: &Node) {
    if !matches!(*kids_of(s, node), Kids::Unknown) {
        return;
    }
    let id = node.id.clone();
    // Folders read from disk or a server follow Exibir arquivos ocultos: an answer read with the
    // setting since changed is dropped (see `arrived`).
    let hidden = matches!(node.id, NodeId::Local(_) | NodeId::Server(..)).then_some(s.settings.show_hidden);
    let done = {
        let id = id.clone();
        move |result| Msg::TreeKids { id, hidden, result }
    };
    match (&node.id, node.to.clone()) {
        (NodeId::Network, _) => return search_network(s),
        (NodeId::Local(path), _) => {
            let (places, path, show_hidden) = (s.places.clone(), path.clone(), s.settings.show_hidden);
            background(s, move |emit| emit(done(crate::catch_panic(t!("tree.read_the_folders"), || local_kids(&places, &path, show_hidden)))));
        }
        (NodeId::Drive(email, _), Some(Location::Drive { space, path, .. })) => {
            // The folder's last listing, kept for the panes (this session's or on disk), shows
            // at once; Drive is asked behind it, and a failure leaves it showing.
            let kept = node.to.as_ref().and_then(crate::cache::key).and_then(|k| s.cache.get(&k)).map(|l| {
                let dirs = l.entries.iter().filter(|e| e.is_dir);
                let nodes: Vec<Node> = match &space {
                    Space::SharedDrives => dirs.map(|e| shared_drive_node(email, e.id.clone(), e.name.clone())).collect(),
                    _ => dirs.map(|e| drive_folder_node(email, space.clone(), extend(&path, opened(e), &e.name))).collect(),
                };
                sorted(nodes)
            });
            let done = match kept {
                Some(nodes) => {
                    s.tree.kids.insert(id.clone(), Kids::Ready(nodes.clone()));
                    s.tree.version += 1;
                    let id = id.clone();
                    Box::new(move |result: Result<Vec<Node>, String>| Msg::TreeKids { id, hidden, result: result.or(Ok(nodes)) }) as Box<dyn FnOnce(Result<Vec<Node>, String>) -> Msg + Send>
                }
                None => Box::new(done),
            };
            let shown = matches!(s.tree.kids.get(&id), Some(Kids::Ready(_)));
            let (email2, space2) = (email.clone(), space.clone());
            let work = move |d: &openexplorer_gdrive::Drive| -> Result<Vec<Node>, String> {
                if space2 == Space::SharedDrives {
                    return Ok(sorted(d.shared_drives()?.into_iter().map(|sd| shared_drive_node(&email2, sd.id, sd.name)).collect()));
                }
                let (parent, shared) = match (&space2, path.last()) {
                    (Space::Shared { id, .. }, last) => (last.map_or(id.clone(), |(f, _)| f.clone()), Some(id.clone())),
                    (_, Some((f, _))) => (f.clone(), None),
                    (_, None) => ("root".to_string(), None),
                };
                let folders = d.folders(&parent, shared.as_deref())?;
                Ok(sorted(folders.into_iter().map(|f| drive_folder_node(&email2, space2.clone(), extend(&path, &f.target.unwrap_or(f.id), &f.name))).collect()))
            };
            drive_task(s, &email.clone(), t!("tree.read_the_drive_folders"), work, done);
            if shown {
                return;
            }
        }
        (NodeId::Server(_, path), Some(Location::Server { server, .. })) => {
            let (pool, server, path, show_hidden) = (s.servers.pool.clone(), server.clone(), path.clone(), s.settings.show_hidden);
            let nodes = |server: &openexplorer_remote::Server, path: &[String], names: Vec<String>| sorted(names.into_iter().map(|n| remote_node(server, extend_segs(path, &n))).collect());
            // A cloud account's kept listing shows at once; the folder is listed behind it, and
            // replaces it only when that works.
            let kept = crate::accounts::kept_folders(&server, &path, show_hidden);
            let shown = kept.is_some();
            if let Some(names) = kept {
                s.tree.kids.insert(id.clone(), Kids::Ready(with_encrypted(&s.servers.list, nodes(&server, &path, names))));
                s.tree.version += 1;
            }
            background(s, move |emit| {
                let result = crate::catch_panic(t!("tree.read_the_servers_folders"), || crate::servers::folders(&pool, &server, &path, show_hidden));
                if shown && result.is_err() {
                    return;
                }
                emit(done(result.map(|names| nodes(&server, &path, names))));
            });
            if shown {
                return;
            }
        }
        _ => return,
    }
    s.tree.kids.insert(id, Kids::Loading);
    s.tree.version += 1;
}

/// Looks for Rede's computers: the network drives' at once, then those the network answers
/// for, which takes up to half a minute. Those found join the ones known; none leave.
fn search_network(s: &mut State) {
    if s.tree.searching {
        return;
    }
    s.tree.searched = true;
    s.tree.searching = true;
    s.tree.version += 1;
    let drives = s.local_drives.clone();
    background(s, move |emit| {
        emit(Msg::Servers { found: network::mapped_servers(&drives), done: false });
        let found = crate::catch_panic(t!("tree.look_for_computers_on_the"), || Ok(network::computers())).unwrap_or_default();
        emit(Msg::Servers { found, done: true });
    });
}

/// Computers the network search found.
pub fn servers_found(s: &mut State, found: Vec<String>, done: bool) {
    for server in found {
        s.tree.saw_server(&server);
    }
    if done {
        s.tree.searching = false;
    }
    s.tree.version += 1;
}

fn extend_segs(path: &[String], name: &str) -> Vec<String> {
    path.iter().cloned().chain([name.to_string()]).collect()
}

fn extend(path: &[(String, String)], id: &str, name: &str) -> Vec<(String, String)> {
    path.iter().cloned().chain([(id.to_string(), name.to_string())]).collect()
}

fn local_kids(places: &Places, dir: &Path, show_hidden: bool) -> Result<Vec<Node>, String> {
    let folders = subfolders(dir, show_hidden).map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(sorted(folders.into_iter().map(|p| local_node(places, p)).collect()))
}

/// The folders in `dir` (links to folders included). The listing already says which entries
/// are folders; only a link is looked up, so a folder of thousands of files costs no more.
fn folders_in(dir: &Path, show_hidden: bool) -> std::io::Result<Vec<PathBuf>> {
    let folder = |e: &std::fs::DirEntry| {
        if !e.file_type().is_ok_and(|t| t.is_dir() || (t.is_symlink() && e.path().is_dir())) {
            return false;
        }
        if show_hidden {
            return true;
        }
        let name = e.file_name().to_string_lossy().into_owned();
        !crate::model::is_hidden(&name, e.metadata().ok().as_ref())
    };
    Ok(std::fs::read_dir(dir)?.filter_map(Result::ok).filter(folder).map(|e| e.path()).collect())
}

/// The folders in `dir`; in a computer on the network, its shared folders.
fn subfolders(dir: &Path, show_hidden: bool) -> std::io::Result<Vec<PathBuf>> {
    if let Some((server, share)) = network::unc(dir)
        && share.is_empty()
    {
        return Ok(network::shares(&server)?.into_iter().map(|name| share_path(&server, &name)).collect());
    }
    folders_in(dir, show_hidden)
}

/// Takes in what changed in `email`'s Drive (see `watch`): the folder lists a changed folder
/// now sits in or sat in, and the list of shared drives when one changed, are dropped, and
/// read again where a tree has them open. `root` is Meu Drive's real id, which changes use.
pub fn drive_changed(s: &mut State, email: &str, changes: &[openexplorer_gdrive::Change], root: Option<&str>) {
    let mut stale: HashSet<String> = HashSet::new();
    // Which of the account's lists hold each folder, looked up once rather than per change.
    let mut holders: HashMap<&str, Vec<&str>> = HashMap::new();
    for (id, kids) in &s.tree.kids {
        if let (NodeId::Drive(e, folder), Kids::Ready(nodes)) = (id, kids)
            && e == email
        {
            for n in nodes {
                if let NodeId::Drive(_, k) = &n.id {
                    holders.entry(k.as_str()).or_default().push(folder.as_str());
                }
            }
        }
    }
    for c in changes {
        if c.drive {
            stale.insert("shared-drives".into());
            continue;
        }
        // The tree lists folders only; something gone for good may have been one.
        if c.file.as_ref().is_some_and(|f| !f.is_dir) {
            continue;
        }
        if !c.trashed {
            stale.extend(c.parents.iter().map(|p| if Some(p.as_str()) == root { "root".to_string() } else { p.clone() }));
        }
        stale.extend(holders.get(c.file_id.as_str()).into_iter().flatten().map(|f| f.to_string()));
    }
    let stale: Vec<NodeId> = stale.into_iter().map(|f| NodeId::Drive(email.to_string(), f)).filter(|id| s.tree.kids.contains_key(id)).collect();
    if stale.is_empty() {
        return;
    }
    // The nodes to read again, found before their lists are dropped.
    let opened: HashSet<&NodeId> = s.tree.open.iter().flatten().collect();
    let again: Vec<Node> = stale
        .iter()
        .filter(|id| opened.contains(id))
        .filter_map(|id| match id {
            NodeId::Drive(_, f) if f == "root" => Some(space_node(email, Space::MyDrive)),
            NodeId::Drive(_, f) if f == "shared-drives" => Some(space_node(email, Space::SharedDrives)),
            _ => s.tree.kids.values().find_map(|k| match k {
                Kids::Ready(nodes) => nodes.iter().find(|n| n.id == *id).cloned(),
                _ => None,
            }),
        })
        .collect();
    for id in &stale {
        s.tree.kids.remove(id);
    }
    s.tree.version += 1;
    for node in again {
        load(s, &node);
    }
}

/// Takes in what changed in a MEGA account (see `mega::tick`): the folders of server `id` that
/// `stale` says may differ are dropped, and read again where a tree has them open.
pub fn server_folders_changed(s: &mut State, id: &str, stale: &dyn Fn(&[String]) -> bool) {
    let gone: Vec<Vec<String>> = s.tree.kids.keys().filter_map(|n| match n {
        NodeId::Server(sid, segs) if sid == id && stale(segs) => Some(segs.clone()),
        _ => None,
    }).collect();
    if gone.is_empty() {
        return;
    }
    let opened: HashSet<NodeId> = s.tree.open.iter().flatten().cloned().collect();
    for segs in &gone {
        s.tree.kids.remove(&NodeId::Server(id.to_string(), segs.clone()));
    }
    s.tree.version += 1;
    let Some(server) = s.servers.list.iter().find(|sv| sv.id == id).cloned() else { return };
    for segs in gone {
        if opened.contains(&NodeId::Server(id.to_string(), segs.clone())) {
            load(s, &remote_node(&server, segs));
        }
    }
}

/// Reads the disks again and takes them in if they changed; true then.
pub fn read_drives(s: &mut State) -> bool {
    let drives = crate::mounts::list();
    if drives == s.local_drives {
        return false;
    }
    drives_changed(s, drives);
    true
}

/// Takes in the disks as the system now lists them: one mounted joins Este Computador, one
/// removed leaves it. The folders read under a disk that came, went or changed kind are
/// dropped and closed, so one mounted again under the same letter is read anew when opened,
/// its icon too.
pub fn drives_changed(s: &mut State, drives: Vec<(PathBuf, DriveKind)>) {
    let moved: Vec<PathBuf> = s.local_drives.iter().filter(|d| !drives.contains(d)).chain(drives.iter().filter(|d| !s.local_drives.contains(d))).map(|(d, _)| d.clone()).collect();
    let under = |id: &NodeId| matches!(id, NodeId::Local(p) if moved.iter().any(|d| p.starts_with(d)));
    s.tree.kids.retain(|id, _| !under(id));
    for open in &mut s.tree.open {
        open.retain(|id| !under(id));
    }
    // A letter that changed hands shows by its kind until the shell names the new disk, and
    // with an empty bar until its space is read.
    s.drive_names.retain(|d, _| !moved.contains(d));
    s.disk_space.retain(|d, _| !moved.contains(d));
    // The new disk is asked now, not after a read still running for the old one.
    s.space_asking.retain(|d| !moved.contains(d));
    s.local_drives = drives;
    let fixed = fixed_icons(&s.places, &s.local_drives).into_iter().chain(crate::sysicons::home_key());
    s.icons.refix(fixed, moved.into_iter().map(IconKey::Path));
    s.tree.version += 1;
    crate::computer_changed(s);
    read_drive_names(s);
    read_space(s);
}

/// Asks the system for the disks' names in the background (see [`crate::mounts::names`]).
/// One at a time: the shell can hang on a network drive whose server is down, and asking again
/// meanwhile would only leave another thread waiting. Asked while one runs, it runs again after.
pub fn read_drive_names(s: &mut State) {
    if s.names_asking {
        s.names_again = true;
        return;
    }
    s.names_asking = true;
    let drives = s.local_drives.clone();
    background(s, move |emit| emit(Msg::DriveNames(crate::mounts::names(&drives))));
}

/// The disks' names the system gave.
pub fn drive_names(s: &mut State, names: Vec<(PathBuf, String)>) {
    s.names_asking = false;
    if std::mem::take(&mut s.names_again) {
        read_drive_names(s);
    }
    let names: HashMap<PathBuf, String> = names.into_iter().collect();
    // Names read for disks since mounted or removed: the newer reading is on its way.
    let current = names.len() == s.local_drives.len() && s.local_drives.iter().all(|(d, _)| names.contains_key(d));
    if !current || names == s.drive_names {
        return;
    }
    s.drive_names = names;
    s.tree.version += 1;
    crate::computer_changed(s);
}

/// Asks each disk for its size and free space, each on a thread of its own: a network disk
/// whose server is down can wait for long, and mustn't hold the others back. A disk still
/// being asked isn't asked again.
pub fn read_space(s: &mut State) {
    let disks: Vec<PathBuf> = s.local_drives.iter().map(|(d, _)| d.clone()).filter(|d| !s.space_asking.contains(d)).collect();
    for disk in disks {
        s.space_asking.insert(disk.clone());
        background(s, move |emit| {
            let space = crate::mounts::space(&disk);
            emit(Msg::DiskSpace(disk, space));
        });
    }
}

/// A disk's space arrived: its bars in the trees and in Este Computador show it. True when
/// what shows changed.
pub fn space_read(s: &mut State, disk: PathBuf, space: Option<crate::mounts::DiskSpace>) -> bool {
    s.space_asking.remove(&disk);
    // A disk removed meanwhile keeps nothing.
    let space = space.filter(|_| s.local_drives.iter().any(|(d, _)| *d == disk));
    let changed = match space {
        Some(sp) => s.disk_space.insert(disk, sp) != Some(sp),
        None => s.disk_space.remove(&disk).is_some(),
    };
    if changed {
        s.tree.version += 1;
        crate::computer_changed(s);
    }
    changed
}

/// Re-reads open local and server nodes in the tree after `show_hidden` changes.
pub fn refresh_hidden(s: &mut State) {
    s.tree.kids.retain(|id, _| !matches!(id, NodeId::Local(_) | NodeId::Server(..)));
    s.tree.version += 1;
    let opened: HashSet<NodeId> = s.tree.open.iter().flatten().cloned().collect();
    for id in opened {
        match id {
            NodeId::Local(path) => {
                let n = local_node(&s.places, path);
                load(s, &n);
            }
            NodeId::Server(sv_id, segs) => {
                if let Some(sv) = s.servers.list.iter().find(|sv| sv.id == sv_id).cloned() {
                    load(s, &remote_node(&sv, segs));
                }
            }
            _ => {}
        }
    }
}

/// `id`'s folders arrived, read with Exibir arquivos ocultos as `hidden` says (`None` where it
/// doesn't matter). Read before the setting changed, they're dropped: `refresh_hidden` asked for
/// them again.
pub fn arrived(s: &mut State, id: NodeId, hidden: Option<bool>, result: Result<Vec<Node>, String>) {
    if hidden.is_some_and(|h| h != s.settings.show_hidden) {
        return;
    }
    let result = result.map(|nodes| with_encrypted(&s.servers.list, nodes));
    s.tree.kids.insert(id, result.map_or_else(Kids::Failed, Kids::Ready));
    s.tree.version += 1;
}

/// What pane `p`'s complete listing says of its folder's folders: the tree, if it had read
/// them, takes them in, so a folder made, renamed or deleted there shows.
pub fn learn(s: &mut State, p: usize) {
    let pane = &s.panes[p];
    if pane.loading || pane.error.is_some() {
        return;
    }
    let Some(node) = chain(s, &pane.loc).pop() else { return };
    // The simulated drive's folders are read as the tree shows; a renamed one needs new keys.
    if matches!(node.id, NodeId::Mock(_)) {
        s.tree.version += 1;
        return;
    }
    // Linux's distributions, as a listing of `\\wsl.localhost` has them now: one installed or
    // removed since the app started.
    if node.id == NodeId::Linux {
        let mut names: Vec<String> = pane.entries.iter().filter(|e| e.is_dir).map(|e| e.name.clone()).collect();
        names.sort_by_key(|n| n.to_lowercase());
        if names != s.places.wsl {
            s.places.wsl = names;
            s.tree.version += 1;
        }
        return;
    }
    if !matches!(s.tree.kids.get(&node.id), Some(Kids::Ready(_) | Kids::Failed(_))) {
        return;
    }
    let dirs = pane.entries.iter().filter(|e| e.is_dir);
    let kids: Vec<Node> = match (&node.id, &pane.loc) {
        // Under the node's path, which may spell a computer as Rede does rather than as typed.
        (NodeId::Local(at), Location::Local(_)) => dirs.map(|e| local_node(&s.places, at.join(&e.name))).collect(),
        (NodeId::Drive(email, _), Location::Drive { space: Space::SharedDrives, .. }) => dirs.map(|e| shared_drive_node(email, e.id.clone(), e.name.clone())).collect(),
        (NodeId::Drive(email, _), Location::Drive { space, path, .. }) => dirs.map(|e| drive_folder_node(email, space.clone(), extend(path, opened(e), &e.name))).collect(),
        (NodeId::Server(..), Location::Server { server, path, find: None }) => with_encrypted(&s.servers.list, dirs.map(|e| remote_node(server, extend_segs(path, &e.name))).collect()),
        _ => return,
    };
    s.tree.kids.insert(node.id, Kids::Ready(sorted(kids)));
    s.tree.version += 1;
}

/// The app changed what folder `loc` holds and no pane shows it (a folder made, renamed or
/// deleted from the tree's menu): the tree, if it had read its folders, reads them again.
pub fn reread(s: &mut State, loc: &Location) {
    let Some(node) = chain(s, loc).pop() else { return };
    if matches!(node.id, NodeId::Mock(_)) || !matches!(s.tree.kids.get(&node.id), Some(Kids::Ready(_) | Kids::Failed(_))) {
        return;
    }
    s.tree.kids.remove(&node.id);
    s.tree.version += 1;
    if s.tree.open.iter().any(|open| open.contains(&node.id)) {
        load(s, &node);
    }
}

/// The node `loc` shows as in the tree: its name and icon, for a tab.
pub fn node_of(s: &State, loc: &Location) -> Option<Node> {
    chain(s, loc).pop()
}

/// The folder a Drive entry opens: a shortcut's target, else itself.
fn opened(e: &Entry) -> &str {
    e.target.as_deref().unwrap_or(&e.id)
}

// ---------------------------------------------------------------------------------------------
// Opening, following

/// The arrow of `node`: opens it (reading its folders the first time) or closes it.
pub fn toggle(s: &mut State, p: usize, node: &Node) {
    if node.id == NodeId::RecentGroup {
        s.bookmarks.set_recent_collapsed(!s.bookmarks.recent_collapsed);
        s.tree.version += 1;
        return;
    }
    if !s.tree.open[p].remove(&node.id) {
        s.tree.open[p].insert(node.id.clone());
        // Rede looks again each time it opens: a computer may have come on since.
        if node.id == NodeId::Network {
            search_network(s);
        } else {
            load(s, node);
        }
    }
    s.tree.version += 1;
}

/// The nodes from the tree's top down to the one for `loc` (which may not be read yet).
fn chain(s: &State, loc: &Location) -> Vec<Node> {
    match loc {
        Location::Local(path) => local_chain(s, path),
        Location::Computer => vec![computer_node()],
        Location::Found(f) => f.within.as_ref().map(|w| local_chain(s, w)).unwrap_or_default(),
        Location::Mock(segs) => (0..=segs.len()).map(|i| mock_node(segs[..i].to_vec())).collect(),
        Location::DriveSearch(_) => Vec::new(),
        // An encrypted folder hangs where it's kept: the folders down to it, then its own.
        Location::Server { server, path, .. } => {
            let base = server.base.as_deref().filter(|_| crate::servers::is_encrypted(server));
            let prefix = (s.settings.sidebar.group_cloud_accounts && (!crate::servers::is_encrypted(server) || base.is_some())).then(clouds_group_node);
            let above: Vec<Node> = base.map(|b| (0..server.base_path.len()).map(|i| remote_node(b, server.base_path[..i].to_vec())).collect()).unwrap_or_default();
            prefix.into_iter().chain(above).chain((0..=path.len()).map(|i| remote_node(server, path[..i].to_vec()))).collect()
        }
        Location::Drive { email, space, path } => {
            let mut out = Vec::new();
            if s.settings.sidebar.group_cloud_accounts {
                out.push(clouds_group_node());
            }
            out.push(account_node(email));
            match space {
                Space::Search(_) => return out,
                Space::Shared { id, name } => out.extend([space_node(email, Space::SharedDrives), shared_drive_node(email, id.clone(), name.clone())]),
                Space::MyDrive | Space::SharedDrives => out.push(space_node(email, space.clone())),
                // Drive's lists don't open: the list stands for what's opened from it.
                _ => {
                    out.push(space_node(email, space.clone()));
                    return out;
                }
            }
            out.extend((1..=path.len()).map(|i| drive_folder_node(email, space.clone(), path[..i].to_vec())));
            out
        }
    }
}

fn local_chain(s: &State, path: &Path) -> Vec<Node> {
    let places = &s.places;
    // On the network: Rede › the computer (or Linux, for WSL's) › the shared folder › ….
    if let Some((server, share)) = network::unc(path) {
        let mut out = Vec::new();
        let spelled = if is_wsl(&server) {
            out.push(linux_node());
            WSL.to_string()
        } else {
            let spelled = s.tree.spelled(&server);
            out.extend([network_node(), server_node(&spelled)]);
            spelled
        };
        if share.is_empty() {
            return out;
        }
        let mut at = share_path(&spelled, &share);
        out.push(local_node(places, at.clone()));
        for c in path.strip_prefix(share_path(&server, &share)).map(|r| r.components().collect::<Vec<_>>()).unwrap_or_default() {
            at.push(c);
            out.push(local_node(places, at.clone()));
        }
        return out;
    }
    let mut anchors: Vec<(PathBuf, Vec<Node>)> = Vec::new();
    for (d, kind) in &s.local_drives {
        let disk = disk_node(s, d, *kind);
        anchors.push((d.clone(), vec![computer_node(), disk]));
    }
    if anchors.iter().all(|(a, _)| !path.starts_with(a)) {
        if let Some((dir, name)) = &places.desktop {
            anchors.push((dir.clone(), vec![place_node(dir.clone(), name.clone(), &icons::DESKTOP)]));
            for also in &places.desktop_also {
                anchors.push((also.clone(), vec![place_node(dir.clone(), name.clone(), &icons::DESKTOP)]));
            }
        }
        for (dir, name) in &places.user {
            anchors.push((dir.clone(), vec![place_node(dir.clone(), name.clone(), &icons::FOLDER)]));
        }
    }
    // The longest anchor holding `path`, then a node for each folder below it.
    let Some((base, mut out)) = anchors.into_iter().filter(|(a, _)| path.starts_with(a)).max_by_key(|(a, _)| a.components().count()) else { return Vec::new() };
    let mut at = base.clone();
    for c in path.strip_prefix(&base).map(|r| r.components().collect::<Vec<_>>()).unwrap_or_default() {
        at.push(c);
        out.push(local_node(places, at.clone()));
    }
    out
}

/// Opens pane `p`'s tree down to the folder it now shows (reading what's needed on the way)
/// and has the next frames bring that node into view.
pub fn follow(s: &mut State, p: usize) {
    // A computer reached by address shows in Rede, where the network search may not find it.
    if let Location::Local(dir) = &s.panes[p].loc
        && let Some((server, _)) = network::unc(dir)
        && !is_wsl(&server)
    {
        s.tree.saw_server(&server);
    }
    let sb = &s.settings.sidebar;
    let places_shown = sb.is_visible(crate::sidebar::SidebarSection::Places) && !sb.is_collapsed(crate::sidebar::SidebarSection::Places);
    let storage_shown = sb.is_visible(crate::sidebar::SidebarSection::Storage) && !sb.is_collapsed(crate::sidebar::SidebarSection::Storage);
    // Keep `This PC` collapsed when navigating directly to a disk shown in `Storage`, a folder
    // shown directly in `Places`, or `This PC` itself.
    let already_top_level = match &s.panes[p].loc {
        Location::Computer => sb.is_visible(crate::sidebar::SidebarSection::System),
        Location::Local(d) => {
            (storage_shown && s.local_drives.iter().any(|(disk, _)| disk == d))
                || (places_shown && place_nodes(s).iter().any(|n| n.to.as_ref() == Some(&s.panes[p].loc)))
                || (places_shown && s.bookmarks.pinned.iter().any(|pin| resolve_bookmark_location(s, &pin.target).as_ref() == Some(&s.panes[p].loc)))
        }
        loc => places_shown && s.bookmarks.pinned.iter().any(|pin| resolve_bookmark_location(s, &pin.target).as_ref() == Some(loc)),
    };
    let chain = if already_top_level { Vec::new() } else { chain(s, &s.panes[p].loc.clone()) };
    for node in chain.iter().take(chain.len().saturating_sub(1)) {
        if node.opens {
            s.tree.open[p].insert(node.id.clone());
            load(s, node);
        }
    }
    s.tree.follow[p] = true;
    s.tree.version += 1;
}

/// The rows of pane `p`'s tree, as they show in the user's configured section order.
pub fn lines(s: &State, p: usize) -> Vec<Line> {
    use crate::sidebar::SidebarSection;
    let current = chain(s, &s.panes[p].loc).pop().map(|n| n.id);
    let mut w = Walk { s, p, current: current.as_ref(), seen: HashMap::new(), out: Vec::new() };
    let mut rendered_any = false;
    let mut customize_placed = false;
    let mut prev_section: Option<SidebarSection> = None;

    for sec in s.settings.sidebar.normalized_order() {
        if !s.settings.sidebar.is_visible(sec) {
            continue;
        }
        match sec {
            SidebarSection::Places => {
                let ordered = ordered_place_nodes(s);
                let total = ordered.len();
                if total == 0 {
                    continue;
                }
                let collapsed = s.settings.sidebar.is_collapsed(SidebarSection::Places);
                w.out.push(Line::Section {
                    section: SidebarSection::Places,
                    label: t!("sidebar.places"),
                    count: total,
                    collapsed,
                    show_customize: true,
                    primary_customize: !customize_placed,
                    divider: rendered_any,
                });
                customize_placed = true;
                rendered_any = true;
                prev_section = Some(SidebarSection::Places);
                if !collapsed {
                    for (_, node) in ordered {
                        w.node(node, 0);
                    }
                }
            }
            SidebarSection::Recent => {
                if p == crate::layout::PICKER_PANE || s.bookmarks.recent.is_empty() {
                    continue;
                }
                if rendered_any && prev_section != Some(SidebarSection::Places) {
                    w.out.push(Line::Divider { key: "div:recent".into() });
                }
                w.node(recent_group_node(), 0);
                rendered_any = true;
                prev_section = Some(SidebarSection::Recent);
            }
            SidebarSection::Storage => {
                if s.local_drives.is_empty() {
                    continue;
                }
                let collapsed = s.settings.sidebar.is_collapsed(SidebarSection::Storage);
                w.out.push(Line::Section {
                    section: SidebarSection::Storage,
                    label: t!("sidebar.storage"),
                    count: s.local_drives.len(),
                    collapsed,
                    show_customize: true,
                    primary_customize: !customize_placed,
                    divider: rendered_any,
                });
                customize_placed = true;
                rendered_any = true;
                prev_section = Some(SidebarSection::Storage);
                if !collapsed {
                    for (d, kind) in &s.local_drives {
                        w.node(drives_disk_node(s, d, *kind), 0);
                    }
                }
            }
            SidebarSection::Clouds => {
                let server_count = s.servers.list.iter().filter(|sv| !crate::servers::is_encrypted(sv)).count();
                let count = s.accounts.len() + server_count;
                if count == 0 {
                    continue;
                }
                if s.settings.sidebar.group_cloud_accounts {
                    if rendered_any && prev_section != Some(SidebarSection::Storage) {
                        w.out.push(Line::Divider { key: "div:clouds".into() });
                    }
                    w.node(clouds_group_node(), 0);
                    rendered_any = true;
                    prev_section = Some(SidebarSection::Clouds);
                } else {
                    let collapsed = s.settings.sidebar.is_collapsed(SidebarSection::Clouds);
                    w.out.push(Line::Section {
                        section: SidebarSection::Clouds,
                        label: t!("common.accounts"),
                        count,
                        collapsed,
                        show_customize: !customize_placed,
                        primary_customize: !customize_placed,
                        divider: rendered_any,
                    });
                    customize_placed = true;
                    rendered_any = true;
                    prev_section = Some(SidebarSection::Clouds);
                    if !collapsed {
                        for a in &s.accounts {
                            w.node(account_node(&a.email), 0);
                        }
                        for sv in s.servers.list.iter().filter(|sv| !crate::servers::is_encrypted(sv)) {
                            w.node(remote_node(sv, Vec::new()), 0);
                        }
                    }
                }
            }
            SidebarSection::System => {
                if rendered_any {
                    w.out.push(Line::Divider { key: "div:system".into() });
                }
                w.node(computer_node(), 0);
                // Only Windows' network can be searched (`network::computers`).
                if cfg!(windows) {
                    w.node(network_node(), 0);
                }
                if !s.places.wsl.is_empty() {
                    w.node(linux_node(), 0);
                }
                rendered_any = true;
                prev_section = Some(SidebarSection::System);
            }
            SidebarSection::Tests => {
                if p == crate::layout::PICKER_PANE {
                    continue;
                }
                let collapsed = s.settings.sidebar.is_collapsed(SidebarSection::Tests);
                w.out.push(Line::Section {
                    section: SidebarSection::Tests,
                    label: t!("tree.tests"),
                    count: 1,
                    collapsed,
                    show_customize: !customize_placed,
                    primary_customize: !customize_placed,
                    divider: rendered_any,
                });
                customize_placed = true;
                rendered_any = true;
                prev_section = Some(SidebarSection::Tests);
                if !collapsed {
                    w.node(mock_node(Vec::new()), 0);
                }
            }
            SidebarSection::Unknown => {}
        }
    }
    // Self-healing: never let hiding sections lock the user out of Customize sidebar.
    if !customize_placed {
        w.out.insert(
            0,
            Line::Section {
                section: SidebarSection::Places,
                label: t!("sidebar.customize"),
                count: 0,
                collapsed: true,
                show_customize: true,
                primary_customize: true,
                divider: false,
            },
        );
    }
    w.out
}

/// Where each of a tree's `lines` sits for screen readers: a node's 1-based place among the
/// nodes that share its parent (at the top, its section: what comes before the first heading,
/// or under one), and how many they are. Section headers, dividers and notes are no item: `None`.
pub fn set_positions(lines: &[Line]) -> Vec<Option<(usize, Option<usize>)>> {
    // Each line's group and place in it; the group open at each depth; how many each group holds.
    let mut placed = vec![None; lines.len()];
    let (mut open, mut counts): (Vec<usize>, Vec<usize>) = (Vec::new(), Vec::new());
    for (i, line) in lines.iter().enumerate() {
        match line {
            Line::Section { .. } | Line::Divider { .. } => open.clear(),
            Line::Note { .. } => {}
            Line::Node { depth, .. } => {
                // A node ends the groups below its depth; the first of a depth starts one.
                open.truncate(depth + 1);
                while open.len() <= *depth {
                    open.push(counts.len());
                    counts.push(0);
                }
                let group = open[*depth];
                counts[group] += 1;
                placed[i] = Some((group, counts[group]));
            }
        }
    }
    placed.into_iter().map(|p| p.map(|(group, at)| (at, Some(counts[group])))).collect()
}

/// Building a tree's rows, each open node followed by its folders.
struct Walk<'a> {
    s: &'a State,
    p: usize,
    current: Option<&'a NodeId>,
    /// How many times each node's key was given, to tell apart a folder that shows twice.
    seen: HashMap<String, usize>,
    out: Vec<Line>,
}

impl Walk<'_> {
    fn node(&mut self, node: Node, depth: usize) {
        let (s, p) = (self.s, self.p);
        let open = node.opens
            && match &node.id {
                NodeId::RecentGroup => !s.bookmarks.recent_collapsed,
                _ => s.tree.open[p].contains(&node.id),
            };
        let kids = if open { kids_of(s, &node) } else { Cow::Owned(Kids::Unknown) };
        // Rede keeps its arrow: closing and opening it looks again.
        let network = node.id == NodeId::Network;
        let empty = matches!(&*kids, Kids::Ready(k) if k.is_empty()) && !network;
        let on = match (&node.id, self.current) {
            (NodeId::Disk(d), Some(NodeId::Local(c))) => d == c,
            (NodeId::Place(pl), Some(NodeId::Local(c))) => pl == c,
            (NodeId::Pinned(_), _) => node.to.as_ref() == Some(&s.panes[p].loc),
            (id, current) => current == Some(id),
        };
        let id = node.id.key();
        let times = self.seen.entry(id.clone()).or_default();
        *times += 1;
        let key = if *times == 1 { id } else { format!("{id}#{times}") };
        let note = |text: String, loading| Line::Note { key: format!("note:{key}"), depth: depth + 1, text, loading };
        let after = match &*kids {
            Kids::Loading => Some(note(t!("common.loading").into(), true)),
            Kids::Failed(e) => Some(note(e.clone(), false)),
            // Not `loading`: following a computer reached by address needn't wait on the search.
            Kids::Ready(_) if network && s.tree.searching => Some(note(t!("tree.looking_for_computers").into(), false)),
            Kids::Ready(k) if network && k.is_empty() => Some(note(t!("tree.no_computers_found_type_name").into(), false)),
            Kids::Ready(_) | Kids::Unknown => None,
        };
        let meter = crate::ui::tree_meter(s, &node.id).is_some();
        self.out.push(Line::Node { key, depth, node: Box::new(node), open, empty, on, meter });
        if let Kids::Ready(kids) = &*kids {
            for k in kids {
                self.node(k.clone(), depth + 1);
            }
        }
        self.out.extend(after);
    }
}

/// Pane `p`'s tree open down to the folder it shows, each folder on the way holding only the
/// next one, and the last's parent also `siblings`: the README's screenshots (`showcase`),
/// which mustn't read the folders of the computer or the accounts they're taken with. Nothing
/// on the way is asked for, so following it later opens the same rows.
pub fn stage(s: &mut State, p: usize, siblings: &[&str]) {
    let chain = chain(s, &s.panes[p].loc.clone());
    for (i, node) in chain.iter().enumerate().take(chain.len().saturating_sub(1)) {
        s.tree.open[p].insert(node.id.clone());
        if !matches!(*kids_of(s, node), Kids::Unknown) {
            continue;
        }
        let mut kids = vec![chain[i + 1].clone()];
        if i + 2 == chain.len() {
            kids.extend(siblings.iter().filter_map(|name| match &node.to {
                Some(Location::Local(dir)) => Some(local_node(&s.places, dir.join(name))),
                Some(Location::Drive { email, space, path }) => {
                    let mut path = path.clone();
                    path.push((format!("showcase:{name}"), name.to_string()));
                    Some(drive_folder_node(email, space.clone(), path))
                }
                _ => None,
            }));
        }
        s.tree.kids.insert(node.id.clone(), Kids::Ready(sorted(kids)));
    }
    s.tree.follow[p] = false;
    s.tree.version += 1;
}

/// Pane `p`'s tree with the node of server folder `at` open, holding the folders `names`:
/// scenes, which mustn't read the accounts they show.
pub fn stage_server(s: &mut State, p: usize, at: &Location, names: &[&str]) {
    let Some(node) = chain(s, at).pop() else { return };
    let Some(Location::Server { server, path, .. }) = &node.to else { return };
    let kids = with_encrypted(&s.servers.list, names.iter().map(|n| remote_node(server, extend_segs(path, n))).collect());
    s.tree.open[p].insert(node.id.clone());
    s.tree.kids.insert(node.id, Kids::Ready(sorted(kids)));
    s.tree.follow[p] = false;
    s.tree.version += 1;
}

/// Whether pane `p`'s tree still has to bring the folder shown into view.
pub fn following(s: &State, p: usize) -> bool {
    s.tree.follow[p]
}

/// While following, the row to bring into view once it shows: its key. Following ends there,
/// or once nothing on the way is still being read.
pub fn to_reveal(s: &mut State, p: usize, lines: &[Line]) -> Option<String> {
    if !s.tree.follow[p] {
        return None;
    }
    let lit: Vec<String> = lines.iter().filter(|l| matches!(l, Line::Node { on: true, .. })).map(Line::key).collect();
    // A folder may show twice (a disk under Unidades and under Este Computador): the row the user
    // pressed keeps the cursor.
    let on = cursor(s, p).filter(|c| lit.iter().any(|k| k == c)).map(str::to_string).or_else(|| lit.into_iter().next());
    if let Some(on) = on {
        s.tree.follow[p] = false;
        // The keyboard picks up from the folder shown, as Explorer's tree does.
        set_cursor(s, p, on.clone());
        return Some(on);
    }
    if !lines.iter().any(|l| matches!(l, Line::Note { loading: true, .. })) {
        s.tree.follow[p] = false;
    }
    None
}

/// The icons the tree asks Windows for besides folders': the desktop, the user's folders and
/// the disks.
pub fn fixed_icons(places: &Places, drives: &[(PathBuf, DriveKind)]) -> Vec<IconKey> {
    places.desktop.iter().map(|(p, _)| p.clone()).chain(places.user.iter().map(|(p, _)| p.clone())).chain(drives.iter().map(|(d, _)| d.clone())).map(IconKey::Path).collect()
}

// ---------------------------------------------------------------------------------------------
// Keyboard

/// How long typing may pause before the next letter starts a new name, in seconds: the file
/// list's own pause, so a name is typed at one speed everywhere.
const TYPE_PAUSE: f64 = crate::keyboard::PAUSE;

/// What a key does in a pane's tree.
#[derive(Clone, Debug, PartialEq)]
pub enum Move {
    Up,
    Down,
    PageUp,
    PageDown,
    First,
    Last,
    /// →: opens a closed node, or goes to the first folder of an open one.
    Open,
    /// ←: closes an open node, or goes to the node holding this one.
    Close,
    /// Enter or Space: where a click on the row goes.
    Go,
    /// Letters typed, to jump to a row whose name starts with them.
    Type(String),
}

/// The row the keyboard is on in pane `p`'s tree, by its key.
pub fn cursor(s: &State, p: usize) -> Option<&str> {
    s.tree.cursor[p].as_deref()
}

/// Puts the keyboard on a row (one clicked).
pub fn set_cursor(s: &mut State, p: usize, key: String) {
    if s.tree.cursor[p].as_ref() != Some(&key) {
        s.tree.cursor[p] = Some(key);
        s.tree.version += 1;
    }
}

/// Whether letters typed in pane `p`'s tree are still making up a name at `now`: Space then
/// types a space rather than going to the row.
pub fn typing(s: &State, p: usize, now: f64) -> bool {
    let (typed, at) = &s.tree.typed[p];
    !typed.is_empty() && now - at <= TYPE_PAUSE
}

/// The keyboard came to or left pane `p`'s tree. Coming in, it lands on the folder shown (or the
/// first row) when it isn't on a row that's still there.
pub fn focus(s: &mut State, p: usize, on: bool) {
    if s.tree.focused[p] == on {
        return;
    }
    s.tree.focused[p] = on;
    if on {
        let lines = lines(s, p);
        if let Some((i, false)) = resolve(&lines, s.tree.cursor[p].as_deref()) {
            s.tree.cursor[p] = Some(lines[i].key());
        }
    }
    s.tree.version += 1;
}

/// The node rows: `(index in lines, depth)`.
fn nodes(lines: &[Line]) -> impl Iterator<Item = (usize, usize)> + '_ {
    lines.iter().enumerate().filter_map(|(i, l)| match l {
        Line::Node { depth, .. } => Some((i, *depth)),
        _ => None,
    })
}

/// The row `cursor` names, and whether it's still there; one gone (its node closed, its folder
/// deleted) falls back to the folder shown, else the first row.
fn resolve(lines: &[Line], cursor: Option<&str>) -> Option<(usize, bool)> {
    if let Some(c) = cursor
        && let Some((i, _)) = nodes(lines).find(|&(i, _)| lines[i].key() == c)
    {
        return Some((i, true));
    }
    let on = lines.iter().position(|l| matches!(l, Line::Node { on: true, .. }));
    on.or_else(|| nodes(lines).next().map(|(i, _)| i)).map(|i| (i, false))
}

/// Does `m` in pane `p`'s tree at `now` (app clock, seconds): moves the keyboard's row, opens or
/// closes a node, or goes to a node's place. The key of the keyboard's row, to bring into view.
pub fn press(s: &mut State, p: usize, m: Move, now: f64) -> Option<String> {
    // A page is the rows the tree shows, as in the file list.
    let page = crate::keyboard::page((s.edges[p].tree.height() / crate::ROW_H).floor() as usize) as isize;
    let all = lines(s, p);
    let (at, kept) = resolve(&all, s.tree.cursor[p].as_deref())?;
    if !matches!(m, Move::Type(_)) {
        s.tree.typed[p].0.clear();
    }
    let rows: Vec<(usize, usize)> = nodes(&all).collect();
    let here = rows.iter().position(|(i, _)| *i == at).unwrap_or(0);
    let step = |d: isize| rows[(here as isize + d).clamp(0, rows.len() as isize - 1) as usize].0;
    let Line::Node { node, depth, open, empty, .. } = &all[at] else { return None };
    let to = match m {
        // The first arrow after the keyboard's row went away lands where `resolve` put it.
        Move::Up | Move::Down if !kept => at,
        Move::Up => step(-1),
        Move::Down => step(1),
        Move::PageUp => step(-page),
        Move::PageDown => step(page),
        Move::First => rows[0].0,
        Move::Last => rows[rows.len() - 1].0,
        Move::Open if node.opens && !*empty && !*open => {
            let node = (**node).clone();
            toggle(s, p, &node);
            at
        }
        // Its first folder, once they're read: until then (a note shows), it stays.
        Move::Open => match all.get(at + 1) {
            Some(Line::Node { depth: d, .. }) if *open && *d == depth + 1 => at + 1,
            _ => at,
        },
        Move::Close if *open => {
            let node = (**node).clone();
            toggle(s, p, &node);
            at
        }
        Move::Close => rows[..here].iter().rev().find(|(_, d)| d < depth).map_or(at, |(i, _)| *i),
        Move::Go => {
            let node = (**node).clone();
            match &node.id {
                NodeId::Pinned(id) => crate::actions::open_pinned(s, p, id, &mut Tx::default()),
                NodeId::Recent(id) => crate::actions::open_recent(s, p, id, &mut Tx::default()),
                _ => match &node.to {
                    Some(to) => crate::navigate(s, p, to.clone()),
                    None => toggle(s, p, &node),
                },
            }
            at
        }
        Move::Type(t) => find_typed(s, p, &all, here, &t, now).unwrap_or(at),
    };
    let key = all[to].key();
    s.tree.cursor[p] = Some(key.clone());
    s.tree.version += 1;
    Some(key)
}

/// The row the letters typed so far lead to, `t` just typed: the next whose name (ignoring case
/// and accents) starts with them, from the keyboard's row (`here`, among the node rows) while a
/// name is being spelled out, or after it for a first letter. A letter pressed over and over goes
/// through the rows starting with it, as in Explorer.
fn find_typed(s: &mut State, p: usize, all: &[Line], here: usize, t: &str, now: f64) -> Option<usize> {
    let (typed, at) = &mut s.tree.typed[p];
    if now - *at > TYPE_PAUSE {
        typed.clear();
    }
    *at = now;
    typed.push_str(t);
    let rows: Vec<usize> = nodes(all).map(|(i, _)| i).collect();
    // Matched as the file list matches: the same folding, cycling and continuing.
    let k = crate::keyboard::find_by(rows.len(), Some(here), typed, |k, out| {
        if let Line::Node { node, .. } = &all[rows[k]] {
            openexplorer_index::fold::fold_into(&node.label, out);
        }
    })?;
    Some(rows[k])
}

/// Keys while pane `p`'s tree has focus. The tree takes those it moves by, and those that would
/// act on the files beside it (Delete, F2, copying...), which mean nothing here; the pane's other
/// keys (the address, Voltar, Atualizar, the search) go on to it.
pub fn key(s: &mut State, p: usize, ev: &KeyEvent, tx: &mut Tx) -> bool {
    // Ctrl+Shift+C first: `is_command('c')` matches Shift too and would otherwise swallow Copy Path.
    if ev.is_command('c') && ev.mods.shift && !ev.mods.alt {
        let all = lines(s, p);
        let target_key = s.tree.cursor[p]
            .clone()
            .or_else(|| all.iter().find_map(|l| matches!(l, Line::Node { on: true, .. }).then(|| l.key())));
        let copied = target_key
            .and_then(|key| {
                all.iter().find_map(|l| match l {
                    Line::Node { key: row_key, node, .. } if *row_key == key => node_path_text(s, node),
                    _ => None,
                })
            });
        if let Some(path) = copied {
            crate::actions::copy_and_say(s, tx, path, tn!("actions.copied_paths", 1));
        } else {
            crate::actions::copy_path(s, p, tx);
        }
        return true;
    }
    let mods = ev.mods;
    let plain = !mods.cmd && !mods.ctrl && !mods.alt && !mods.logo;
    let m = match &ev.key {
        Key::Up if plain => Move::Up,
        Key::Down if plain => Move::Down,
        Key::PageUp if plain => Move::PageUp,
        Key::PageDown if plain => Move::PageDown,
        Key::Home if plain => Move::First,
        Key::End if plain => Move::Last,
        Key::Right if plain => Move::Open,
        Key::Left if plain => Move::Close,
        Key::Enter if plain => Move::Go,
        Key::Text(t) if plain && t == " " && !typing(s, p, s.now) => Move::Go,
        Key::Text(t) if plain && !t.chars().any(char::is_control) => Move::Type(t.clone()),
        // Voltar, Avançar and up a folder work from anywhere in the pane.
        Key::Left | Key::Right | Key::Up if mods.alt => return false,
        // With modifiers these would move or open the files beside it.
        Key::Up | Key::Down | Key::Left | Key::Right | Key::Home | Key::End | Key::PageUp | Key::PageDown | Key::Enter => return true,
        Key::Delete | Key::Function(2) => return true,
        _ if ['a', 'c', 'd', 'n', 'v', 'x'].iter().any(|&c| ev.is_command(c)) => return true,
        _ => return false,
    };
    s.active = p;
    s.tree.focused[p] = true;
    if let Some(row) = press(s, p, m, s.now) {
        tx.scroll_into_view_in(crate::ui::tree_key(p), format!("t:{row}"));
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::DriveKind;

    /// A state whose desktop, user's folders and disk are scratch folders of their own under
    /// `name` (tests run at once).
    fn scene(name: &str) -> (State, PathBuf) {
        let root = std::env::temp_dir().join("openexplorer-tree-test").join(name);
        let _ = std::fs::remove_dir_all(&root);
        for d in ["Desk/Projeto", "Home/Downloads/Filmes", "Home/Notas", "Disco/Dados/2024"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let mut s = crate::init();
        s.places = Places {
            desktop: Some((root.join("Desk"), "Área de Trabalho".into())),
            desktop_also: Vec::new(),
            documents: None,
            pictures: None,
            user: vec![(root.join("Home/Downloads"), "Downloads".into()), (root.join("Home"), "Pessoal".into())],
            wsl: vec!["Ubuntu".into()],
        };
        s.local_drives = vec![(root.join("Disco"), DriveKind::Fixed)];
        (s, root)
    }

    fn ids(nodes: &[Node]) -> Vec<NodeId> {
        nodes.iter().map(|n| n.id.clone()).collect()
    }

    /// Disk folders hang from Este Computador; quick-access folders not under a mounted disk
    /// hang from their Place entry.
    #[test]
    fn a_folder_hangs_from_the_nearest_special_folder() {
        let (s, root) = scene("hangs");
        let local = |p: &str| NodeId::Local(root.join(p));
        let place = |p: &str| NodeId::Place(root.join(p));
        assert_eq!(ids(&chain(&s, &Location::Local(root.join("Home/Downloads/Filmes")))), [place("Home/Downloads"), local("Home/Downloads/Filmes")]);
        assert_eq!(ids(&chain(&s, &Location::Local(root.join("Home/Notas")))), [place("Home"), local("Home/Notas")]);
        assert_eq!(ids(&chain(&s, &Location::Local(root.join("Desk/Projeto")))), [place("Desk"), local("Desk/Projeto")]);
        assert_eq!(ids(&chain(&s, &Location::Local(root.join("Disco/Dados/2024")))), [NodeId::Computer, local("Disco"), local("Disco/Dados"), local("Disco/Dados/2024")]);
        // The user's folders show by their Windows names.
        assert_eq!(chain(&s, &Location::Local(root.join("Home")))[0].label, "Pessoal");
    }

    /// Places holds Desktop and user special folders (deduplicated against pinned local folders);
    /// a disk's folders read from it.
    #[test]
    fn the_desktop_and_a_folder_list_their_folders() {
        let (mut s, root) = scene("lists");
        let place_labels = place_nodes(&s).into_iter().map(|n| n.label).collect::<Vec<_>>();
        assert_eq!(place_labels, ["Área de Trabalho", "Downloads", "Pessoal"]);
        // Pinning Downloads deduplicates it out of the unpinned Places tail.
        crate::actions::pin_folder(&mut s, &Location::Local(root.join("Home/Downloads")));
        let deduped = place_nodes(&s).into_iter().map(|n| n.label).collect::<Vec<_>>();
        assert_eq!(deduped, ["Área de Trabalho", "Pessoal"]);
        let labels = |nodes: Vec<Node>| nodes.into_iter().map(|n| n.label).collect::<Vec<_>>();
        assert_eq!(labels(local_kids(&s.places, &root.join("Home"), true).unwrap()), ["Downloads", "Notas"]);
        assert!(local_kids(&s.places, &root.join("não existe"), true).is_err());
    }

    /// A folder on the network hangs from Rede › its computer (as Rede spells it) › its shared
    /// folder; one in WSL from Linux › its distribution. Rede lists the computers known.
    /// Network paths (`\\nas\Fotos`) and WSL are Windows' own.
    #[cfg(windows)]
    #[test]
    fn network_folders_hang_from_rede_and_linux() {
        let (mut s, _) = scene("network");
        let local = |p: &str| NodeId::Local(PathBuf::from(p));
        s.tree.saw_server("NAS");
        let nas = chain(&s, &Location::Local(PathBuf::from(r"\\nas\Fotos\2024")));
        assert_eq!(ids(&nas), [NodeId::Network, local(r"\\NAS"), local(r"\\NAS\Fotos"), local(r"\\NAS\Fotos\2024")]);
        assert_eq!(nas.iter().map(|n| n.label.as_str()).collect::<Vec<_>>(), ["Rede", "NAS", "Fotos", "2024"]);
        assert_eq!(ids(&chain(&s, &Location::Local(PathBuf::from(r"\\nas")))), [NodeId::Network, local(r"\\NAS")]);
        let wsl = chain(&s, &Location::Local(PathBuf::from(r"\\wsl.localhost\Ubuntu\home")));
        assert_eq!(ids(&wsl), [NodeId::Linux, local(r"\\wsl.localhost\Ubuntu"), local(r"\\wsl.localhost\Ubuntu\home")]);
        assert_eq!(ids(&chain(&s, &Location::Local(PathBuf::from(r"\\wsl.localhost")))), [NodeId::Linux]);
        // Linux lists the distributions; Rede, once searched, the computers known.
        let Kids::Ready(distros) = &*kids_of(&s, &linux_node()) else { panic!() };
        assert_eq!(ids(distros), [local(r"\\wsl.localhost\Ubuntu")]);
        s.tree.searched = true;
        s.tree.saw_server("nas");
        s.tree.saw_server("Estudio");
        let Kids::Ready(servers) = &*kids_of(&s, &network_node()) else { panic!() };
        assert_eq!(servers.iter().map(|n| n.label.as_str()).collect::<Vec<_>>(), ["Estudio", "NAS"]);

        // A listing of `\\nas` gives `\\NAS` its folders under Rede's spelling, so they match
        // the way down to them.
        let dir = |name: &str| Entry { id: name.into(), name: name.into(), is_dir: true, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
        s.tree.kids.insert(local(r"\\NAS"), Kids::Ready(Vec::new()));
        s.panes[0].go(Location::Local(PathBuf::from(r"\\nas")));
        s.panes[0].set_entries(Ok(vec![dir("Fotos")]));
        learn(&mut s, 0);
        let Some(Kids::Ready(shares)) = s.tree.kids.get(&local(r"\\NAS")) else { panic!() };
        assert_eq!(ids(shares), [local(r"\\NAS\Fotos")]);
        // A listing of Linux brings a distribution installed since.
        s.panes[0].go(Location::Local(PathBuf::from(r"\\wsl.localhost")));
        s.panes[0].set_entries(Ok(vec![dir("Ubuntu"), dir("Debian")]));
        learn(&mut s, 0);
        assert_eq!(s.places.wsl, ["Debian", "Ubuntu"]);
    }

    /// The arrow opens and closes a node; the simulated drive's folders show at once, the
    /// folder shown marked.
    #[test]
    fn an_arrow_opens_and_closes_a_node() {
        let (mut s, _) = scene("arrow");
        s.panes[1].go(Location::Mock(vec!["Fotos".into()]));
        let shown = |s: &State| -> Vec<(usize, String, bool)> {
            lines(s, 1).into_iter().filter_map(|l| match l {
                Line::Node { depth, node, on, .. } if matches!(node.id, NodeId::Mock(_)) => Some((depth, node.label, on)),
                _ => None,
            }).collect()
        };
        assert_eq!(shown(&s), [(0, "Drive simulado".to_string(), false)]);
        let root = mock_node(Vec::new());
        toggle(&mut s, 1, &root);
        let open = shown(&s);
        assert_eq!(open.iter().map(|(d, l, _)| (*d, l.as_str())).collect::<Vec<_>>(), [(0, "Drive simulado"), (1, "Documentos"), (1, "Fotos"), (1, "Teste 50.000 arquivos")]);
        assert!(open.iter().any(|(_, l, on)| l == "Fotos" && *on));
        toggle(&mut s, 1, &root);
        assert_eq!(shown(&s).len(), 1);
    }

    /// Following a folder opens the way down to it; a listing of a folder whose folders the
    /// tree read replaces them.
    #[test]
    fn the_tree_follows_and_learns_from_listings() {
        let (mut s, root) = scene("learns");
        s.panes[0].go(Location::Local(root.join("Disco/Dados")));
        follow(&mut s, 0);
        for id in [NodeId::Computer, NodeId::Local(root.join("Disco"))] {
            assert!(s.tree.open[0].contains(&id), "{id:?}");
        }
        let dados = NodeId::Local(root.join("Disco/Dados"));
        s.tree.kids.insert(dados.clone(), Kids::Ready(Vec::new()));
        std::fs::create_dir_all(root.join("Disco/Dados/2025")).unwrap();
        let State { panes, mock, .. } = &mut s;
        panes[0].load_now(mock, true);
        learn(&mut s, 0);
        let Some(Kids::Ready(kids)) = s.tree.kids.get(&dados) else { panic!("not read") };
        assert_eq!(kids.iter().map(|k| k.label.as_str()).collect::<Vec<_>>(), ["2024", "2025"]);
    }

    /// A drive mounted while the app runs joins Este Computador; one removed leaves it, and the
    /// folders read under it go, so it reads anew when mounted again.
    #[test]
    fn a_drive_mounted_or_removed_shows_at_once() {
        let (mut s, root) = scene("mounts");
        let computer = |s: &State| ids(&kids_or_empty(s, &computer_node()));
        assert_eq!(computer(&s), [NodeId::Local(root.join("Disco"))]);
        let x = root.join("Montado");
        drives_changed(&mut s, vec![(root.join("Disco"), DriveKind::Fixed), (x.clone(), DriveKind::Network)]);
        assert_eq!(computer(&s), [NodeId::Local(root.join("Disco")), NodeId::Local(x.clone())]);
        s.tree.kids.insert(NodeId::Local(x.clone()), Kids::Ready(Vec::new()));
        s.tree.kids.insert(NodeId::Local(x.join("Fotos")), Kids::Ready(Vec::new()));
        s.tree.kids.insert(NodeId::Local(root.join("Disco/Dados")), Kids::Ready(Vec::new()));
        s.tree.open[0].insert(NodeId::Local(x.clone()));
        s.tree.open[0].insert(NodeId::Local(root.join("Disco")));
        drives_changed(&mut s, vec![(root.join("Disco"), DriveKind::Fixed)]);
        assert_eq!(computer(&s), [NodeId::Local(root.join("Disco"))]);
        assert!(!s.tree.kids.contains_key(&NodeId::Local(x.join("Fotos"))));
        assert!(s.tree.kids.contains_key(&NodeId::Local(root.join("Disco/Dados"))));
        // Mounted again, it shows closed, so opening it reads its folders.
        drives_changed(&mut s, vec![(root.join("Disco"), DriveKind::Fixed), (x.clone(), DriveKind::Network)]);
        assert!(!s.tree.open[0].contains(&NodeId::Local(x.clone())));
        assert!(!s.tree.kids.contains_key(&NodeId::Local(x.clone())));
        assert!(s.tree.open[0].contains(&NodeId::Local(root.join("Disco"))));
    }

    fn kids_or_empty(s: &State, node: &Node) -> Vec<Node> {
        match kids_of(s, node).into_owned() {
            Kids::Ready(nodes) => nodes,
            _ => Vec::new(),
        }
    }

    /// Rows have keys of their own though a folder shows twice and two nodes load at once, and
    /// a disconnected account's folders are dropped.
    #[test]
    fn every_row_has_its_own_key() {
        let (mut s, root) = scene("keys");
        let disco = local_node(&s.places, root.join("Disco"));
        let dados = local_node(&s.places, root.join("Disco/Dados"));
        s.tree.kids.insert(disco.id.clone(), Kids::Ready(vec![dados.clone()]));
        s.tree.kids.insert(dados.id.clone(), Kids::Loading);
        s.tree.searched = true;
        s.tree.kids.insert(NodeId::Network, Kids::Loading);
        for id in [NodeId::Computer, disco.id.clone(), dados.id.clone(), NodeId::Network] {
            s.tree.open[0].insert(id);
        }
        let keys: Vec<String> = lines(&s, 0).iter().map(Line::key).collect();
        assert_eq!(keys.len(), keys.iter().collect::<HashSet<_>>().len(), "{keys:#?}");
        assert_eq!(keys.iter().filter(|k| k.starts_with("note:")).count(), if cfg!(windows) { 2 } else { 1 });

        s.tree.kids.insert(NodeId::Drive("a@b".into(), "root".into()), Kids::Ready(Vec::new()));
        s.tree.open[1].insert(NodeId::Account("a@b".into()));
        s.tree.forget("a@b");
        assert!(s.tree.kids.keys().all(|id| !matches!(id, NodeId::Drive(..))) && !s.tree.open[1].contains(&NodeId::Account("a@b".into())));
    }

    /// A node's place is among the nodes that share its parent, whatever opened between them;
    /// section headers, dividers and notes have none.
    #[test]
    fn a_node_is_counted_among_its_siblings() {
        let (mut s, root) = scene("set-positions");
        let disco = local_node(&s.places, root.join("Disco"));
        let dados = local_node(&s.places, root.join("Disco/Dados"));
        s.tree.kids.insert(disco.id.clone(), Kids::Ready(vec![dados.clone()]));
        s.tree.kids.insert(dados.id.clone(), Kids::Loading);
        for id in [NodeId::Computer, disco.id.clone(), dados.id.clone()] {
            s.tree.open[0].insert(id);
        }
        let all = lines(&s, 0);
        let places = set_positions(&all);
        let at = |key: &str| all.iter().position(|l| l.key() == key).unwrap_or_else(|| panic!("no row {key}"));
        let place = |key: &str| places[at(key)];
        // Under System divider: Este Computador, Rede (on Windows only), Linux.
        let count = if cfg!(windows) { 3 } else { 2 };
        assert_eq!(place(&NodeId::Computer.key()), Some((1, Some(count))));
        assert_eq!(place(&NodeId::Linux.key()), Some((count, Some(count))));
        assert_eq!(all.iter().any(|l| l.key() == NodeId::Network.key()), cfg!(windows));
        assert_eq!(place(&disco.id.key()), Some((1, Some(1))));
        assert_eq!(place(&dados.id.key()), Some((1, Some(1))));
        for (line, place) in all.iter().zip(&places) {
            if !matches!(line, Line::Node { .. }) {
                assert_eq!(*place, None, "{}", line.key());
            }
        }
        // Each section's top nodes count apart: Testes holds only the simulated drive.
        let last = all.len() - 1;
        assert!(matches!(all[last - 1], Line::Section { section: crate::sidebar::SidebarSection::Tests, .. }));
        assert_eq!(places[last], Some((1, Some(1))));
    }

    /// A folder moved on the website drops the lists it left and joined; a file changes no tree.
    #[test]
    fn a_folder_changed_in_drive_drops_the_lists_it_left_and_joined() {
        let (mut s, _) = scene("drive-changed");
        let (root, dest, other) = (NodeId::Drive("a@b".into(), "root".into()), NodeId::Drive("a@b".into(), "p2".into()), NodeId::Drive("a@b".into(), "p3".into()));
        let moved = drive_folder_node("a@b", Space::MyDrive, vec![("f1".into(), "Fotos".into())]);
        s.tree.kids.insert(root.clone(), Kids::Ready(vec![moved]));
        s.tree.kids.insert(dest.clone(), Kids::Ready(Vec::new()));
        s.tree.kids.insert(other.clone(), Kids::Ready(Vec::new()));
        let folder = |id: &str, dir: bool| openexplorer_gdrive::DriveFile {
            id: id.into(),
            name: id.into(),
            is_dir: dir,
            size: None,
            modified: None,
            mime: String::new(),
            target: None,
            starred: false,
            md5: None,
            drive_id: None,
            owned_by_me: None,
        };
        let change = |id: &str, dir: bool, parent: &str| openexplorer_gdrive::Change { file_id: id.into(), file: Some(folder(id, dir)), parents: vec![parent.into()], trashed: false, drive: false };
        drive_changed(&mut s, "a@b", &[change("x", false, "p3")], Some("R"));
        assert!(s.tree.kids.contains_key(&other), "a file changes no folder list");
        drive_changed(&mut s, "a@b", &[change("f1", true, "p2")], Some("R"));
        assert!(!s.tree.kids.contains_key(&root) && !s.tree.kids.contains_key(&dest) && s.tree.kids.contains_key(&other));
    }

    /// Folders read before Exibir arquivos ocultos changed don't land over the ones read after.
    #[test]
    fn folders_read_with_the_old_hidden_setting_are_dropped() {
        let (mut s, root) = scene("hidden-race");
        let home = NodeId::Local(root.join("Home"));
        s.settings.show_hidden = true;
        arrived(&mut s, home.clone(), Some(false), Ok(Vec::new()));
        assert!(!s.tree.kids.contains_key(&home));
        arrived(&mut s, home.clone(), Some(true), Ok(Vec::new()));
        assert!(matches!(s.tree.kids.get(&home), Some(Kids::Ready(_))));
        // Drive's folders don't depend on it.
        let drive = NodeId::Account("a@b".into());
        arrived(&mut s, drive.clone(), None, Ok(Vec::new()));
        assert!(matches!(s.tree.kids.get(&drive), Some(Kids::Ready(_))));
    }

    /// A scene whose pane 0 shows the simulated drive's top, with Places, Storage, System
    /// (Este Computador collapsed, Rede, Linux), and Tests (Drive simulado).
    fn keyboard_scene(name: &str) -> State {
        let (mut s, _) = scene(name);
        s.accounts.clear();
        s.servers.list.clear();
        s.panes[0].go(Location::Mock(Vec::new()));
        s
    }

    #[test]
    fn this_pc_and_clouds_start_collapsed_and_expand_independently_per_pane() {
        let (mut s, _) = scene("independent-expand");
        assert!(!s.tree.open[0].contains(&NodeId::Computer));
        assert!(!s.tree.open[1].contains(&NodeId::Computer));
        assert!(!s.tree.open[0].contains(&NodeId::CloudsGroup));
        toggle(&mut s, 0, &computer_node());
        assert!(s.tree.open[0].contains(&NodeId::Computer));
        assert!(!s.tree.open[1].contains(&NodeId::Computer));
        toggle(&mut s, 0, &clouds_group_node());
        assert!(s.tree.open[0].contains(&NodeId::CloudsGroup));
        assert!(!s.tree.open[1].contains(&NodeId::CloudsGroup));
    }

    /// The label of the row the keyboard is on.
    fn on_row(s: &State) -> String {
        let key = cursor(s, 0).expect("a row").to_string();
        lines(s, 0)
            .into_iter()
            .find_map(|l| match l {
                Line::Node { key: k, node, .. } if k == key => Some(node.label),
                _ => None,
            })
            .expect("the row shows")
    }

    /// The arrows go row by row past section headers and dividers, Home and End to the ends;
    /// coming in, the keyboard lands on the folder shown.
    #[test]
    fn the_arrows_move_through_the_rows() {
        let mut s = keyboard_scene("keys-move");
        focus(&mut s, 0, true);
        assert_eq!(on_row(&s), "Drive simulado");
        press(&mut s, 0, Move::Up, 0.0);
        assert_eq!(on_row(&s), "Linux", "section headers and dividers are skipped");
        press(&mut s, 0, Move::First, 0.0);
        assert_eq!(on_row(&s), "Área de Trabalho");
        press(&mut s, 0, Move::Up, 0.0);
        assert_eq!(on_row(&s), "Área de Trabalho", "the first row is the end");
        press(&mut s, 0, Move::Down, 0.0);
        assert_eq!(on_row(&s), "Downloads");
        press(&mut s, 0, Move::PageDown, 0.0);
        assert_eq!(on_row(&s), "Drive simulado");
        press(&mut s, 0, Move::First, 0.0);
        let key = press(&mut s, 0, Move::Last, 0.0);
        assert_eq!(on_row(&s), "Drive simulado");
        assert_eq!(key.as_deref(), Some("m:"), "the row to bring into view");
    }

    /// → opens a closed node, then goes to its first folder; ← goes up to the node holding a
    /// folder, then closes it; Enter goes to a folder, or opens and closes Este Computador.
    #[test]
    fn the_side_arrows_open_and_close_and_enter_goes() {
        let mut s = keyboard_scene("keys-open");
        focus(&mut s, 0, true);
        press(&mut s, 0, Move::Open, 0.0);
        assert!(s.tree.open[0].contains(&NodeId::Mock(Vec::new())));
        assert_eq!(on_row(&s), "Drive simulado", "opening stays on the node");
        press(&mut s, 0, Move::Open, 0.0);
        assert_eq!(on_row(&s), "Documentos");
        press(&mut s, 0, Move::Down, 0.0);
        press(&mut s, 0, Move::Go, 0.0);
        assert_eq!(s.panes[0].loc, Location::Mock(vec!["Fotos".into()]));
        assert_eq!(on_row(&s), "Fotos");
        press(&mut s, 0, Move::Close, 0.0);
        assert_eq!(on_row(&s), "Drive simulado");
        press(&mut s, 0, Move::Close, 0.0);
        assert!(!s.tree.open[0].contains(&NodeId::Mock(Vec::new())));
        press(&mut s, 0, Move::Close, 0.0);
        assert_eq!(on_row(&s), "Drive simulado", "a closed top node has nowhere to go");

        // Este Computador lists the disks: Enter goes there; the arrows open and close it.
        press(&mut s, 0, Move::First, 0.0);
        while on_row(&s) != "Este Computador" {
            press(&mut s, 0, Move::Down, 0.0);
        }
        press(&mut s, 0, Move::Go, 0.0);
        assert_eq!(s.panes[0].loc, Location::Computer);
        assert_eq!(on_row(&s), "Este Computador");
        if !s.tree.open[0].contains(&NodeId::Computer) {
            press(&mut s, 0, Move::Open, 0.0);
        }
        assert!(s.tree.open[0].contains(&NodeId::Computer));
        press(&mut s, 0, Move::Open, 0.0);
        // The disk by its kind on Windows; elsewhere by its folder's name.
        if cfg!(windows) {
            assert!(on_row(&s).starts_with("Disco local ("), "{}", on_row(&s));
        } else {
            assert_eq!(on_row(&s), "Disco");
        }
        press(&mut s, 0, Move::Close, 0.0);
        assert_eq!(on_row(&s), "Este Computador");
    }

    /// Typing jumps to the next row whose name starts with the letters, ignoring case and
    /// accents; the same letter again goes on to the next; a pause starts a new name.
    #[test]
    fn typing_jumps_to_a_row_by_its_name() {
        let mut s = keyboard_scene("keys-type");
        focus(&mut s, 0, true);
        let typed = |s: &mut State, t: &str, now: f64| {
            press(s, 0, Move::Type(t.into()), now);
            on_row(s)
        };
        assert_eq!(typed(&mut s, "p", 10.0), "Pessoal");
        assert_eq!(typed(&mut s, "p", 10.2), "Pessoal");
        assert_eq!(typed(&mut s, "a", 20.0), "Área de Trabalho");
        assert_eq!(typed(&mut s, "d", 30.0), "Downloads");
        assert_eq!(typed(&mut s, "r", 30.3), "Drive simulado", "“dr” spelled out");
        assert!(typing(&s, 0, 30.5), "Space types while a name is being spelled");
        assert!(!typing(&s, 0, 32.0));
        assert_eq!(typed(&mut s, "a", 32.0), "Área de Trabalho", "a pause starts a new name");
        assert_eq!(typed(&mut s, "x", 40.0), "Área de Trabalho", "no match stays");
        assert_eq!(typed(&mut s, "ESTE", 50.0), "Este Computador");
    }

    /// The keyboard's row gone (its node closed) falls back to the folder shown, and the first
    /// arrow then lands there.
    #[test]
    fn a_row_gone_falls_back_to_the_folder_shown() {
        let mut s = keyboard_scene("keys-gone");
        focus(&mut s, 0, true);
        press(&mut s, 0, Move::Open, 0.0);
        press(&mut s, 0, Move::Open, 0.0);
        assert_eq!(on_row(&s), "Documentos");
        toggle(&mut s, 0, &mock_node(Vec::new()));
        press(&mut s, 0, Move::Down, 0.0);
        assert_eq!(on_row(&s), "Drive simulado");
        // Leaving and coming back keeps a row that's still there.
        press(&mut s, 0, Move::First, 0.0);
        focus(&mut s, 0, false);
        focus(&mut s, 0, true);
        assert_eq!(on_row(&s), "Área de Trabalho");
    }

    /// A Drive folder the panes listed before (this session or one before) shows its folders in
    /// the tree at once, from that listing, while Drive is asked behind it.
    #[test]
    fn a_drive_folder_listed_before_shows_its_folders_at_once() {
        let mut s = crate::init();
        s.cache = crate::cache::Cache::memory_only();
        let email = "ana@exemplo.com";
        let entry = |id: &str, name: &str, is_dir| Entry { id: id.into(), name: name.into(), is_dir, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
        let root = Location::drive(email, Space::MyDrive);
        let entries = vec![entry("f2", "Viagens", true), entry("t1", "notas.txt", false), entry("f1", "Fotos", true)];
        s.cache.put(crate::cache::key(&root).unwrap(), std::sync::Arc::new(entries), None);
        let node = space_node(email, Space::MyDrive);
        load(&mut s, &node);
        let Some(Kids::Ready(kids)) = s.tree.kids.get(&node.id) else { panic!("not shown at once") };
        assert_eq!(kids.iter().map(|k| k.label.as_str()).collect::<Vec<_>>(), ["Fotos", "Viagens"]);
        assert_eq!(kids[0].id, NodeId::Drive(email.into(), "f1".into()));
        assert_eq!(kids[0].to, Some(Location::Drive { email: email.into(), space: Space::MyDrive, path: vec![("f1".into(), "Fotos".into())] }));
    }

    #[test]
    fn bookmarks_sections_visibility_picker_and_cap() {
        let (mut s, root) = scene("bookmarks-vis");
        s.accounts.push(crate::StoredAccount {
            email: "ana@exemplo.com".into(),
            name: "Ana".into(),
            client_id: String::new(),
        });
        let has_id = |lines: &[Line], pred: &dyn Fn(&NodeId) -> bool| {
            lines.iter().any(|l| matches!(l, Line::Node { node, .. } if pred(&node.id)))
        };
        let initial = lines(&s, 0);
        assert!(!has_id(&initial, &|id| matches!(id, NodeId::Pinned(_))));
        assert!(!has_id(&initial, &|id| matches!(id, NodeId::RecentGroup)));

        crate::actions::pin_folder(&mut s, &Location::Local(root.join("Disco/Dados")));
        for i in 0..15 {
            let file = root.join(format!("Disco/file-{i}.txt"));
            std::fs::write(&file, b"hi").unwrap();
            let entry = Entry {
                id: format!("f{i}"),
                name: format!("file-{i}.txt"),
                is_dir: false,
                size: Some(2),
                modified: None,
                target: None,
                mime: Some("text/plain".into()),
                md5: None,
                starred: false,
                drive_origin: None,
            };
            crate::actions::record_recent_entry(&mut s, &Location::Local(root.join("Disco")), &entry);
        }

        // Recent starts collapsed by default in Option A; expanding reveals up to MAX_RECENT_DISPLAYED.
        let collapsed = lines(&s, 0);
        assert!(has_id(&collapsed, &|id| matches!(id, NodeId::Pinned(_))));
        assert!(has_id(&collapsed, &|id| matches!(id, NodeId::RecentGroup)));
        assert!(!has_id(&collapsed, &|id| matches!(id, NodeId::Recent(_))));

        toggle(&mut s, 0, &recent_group_node());
        let pane0 = lines(&s, 0);
        let recent_count = pane0
            .iter()
            .filter(|l| matches!(l, Line::Node { node, .. } if matches!(node.id, NodeId::Recent(_))))
            .count();
        assert_eq!(recent_count, crate::tree_bookmarks::MAX_RECENT_DISPLAYED);

        // Placement: Pinned and RecentGroup appear before Storage and CloudsGroup.
        let pin_pos = pane0.iter().position(|l| matches!(l, Line::Node { node, .. } if matches!(node.id, NodeId::Pinned(_)))).unwrap();
        let rec_pos = pane0.iter().position(|l| matches!(l, Line::Node { node, .. } if node.id == NodeId::RecentGroup)).unwrap();
        let clouds_pos = pane0.iter().position(|l| matches!(l, Line::Node { node, .. } if node.id == NodeId::CloudsGroup)).unwrap();
        assert!(pin_pos < rec_pos && rec_pos < clouds_pos);

        // Picker pane shows Pinned, never Recent.
        let picker = lines(&s, crate::layout::PICKER_PANE);
        assert!(has_id(&picker, &|id| matches!(id, NodeId::Pinned(_))));
        assert!(!has_id(&picker, &|id| matches!(id, NodeId::RecentGroup)));
        assert!(!has_id(&picker, &|id| matches!(id, NodeId::Recent(_))));
    }

    #[test]
    fn bookmark_groups_collapse_and_bump_version() {
        let (mut s, root) = scene("bookmarks-collapse");
        let f = root.join("Disco/note.txt");
        std::fs::write(&f, b"x").unwrap();
        let entry = Entry {
            id: "n".into(),
            name: "note.txt".into(),
            is_dir: false,
            size: Some(1),
            modified: None,
            target: None,
            mime: Some("text/plain".into()),
            md5: None,
            starred: false,
            drive_origin: None,
        };
        crate::actions::record_recent_entry(&mut s, &Location::Local(root.join("Disco")), &entry);

        // Recent starts collapsed by default; expanding shows Recent(_), closing hides it again.
        assert!(s.bookmarks.recent_collapsed);
        let v0 = s.tree.version;
        set_cursor(&mut s, 0, NodeId::RecentGroup.key());
        press(&mut s, 0, Move::Open, 0.0);
        assert!(!s.bookmarks.recent_collapsed);
        assert!(s.tree.version > v0);
        assert!(lines(&s, 0).iter().any(|l| matches!(l, Line::Node { node, .. } if matches!(node.id, NodeId::Recent(_)))));

        let v1 = s.tree.version;
        toggle(&mut s, 0, &recent_group_node());
        assert!(s.bookmarks.recent_collapsed);
        assert!(s.tree.version > v1);
        assert!(!lines(&s, 0).iter().any(|l| matches!(l, Line::Node { node, .. } if matches!(node.id, NodeId::Recent(_)))));
    }

    #[test]
    fn recent_selects_without_navigating_and_move_go_opens() {
        let (mut s, root) = scene("recent-go");
        let missing = root.join("Disco/missing.txt");
        let rec_id = s.bookmarks.record_recent(
            "missing.txt".into(),
            BookmarkLocation::Local { path: missing },
            Some("text/plain".into()),
            Some(0),
            100,
        );
        s.bookmarks.set_recent_collapsed(false);
        let all = lines(&s, 0);
        let rec_node = all
            .iter()
            .find_map(|l| match l {
                Line::Node { node, .. } if matches!(node.id, NodeId::Recent(ref id) if id == &rec_id) => Some(node),
                _ => None,
            })
            .unwrap();
        assert!(rec_node.to.is_none());
        assert!(!rec_node.opens);

        set_cursor(&mut s, 0, NodeId::Recent(rec_id.clone()).key());
        assert!(!s.missing_bookmarks.contains(&rec_id));

        press(&mut s, 0, Move::Go, 0.0);
        assert!(s.missing_bookmarks.contains(&rec_id));
    }

    #[test]
    fn tree_key_ctrl_shift_c_copies_node_path_without_swallowing_as_copy() {
        let (mut s, root) = scene("tree-ctrl-shift-c");
        let folder = root.join("Disco/Dados");
        crate::actions::pin_folder(&mut s, &Location::Local(folder.clone()));
        let pin_id = s.bookmarks.pinned[0].id.clone();
        set_cursor(&mut s, 0, NodeId::Pinned(pin_id).key());

        let mut tx = Tx::default();
        let mods_shift = rune::Mods { ctrl: true, cmd: true, shift: true, ..Default::default() };
        let ev_copy_path = KeyEvent { key: Key::Command('c'), mods: mods_shift };
        assert!(key(&mut s, 0, &ev_copy_path, &mut tx));
        assert_eq!(s.status, tn!("actions.copied_paths", 1));
        assert!(s.clip.is_none());

        // Plain Ctrl+C is still swallowed by the tree without copying files or altering status.
        s.status.clear();
        let mods_plain = rune::Mods { ctrl: true, cmd: true, ..Default::default() };
        let ev_copy = KeyEvent { key: Key::Command('c'), mods: mods_plain };
        assert!(key(&mut s, 0, &ev_copy, &mut tx));
        assert!(s.status.is_empty());
    }

    #[test]
    fn pinned_drop_allows_only_editable_resolved_locations() {
        let (mut s, root) = scene("pinned-drop");
        let local_target = BookmarkLocation::Local { path: root.join("Disco/Dados") };
        let resolved_local = resolve_bookmark_location(&s, &local_target).unwrap();
        assert!(crate::actions::editable(&resolved_local));

        let mock_target = BookmarkLocation::Mock { path: vec!["Docs".into()] };
        let resolved_mock = resolve_bookmark_location(&s, &mock_target).unwrap();
        assert!(!crate::actions::editable(&resolved_mock));

        let missing_drive = BookmarkLocation::Drive {
            email: "missing@exemplo.com".into(),
            space: PinnedDriveSpace::MyDrive,
            item_id: "f1".into(),
            path_names: vec!["Folder".into()],
        };
        assert!(resolve_bookmark_location(&s, &missing_drive).is_none());

        s.accounts.push(crate::StoredAccount {
            email: "ana@exemplo.com".into(),
            name: "Ana".into(),
            client_id: String::new(),
        });
        let shared_root = BookmarkLocation::Drive {
            email: "ana@exemplo.com".into(),
            space: PinnedDriveSpace::SharedWithMe,
            item_id: String::new(),
            path_names: Vec::new(),
        };
        let resolved_shared_root = resolve_bookmark_location(&s, &shared_root).unwrap();
        assert!(!crate::actions::editable(&resolved_shared_root));
    }

    #[test]
    fn node_path_text_preserves_nested_drive_segments_and_server_recent_uri() {
        let mut s = crate::init();
        s.accounts.push(crate::StoredAccount {
            email: "ana@gmail.com".into(),
            name: "Ana".into(),
            client_id: String::new(),
        });
        let drive_loc = Location::Drive {
            email: "ana@gmail.com".into(),
            space: Space::MyDrive,
            path: vec![("f1".into(), "Projects".into()), ("f2".into(), "2026".into())],
        };
        crate::actions::pin_folder(&mut s, &drive_loc);
        let pin_id = s.bookmarks.pinned[0].id.clone();

        let sv = openexplorer_remote::Server::mega("ana@exemplo.com");
        s.servers.list.push(sv.clone());
        let cloud_area = openexplorer_mega::Area::Cloud.label().to_string();
        let server_loc = crate::servers::folder(&sv, vec![cloud_area.clone(), "Fotos".into()]);
        let server_file = Entry {
            id: "praia.jpg".into(),
            name: "praia.jpg".into(),
            is_dir: false,
            size: Some(12),
            modified: None,
            target: None,
            mime: None,
            md5: None,
            starred: false,
            drive_origin: None,
        };
        crate::actions::record_recent_entry(&mut s, &server_loc, &server_file);
        let rec_id = s.bookmarks.recent[0].id.clone();
        s.bookmarks.set_recent_collapsed(false);

        let all = lines(&s, 0);
        let pin_node = all
            .iter()
            .find_map(|l| match l {
                Line::Node { node, .. } if node.id == NodeId::Pinned(pin_id.clone()) => Some(node),
                _ => None,
            })
            .unwrap();
        let rec_node = all
            .iter()
            .find_map(|l| match l {
                Line::Node { node, .. } if node.id == NodeId::Recent(rec_id.clone()) => Some(node),
                _ => None,
            })
            .unwrap();

        assert_eq!(
            node_path_text(&s, pin_node).as_deref(),
            Some(format!("ana@gmail.com/{}/Projects/2026", t!("common.my_drive")).as_str())
        );
        assert_eq!(
            node_path_text(&s, rec_node).as_deref(),
            Some(format!("mega://ana@exemplo.com/{cloud_area}/Fotos/praia.jpg").as_str())
        );
    }

    #[test]
    fn option_a_sections_meters_and_self_healing() {
        use crate::sidebar::SidebarSection;
        let (mut s, root) = scene("option-a-sections");
        s.accounts.push(crate::StoredAccount {
            email: "ana@gmail.com".into(),
            name: "Ana".into(),
            client_id: String::new(),
        });
        let disk = root.join("Disco");
        s.disk_space.insert(disk.clone(), crate::mounts::DiskSpace { total: 100, free: 40 });
        s.quotas.insert(
            "ana@gmail.com".into(),
            Some(openexplorer_gdrive::Quota { limit: Some(100), usage: 20, in_drive: 20, in_trash: 0 }),
        );

        // Local ON, Cloud OFF: Disk has meter=true (30px), Account has meter=false (ROW_H).
        s.settings.sidebar.local_drive_bars = true;
        s.settings.sidebar.cloud_account_bars = false;
        s.tree.open[0].insert(NodeId::CloudsGroup);
        let all = lines(&s, 0);
        let disk_line = all.iter().find(|l| matches!(l, Line::Node { node, .. } if node.id == NodeId::Disk(disk.clone()))).unwrap();
        let acc_line = all.iter().find(|l| matches!(l, Line::Node { node, .. } if node.id == NodeId::Account("ana@gmail.com".into()))).unwrap();
        assert_eq!(disk_line.height(), METER_ROW_H);
        assert_eq!(acc_line.height(), crate::ROW_H);

        // Local OFF, Cloud ON: Disk loses bar, Account gains bar.
        s.settings.sidebar.local_drive_bars = false;
        s.settings.sidebar.cloud_account_bars = true;
        let all = lines(&s, 0);
        let disk_line = all.iter().find(|l| matches!(l, Line::Node { node, .. } if node.id == NodeId::Disk(disk.clone()))).unwrap();
        let acc_line = all.iter().find(|l| matches!(l, Line::Node { node, .. } if node.id == NodeId::Account("ana@gmail.com".into()))).unwrap();
        assert_eq!(disk_line.height(), crate::ROW_H);
        assert_eq!(acc_line.height(), METER_ROW_H);

        // Ungrouped clouds render a Clouds Section instead of CloudsGroup.
        s.settings.sidebar.group_cloud_accounts = false;
        let ungrouped = lines(&s, 0);
        assert!(ungrouped.iter().any(|l| matches!(l, Line::Section { section: SidebarSection::Clouds, .. })));
        assert!(!ungrouped.iter().any(|l| matches!(l, Line::Node { node, .. } if node.id == NodeId::CloudsGroup)));

        // Hiding every section still leaves a single customize trigger so user can recover.
        for sec in SidebarSection::ALL {
            s.settings.sidebar.set_visible(sec, false);
        }
        let healed = lines(&s, 0);
        assert_eq!(healed.len(), 1);
        assert!(matches!(healed[0], Line::Section { show_customize: true, primary_customize: true, .. }));

        // Leaving only an unheaded section (System) visible still provides a customize trigger.
        s.settings.sidebar.set_visible(SidebarSection::System, true);
        let system_only = lines(&s, 0);
        assert!(matches!(
            system_only[0],
            Line::Section { show_customize: true, primary_customize: true, .. }
        ));
    }

    #[test]
    fn follow_opens_collapsed_clouds_group_for_hosted_encrypted_folder_only() {
        use openexplorer_remote::{Protocol, Server};
        let (mut s, _root) = scene("encrypted-chain");
        let nas = Server {
            id: "nas".into(),
            name: "NAS".into(),
            protocol: Protocol::Sftp,
            brand: None,
            host: "127.0.0.1".into(),
            port: 22,
            user: String::new(),
            root: "/".into(),
            key: None,
            host_key: None,
            cert: None,
            connections: 4,
            implicit: false,
            base_id: String::new(),
            base_path: Vec::new(),
            base: None,
        };
        let vault = crate::encrypted::folder_on(&nas, vec!["Docs".into()], "Vault".into());
        let orphan = Server { id: "orphan".into(), name: "Orphan".into(), base: None, ..vault.clone() };
        s.servers.list = vec![nas.clone(), vault.clone()];
        s.settings.sidebar.group_cloud_accounts = true;
        s.tree.kids.insert(NodeId::Server("nas".into(), Vec::new()), Kids::Ready(vec![remote_node(&vault, Vec::new())]));

        let hosted_loc = crate::servers::folder(&vault, Vec::new());
        let hosted_chain: Vec<NodeId> = chain(&s, &hosted_loc).into_iter().map(|n| n.id).collect();
        assert_eq!(
            hosted_chain,
            vec![
                NodeId::CloudsGroup,
                NodeId::Server("nas".into(), Vec::new()),
                NodeId::Server(vault.id.clone(), Vec::new()),
            ]
        );

        assert!(!s.tree.open[0].contains(&NodeId::CloudsGroup));
        s.panes[0].loc = hosted_loc;
        follow(&mut s, 0);
        assert!(s.tree.open[0].contains(&NodeId::CloudsGroup), "follow must open CloudsGroup for hosted crypt folder");
        let rendered = lines(&s, 0);
        assert!(rendered.iter().any(|l| matches!(l, Line::Node { node, on: true, .. } if node.id == NodeId::Server(vault.id.clone(), Vec::new()))));

        let orphan_loc = crate::servers::folder(&orphan, Vec::new());
        let orphan_chain: Vec<NodeId> = chain(&s, &orphan_loc).into_iter().map(|n| n.id).collect();
        assert!(!orphan_chain.contains(&NodeId::CloudsGroup), "orphaned crypt folder must not prepend CloudsGroup");
    }
}
