//! Open Box accounts: folder path resolution, paginated listings, quota, mkdir, rename/move,
//! server-side copy, trash / restore / permanent delete, shared links, events polling, and
//! sealed disk cache persistence.
//!
//! Virtual top layout (`/`):
//! - `All Files` (Box root folder ID `"0"`)
//! - `Trash` (`/2.0/folders/trash/items`)

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Instant;

use openexplorer_i18n::t;
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use serde_json::{Value, json};

use crate::api::{Api, Fail, Hosts, store_hook};
use crate::cache::{self, MAX_FOLDERS, Secret, Snapshot};
use crate::meta::{Entry, Quota, TrashItem, disambiguate_trash_names, parse_entry, parse_trash_item, parse_user, same_name, split_parent, split_path};
use crate::oauth::Tokens;
use crate::store::normal_email;
use crate::{ClientConfig, Result};

const PATH_ENC: &AsciiSet = &CONTROLS.add(b' ').add(b'/').add(b'?').add(b'#').add(b'%').add(b'&').add(b'+');
const PAGE_LIMIT: u32 = 1000;
const LIST_FIELDS: &str = "id,type,name,size,modified_at,content_modified_at,sha1,etag,parent";
const TRASH_FIELDS: &str = "id,type,name,size,modified_at,trashed_at,path_collection";
const USER_FIELDS: &str = "id,name,login,space_amount,space_used,max_upload_size";

/// Virtual top-level areas under `/`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Area {
    Files,
    Trash,
}

impl Area {
    pub const ALL: [Area; 2] = [Area::Files, Area::Trash];

    pub fn label(self) -> &'static str {
        match self {
            Area::Files => t!("box.all_files"),
            Area::Trash => t!("box.trash"),
        }
    }

    /// Parses either English or Portuguese area labels case-insensitively.
    pub fn of(name: &str) -> Option<Area> {
        let lower = name.trim().to_lowercase();
        match lower.as_str() {
            "all files" | "todos os arquivos" | "my files" | "meus arquivos" => Some(Area::Files),
            "trash" | "lixeira" | "recycle bin" => Some(Area::Trash),
            _ => None,
        }
    }
}

/// Summary of changes detected by `/2.0/events`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Changes {
    pub folders: HashSet<String>,
    pub trash: bool,
    pub all: bool,
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        !self.all && !self.trash && self.folders.is_empty()
    }
}

#[derive(Clone)]
pub(crate) struct StreamEntry {
    pub(crate) session: u64,
    pub(crate) size: u64,
    pub(crate) url: String,
    pub(crate) url_at: Instant,
}

#[derive(Default)]
pub(crate) struct State {
    /// Cached folder listings by Box folder ID (`"0"` is All Files root).
    pub(crate) folders: HashMap<String, Vec<Entry>>,
    pub(crate) stream_position: Option<String>,
    /// Last fetched trash listing, keyed in lookup by `shown_name`.
    pub(crate) trash: Vec<TrashItem>,
    pub(crate) dirty: bool,
}

/// An open, thread-safe handle to one Box account.
pub struct Account {
    pub email: String,
    pub name: String,
    pub user_id: String,
    pub api: Api,
    pub(crate) state: Mutex<State>,
    pub(crate) stream_cache: Mutex<HashMap<String, StreamEntry>>,
    cache_file: Option<(PathBuf, Secret)>,
    cache_mark: u64,
    forgotten: AtomicBool,
    token_gate: Arc<Mutex<bool>>,
}

fn enc(seg: &str) -> String {
    utf8_percent_encode(seg, PATH_ENC).to_string()
}

/// Parses an account path into its virtual area and segments beneath it.
pub fn parse_area(path: &str) -> Option<(Area, Vec<&str>)> {
    let segs = split_path(path)?;
    let first = *segs.first()?;
    let area = Area::of(first)?;
    Some((area, segs[1..].to_vec()))
}

impl Account {
    pub fn open(email: String, name: String, user_id: String, api: Api) -> Account {
        let cache_key = api.refresh_token();
        Self::open_with_options(email, name, user_id, api, cache_key, Arc::new(Mutex::new(false)))
    }

    pub(crate) fn open_with_options(
        email: String,
        name: String,
        user_id: String,
        api: Api,
        cache_key: Option<String>,
        token_gate: Arc<Mutex<bool>>,
    ) -> Account {
        let normal = normal_email(&email);
        let cache_mark = cache::mark();
        let cache_file = cache_key
            .zip(cache::file_of(&normal))
            .map(|(ck, file)| (file, Secret::of(&user_id, &ck)));
        let mut initial = State::default();
        if let Some((file, secret)) = &cache_file
            && let Ok(snap) = cache::read(file, secret)
        {
            initial.folders = snap.folders;
            initial.stream_position = snap.stream_position;
        }
        Account {
            email: normal,
            name,
            user_id,
            api,
            state: Mutex::new(initial),
            stream_cache: Mutex::new(HashMap::new()),
            cache_file,
            cache_mark,
            forgotten: AtomicBool::new(false),
            token_gate,
        }
    }

    pub fn me(&self) -> Result<crate::meta::UserInfo> {
        let v = self.api.get_json(&format!("/users/me?fields={USER_FIELDS}")).map_err(String::from)?;
        parse_user(&v).ok_or_else(|| t!("box.unexpected_user_info").into())
    }

    pub fn quota(&self) -> Result<Quota> {
        Ok(self.me()?.quota)
    }

    /// Returns cached child entries for `dir` without making network calls.
    pub fn kept(&self, dir: &str) -> Option<Vec<Entry>> {
        let segs = split_path(dir)?;
        if segs.is_empty() {
            return Some(Area::ALL.into_iter().map(area_entry).collect());
        }
        let area = Area::of(segs[0])?;
        if area == Area::Trash {
            return None;
        }
        let st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut id = "0".to_string();
        for seg in &segs[1..] {
            let children = st.folders.get(&id)?;
            let found = children.iter().find(|e| e.dir && same_name(&e.name, seg))?;
            id = found.id.clone();
        }
        st.folders.get(&id).cloned()
    }

    /// Clears the cached listing of `dir` (and refreshes on the next `list`).
    pub fn forget(&self, dir: &str) {
        let Some((Area::Files, segs)) = parse_area(dir) else { return };
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut id = "0".to_string();
        for seg in segs {
            let Some(next) = st.folders.get(&id).and_then(|v| v.iter().find(|e| e.dir && same_name(&e.name, seg))).map(|e| e.id.clone()) else {
                return;
            };
            id = next;
        }
        st.folders.remove(&id);
    }

    /// Lists all items in `dir`.
    pub fn list(&self, dir: &str) -> Result<Vec<Entry>> {
        let mut out = Vec::new();
        self.list_paged(dir, &mut |items, _| {
            out.extend(items);
            true
        })?;
        Ok(out)
    }

    /// Lists `dir` page-by-page, streaming each page to `page_cb(items, has_more)`.
    pub fn list_paged(&self, dir: &str, page_cb: &mut dyn FnMut(Vec<Entry>, bool) -> bool) -> Result<()> {
        let segs = split_path(dir).ok_or_else(|| t!("box.not_found").to_string())?;
        if segs.is_empty() {
            let _ = page_cb(Area::ALL.into_iter().map(area_entry).collect(), false);
            return Ok(());
        }
        let area = Area::of(segs[0]).ok_or_else(|| t!("box.not_found").to_string())?;
        if area == Area::Trash {
            if segs.len() > 1 {
                return Err(t!("box.trash_subfolder_unsupported").into());
            }
            let trashed = self.list_trash()?;
            let items: Vec<Entry> = trashed
                .into_iter()
                .map(|ti| Entry {
                    id: ti.id,
                    name: ti.shown_name,
                    dir: ti.dir,
                    size: ti.size,
                    modified: ti.trashed_at,
                    sha1: String::new(),
                    etag: String::new(),
                    parent_id: String::new(),
                })
                .collect();
            let _ = page_cb(items, false);
            return Ok(());
        }
        let folder_id = self.resolve_folder_id(&segs[1..])?;
        let all = self.list_folder_id_paged(&folder_id, page_cb)?;
        self.store_folder_listing(&folder_id, all);
        Ok(())
    }

    pub(crate) fn list_folder_id(&self, folder_id: &str) -> Result<Vec<Entry>> {
        let mut out = Vec::new();
        let all = self.list_folder_id_paged(folder_id, &mut |page, _| {
            out.extend(page);
            true
        })?;
        self.store_folder_listing(folder_id, all.clone());
        Ok(all)
    }

    fn list_folder_id_paged(&self, folder_id: &str, page_cb: &mut dyn FnMut(Vec<Entry>, bool) -> bool) -> Result<Vec<Entry>> {
        let mut all = Vec::new();
        let mut marker: Option<String> = None;
        loop {
            let query = match &marker {
                Some(m) => format!("/folders/{folder_id}/items?fields={LIST_FIELDS}&limit={PAGE_LIMIT}&usemarker=true&marker={}", enc(m)),
                None => format!("/folders/{folder_id}/items?fields={LIST_FIELDS}&limit={PAGE_LIMIT}&usemarker=true"),
            };
            let v = self.api.get_json(&query).map_err(String::from)?;
            let entries: Vec<Entry> = v
                .get("entries")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(parse_entry).collect())
                .unwrap_or_default();
            let next_marker = v
                .get("next_marker")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty() && Some(*s) != marker.as_deref())
                .map(ToString::to_string);
            let has_more = next_marker.is_some();
            all.extend(entries.clone());
            if !page_cb(entries, has_more) || !has_more {
                break;
            }
            marker = next_marker;
        }
        Ok(all)
    }

    pub(crate) fn store_folder_listing(&self, folder_id: &str, entries: Vec<Entry>) {
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if st.folders.len() >= MAX_FOLDERS && !st.folders.contains_key(folder_id) {
            st.folders.clear();
        }
        st.folders.insert(folder_id.to_string(), entries);
        st.dirty = true;
    }

    pub(crate) fn note_entry(&self, parent_id: &str, entry: Entry) {
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(list) = st.folders.get_mut(parent_id) {
            if let Some(pos) = list.iter().position(|e| e.id == entry.id || same_name(&e.name, &entry.name)) {
                list[pos] = entry;
            } else {
                list.push(entry);
            }
            st.dirty = true;
        }
    }

    pub(crate) fn note_removed(&self, parent_id: &str, item_id: &str) {
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(list) = st.folders.get_mut(parent_id) {
            list.retain(|e| e.id != item_id);
            st.dirty = true;
        }
        st.folders.remove(item_id);
    }

    pub(crate) fn cached_folder_id(&self, segs: &[&str]) -> Option<String> {
        let st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut id = "0".to_string();
        for seg in segs {
            let children = st.folders.get(&id)?;
            let found = children.iter().find(|e| e.dir && same_name(&e.name, seg))?;
            id = found.id.clone();
        }
        Some(id)
    }

    /// Resolves segments beneath `All Files` to a Box folder ID.
    pub(crate) fn resolve_folder_id(&self, segs: &[&str]) -> Result<String> {
        let mut id = "0".to_string();
        for seg in segs {
            let next = self.find_child(&id, seg)?;
            let Some(entry) = next else {
                return Err(t!("box.not_found").into());
            };
            if !entry.dir {
                return Err(t!("box.not_a_folder").into());
            }
            id = entry.id;
        }
        Ok(id)
    }

    pub(crate) fn find_child(&self, parent_id: &str, name: &str) -> Result<Option<Entry>> {
        if let Some(cached) = self.state.lock().unwrap_or_else(PoisonError::into_inner).folders.get(parent_id).cloned()
            && let Some(hit) = cached.into_iter().find(|e| same_name(&e.name, name))
        {
            return Ok(Some(hit));
        }
        let fresh = self.list_folder_id(parent_id)?;
        Ok(fresh.into_iter().find(|e| same_name(&e.name, name)))
    }

    pub(crate) fn find_child_fresh(&self, parent_id: &str, name: &str) -> Result<Option<Entry>> {
        let fresh = self.list_folder_id(parent_id)?;
        Ok(fresh.into_iter().find(|e| same_name(&e.name, name)))
    }

    pub(crate) fn invalidate_folder(&self, folder_id: &str) {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).folders.remove(folder_id);
    }

    /// Resolves an item path to `(parent_id, Entry)`.
    pub(crate) fn resolve_item(&self, path: &str) -> Result<(String, Entry)> {
        let Some((area, segs)) = parse_area(path) else {
            return Err(t!("box.not_found").into());
        };
        if area != Area::Files || segs.is_empty() {
            return Err(t!("box.cant_modify_root").into());
        }
        let parent_id = self.resolve_folder_id(&segs[..segs.len() - 1])?;
        let leaf = segs[segs.len() - 1];
        let entry = self.find_child(&parent_id, leaf)?.ok_or_else(|| t!("box.not_found").to_string())?;
        Ok((parent_id, entry))
    }

    /// Resolves an item path bypassing the cache for the leaf parent folder so destructive
    /// mutations and ID-based overwrites never act on a stale item ID after an external move.
    pub(crate) fn resolve_item_fresh(&self, path: &str) -> Result<(String, Entry)> {
        let Some((area, segs)) = parse_area(path) else {
            return Err(t!("box.not_found").into());
        };
        if area != Area::Files || segs.is_empty() {
            return Err(t!("box.cant_modify_root").into());
        }
        let parent_id = self.resolve_folder_id(&segs[..segs.len() - 1])?;
        let leaf = segs[segs.len() - 1];
        let entry = self.find_child_fresh(&parent_id, leaf)?.ok_or_else(|| t!("box.not_found").to_string())?;
        Ok((parent_id, entry))
    }

    /// Returns metadata for `path`, or `Ok(None)` if not found.
    pub fn stat(&self, path: &str) -> Result<Option<Entry>> {
        self.stat_inner(path, false)
    }

    /// Like [`Account::stat`], but always asks Box for the latest folder listing
    /// instead of reading the cached folder tree.
    pub fn stat_now(&self, path: &str) -> Result<Option<Entry>> {
        self.stat_inner(path, true)
    }

    fn stat_inner(&self, path: &str, fresh: bool) -> Result<Option<Entry>> {
        let Some(segs) = split_path(path) else {
            return Ok(None);
        };
        if segs.is_empty() {
            return Ok(Some(Entry {
                id: "root".into(),
                name: String::new(),
                dir: true,
                size: 0,
                modified: None,
                sha1: String::new(),
                etag: String::new(),
                parent_id: String::new(),
            }));
        }
        let Some(area) = Area::of(segs[0]) else {
            return Ok(None);
        };
        if segs.len() == 1 {
            return Ok(Some(area_entry(area)));
        }
        if area == Area::Trash {
            let trashed = self.list_trash()?;
            let leaf = segs[1];
            return Ok(trashed.into_iter().find(|t| same_name(&t.shown_name, leaf)).map(|ti| Entry {
                id: ti.id,
                name: ti.shown_name,
                dir: ti.dir,
                size: ti.size,
                modified: ti.trashed_at,
                sha1: String::new(),
                etag: String::new(),
                parent_id: String::new(),
            }));
        }
        let mut parent_id = "0".to_string();
        for (idx, seg) in segs[1..].iter().enumerate() {
            let is_last = idx + 1 == segs.len() - 1;
            let child = if fresh {
                self.find_child_fresh(&parent_id, seg)?
            } else {
                self.find_child(&parent_id, seg)?
            };
            let Some(child) = child else {
                return Ok(None);
            };
            if is_last {
                return Ok(Some(child));
            }
            if !child.dir {
                return Ok(None);
            }
            parent_id = child.id;
        }
        Ok(None)
    }

    /// Creates folder `path` inside `All Files`.
    pub fn mkdir(&self, path: &str) -> Result<Entry> {
        let Some((Area::Files, segs)) = parse_area(path) else {
            return Err(t!("box.cant_create_here").into());
        };
        if segs.is_empty() {
            return Err(t!("box.cant_create_here").into());
        }
        let parent_id = self.resolve_folder_id(&segs[..segs.len() - 1])?;
        let name = segs[segs.len() - 1];
        let body = json!({ "name": name, "parent": { "id": parent_id } });
        let v = self.api.post_json("/folders", &body, false).map_err(String::from)?;
        let e = parse_entry(&v).ok_or_else(|| t!("box.unexpected_answer_short").to_string())?;
        self.note_entry(&parent_id, e.clone());
        Ok(e)
    }

    /// Renames or moves `from` to `to` (both inside `All Files`).
    pub fn rename(&self, from: &str, to: &str) -> Result<Entry> {
        let (src_parent, src) = self.resolve_item_fresh(from)?;
        let Some((Area::Files, dst_segs)) = parse_area(to) else {
            return Err(t!("box.cant_move_here").into());
        };
        if dst_segs.is_empty() {
            return Err(t!("box.cant_move_here").into());
        }
        let dst_parent = self.resolve_folder_id(&dst_segs[..dst_segs.len() - 1])?;
        let dst_name = dst_segs[dst_segs.len() - 1];
        let mut body = serde_json::Map::new();
        body.insert("name".into(), json!(dst_name));
        if dst_parent != src_parent {
            body.insert("parent".into(), json!({ "id": dst_parent }));
        }
        let endpoint = if src.dir { format!("/folders/{}", src.id) } else { format!("/files/{}", src.id) };
        let v = self.api.put_json(&endpoint, &Value::Object(body)).map_err(String::from)?;
        let updated = parse_entry(&v).ok_or_else(|| t!("box.unexpected_answer_short").to_string())?;
        if dst_parent != src_parent {
            self.note_removed(&src_parent, &src.id);
        }
        self.note_entry(&dst_parent, updated.clone());
        Ok(updated)
    }

    /// Server-side copy of a file or folder within `All Files`.
    pub fn copy(&self, from: &str, to: &str) -> Result<Entry> {
        let (_, src) = self.resolve_item_fresh(from)?;
        let Some((Area::Files, dst_segs)) = parse_area(to) else {
            return Err(t!("box.cant_copy_here").into());
        };
        if dst_segs.is_empty() {
            return Err(t!("box.cant_copy_here").into());
        }
        let dst_parent = self.resolve_folder_id(&dst_segs[..dst_segs.len() - 1])?;
        let dst_name = dst_segs[dst_segs.len() - 1];
        let body = json!({ "parent": { "id": dst_parent }, "name": dst_name });
        let endpoint = if src.dir { format!("/folders/{}/copy", src.id) } else { format!("/files/{}/copy", src.id) };
        let v = self.api.post_json(&endpoint, &body, false).map_err(String::from)?;
        let copied = parse_entry(&v).ok_or_else(|| t!("box.unexpected_answer_short").to_string())?;
        self.note_entry(&dst_parent, copied.clone());
        Ok(copied)
    }

    /// Moves `path` to Box Trash. Returns `(id, is_dir, name)` for undo.
    pub fn trash(&self, path: &str) -> Result<(String, bool, String)> {
        let (parent_id, item) = self.resolve_item_fresh(path)?;
        let endpoint = if item.dir {
            format!("/folders/{}?recursive=true", item.id)
        } else {
            format!("/files/{}", item.id)
        };
        self.api.delete(&endpoint).map_err(String::from)?;
        self.note_removed(&parent_id, &item.id);
        Ok((item.id, item.dir, item.name))
    }

    /// Removes a folder ONLY if Box agrees it is empty (no `recursive=true`).
    pub fn remove_empty_dir(&self, path: &str) -> Result<()> {
        let (parent_id, item) = self.resolve_item_fresh(path)?;
        if !item.dir {
            return Err(t!("box.not_a_folder").into());
        }
        self.api.delete(&format!("/folders/{}", item.id)).map_err(String::from)?;
        self.note_removed(&parent_id, &item.id);
        Ok(())
    }

    /// Moves an item to trash by ID (used by undo).
    pub fn trash_id(&self, id: &str, is_dir: bool) -> Result<()> {
        let endpoint = if is_dir { format!("/folders/{id}?recursive=true") } else { format!("/files/{id}") };
        self.api.delete(&endpoint).map_err(String::from)?;
        self.state.lock().unwrap_or_else(PoisonError::into_inner).folders.clear();
        Ok(())
    }

    /// Lists all items currently in Box Trash and refreshes the in-memory origin index.
    pub fn list_trash(&self) -> Result<Vec<TrashItem>> {
        let mut all = Vec::new();
        let mut marker: Option<String> = None;
        loop {
            let query = match &marker {
                Some(m) => format!("/folders/trash/items?fields={TRASH_FIELDS}&limit={PAGE_LIMIT}&usemarker=true&marker={}", enc(m)),
                None => format!("/folders/trash/items?fields={TRASH_FIELDS}&limit={PAGE_LIMIT}&usemarker=true"),
            };
            let v = self.api.get_json(&query).map_err(String::from)?;
            if let Some(arr) = v.get("entries").and_then(Value::as_array) {
                all.extend(arr.iter().filter_map(parse_trash_item));
            }
            match v.get("next_marker").and_then(Value::as_str).filter(|s| !s.is_empty() && Some(*s) != marker.as_deref()) {
                Some(nm) => marker = Some(nm.to_string()),
                None => break,
            }
        }
        // Sort deterministically so disambiguated names (`dup (2).txt`) stay stable across listings.
        all.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.id.cmp(&b.id)));
        disambiguate_trash_names(&mut all);
        self.state.lock().unwrap_or_else(PoisonError::into_inner).trash = all.clone();
        Ok(all)
    }

    /// Original folder path of a trashed item by its Box item ID.
    pub fn trash_origin_by_id(&self, id: &str) -> Option<String> {
        let st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.trash.iter().find(|ti| ti.id == id).map(|ti| {
            if ti.origin.is_empty() {
                Area::Files.label().to_string()
            } else {
                format!("{}/{}", Area::Files.label(), ti.origin)
            }
        })
    }

    /// Original folder path of a trashed item by its displayed name.
    pub fn trash_origin(&self, shown_name: &str) -> Option<String> {
        let st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.trash.iter().find(|ti| same_name(&ti.shown_name, shown_name)).map(|ti| {
            if ti.origin.is_empty() {
                Area::Files.label().to_string()
            } else {
                format!("{}/{}", Area::Files.label(), ti.origin)
            }
        })
    }

    /// Restores a trashed file or folder by Box item ID.
    pub fn restore_id(&self, id: &str, is_dir: bool) -> Result<()> {
        let endpoint = if is_dir { format!("/folders/{id}") } else { format!("/files/{id}") };
        let _ = self.api.post_json(&endpoint, &json!({}), false).map_err(String::from)?;
        self.state.lock().unwrap_or_else(PoisonError::into_inner).folders.clear();
        Ok(())
    }

    /// Permanently deletes a trashed file or folder by Box item ID.
    pub fn purge_id(&self, id: &str, is_dir: bool) -> Result<()> {
        let endpoint = if is_dir { format!("/folders/{id}/trash") } else { format!("/files/{id}/trash") };
        self.api.delete(&endpoint).map_err(String::from)?;
        Ok(())
    }

    /// Permanently deletes an active item by moving it to Trash and then purging it.
    pub fn purge_active(&self, path: &str) -> Result<()> {
        let (id, is_dir, _) = self.trash(path)?;
        self.purge_id(&id, is_dir)
    }

    /// Restores multiple trashed items by `(id, is_dir)`.
    pub fn bin_restore_ids(&self, items: &[(String, bool)]) -> (Vec<String>, Option<String>) {
        self.bin_action_ids(items, false)
    }

    /// Permanently deletes multiple trashed items by `(id, is_dir)`.
    pub fn bin_purge_ids(&self, items: &[(String, bool)]) -> (Vec<String>, Option<String>) {
        self.bin_action_ids(items, true)
    }

    fn bin_action_ids(&self, items: &[(String, bool)], permanent: bool) -> (Vec<String>, Option<String>) {
        let mut done_ids = Vec::new();
        for (id, is_dir) in items {
            let res = if permanent {
                self.purge_id(id, *is_dir)
            } else {
                self.restore_id(id, *is_dir)
            };
            match res {
                Ok(()) => done_ids.push(id.clone()),
                Err(e) => {
                    self.remove_trash_ids(&done_ids);
                    return (done_ids, Some(e));
                }
            }
        }
        self.remove_trash_ids(&done_ids);
        (done_ids, None)
    }

    /// Restores multiple trashed items by their displayed names.
    pub fn bin_restore(&self, shown_names: &[String]) -> (Vec<String>, Option<String>) {
        self.bin_action(shown_names, false)
    }

    /// Permanently deletes multiple trashed items by their displayed names.
    pub fn bin_purge(&self, shown_names: &[String]) -> (Vec<String>, Option<String>) {
        self.bin_action(shown_names, true)
    }

    fn bin_action(&self, shown_names: &[String], permanent: bool) -> (Vec<String>, Option<String>) {
        // Resolve against the already-displayed Trash snapshot so positional twin labels
        // (`dup (2).txt`) never shift onto a different Box item ID before a permanent delete.
        let cached = self.state.lock().unwrap_or_else(PoisonError::into_inner).trash.clone();
        let items = if cached.is_empty() {
            match self.list_trash() {
                Ok(v) => v,
                Err(e) => return (Vec::new(), Some(e)),
            }
        } else {
            cached
        };
        let mut done = Vec::new();
        let mut done_ids = Vec::new();
        for name in shown_names {
            let Some(item) = items.iter().find(|ti| same_name(&ti.shown_name, name)) else {
                self.remove_trash_ids(&done_ids);
                return (done, Some(t!("box.not_found").into()));
            };
            let res = if permanent {
                self.purge_id(&item.id, item.dir)
            } else {
                self.restore_id(&item.id, item.dir)
            };
            match res {
                Ok(()) => {
                    done.push(name.clone());
                    done_ids.push(item.id.clone());
                }
                Err(e) => {
                    self.remove_trash_ids(&done_ids);
                    return (done, Some(e));
                }
            }
        }
        self.remove_trash_ids(&done_ids);
        (done, None)
    }

    fn remove_trash_ids(&self, ids: &[String]) {
        if ids.is_empty() {
            return;
        }
        self.state.lock().unwrap_or_else(PoisonError::into_inner).trash.retain(|ti| !ids.contains(&ti.id));
    }

    /// Empties Box Trash completely and returns how many items were permanently deleted.
    pub fn bin_empty(&self) -> Result<usize> {
        let items = self.list_trash()?;
        if items.is_empty() {
            return Ok(0);
        }
        let results = openexplorer_cloud::each(&items, 4, |ti| self.purge_id(&ti.id, ti.dir));
        let mut deleted = 0usize;
        let mut deleted_ids = Vec::new();
        let mut first_err = None;
        for (ti, r) in items.iter().zip(results) {
            match r {
                Ok(()) => {
                    deleted += 1;
                    deleted_ids.push(ti.id.clone());
                }
                Err(e) => {
                    first_err.get_or_insert(e);
                }
            }
        }
        self.remove_trash_ids(&deleted_ids);
        if let Some(e) = first_err {
            return Err(e);
        }
        Ok(deleted)
    }

    /// Reads the existing open shared link for `path`, if any.
    pub fn link_of(&self, path: &str) -> Result<Option<String>> {
        let (_, item) = self.resolve_item(path)?;
        let endpoint = if item.dir {
            format!("/folders/{}?fields=shared_link", item.id)
        } else {
            format!("/files/{}?fields=shared_link", item.id)
        };
        let v = self.api.get_json(&endpoint).map_err(String::from)?;
        Ok(v.pointer("/shared_link/url").and_then(Value::as_str).map(str::to_string))
    }

    /// Creates an open shared link for `path` and returns its URL.
    pub fn create_link(&self, path: &str) -> Result<String> {
        let (_, item) = self.resolve_item(path)?;
        let endpoint = if item.dir {
            format!("/folders/{}?fields=shared_link", item.id)
        } else {
            format!("/files/{}?fields=shared_link", item.id)
        };
        let v = self.api.put_json(&endpoint, &json!({ "shared_link": { "access": "open" } })).map_err(String::from)?;
        v.pointer("/shared_link/url")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| t!("box.unexpected_answer_short").into())
    }

    /// Removes the shared link from `path`.
    pub fn remove_link(&self, path: &str) -> Result<()> {
        let (_, item) = self.resolve_item(path)?;
        let endpoint = if item.dir {
            format!("/folders/{}?fields=shared_link", item.id)
        } else {
            format!("/files/{}?fields=shared_link", item.id)
        };
        let _ = self.api.put_json(&endpoint, &json!({ "shared_link": Value::Null })).map_err(String::from)?;
        Ok(())
    }

    /// Polls `/2.0/events?stream_type=changes` and invalidates affected cached folders.
    pub fn poll(&self) -> Result<Changes> {
        let pos = self.state.lock().unwrap_or_else(PoisonError::into_inner).stream_position.clone();
        let query = match pos {
            Some(p) => format!("/events?stream_type=changes&stream_position={}", enc(&p)),
            None => "/events?stream_type=changes&stream_position=now".to_string(),
        };
        let v = self.api.get_json(&query).map_err(String::from)?;
        let next_pos = v
            .get("next_stream_position")
            .and_then(|n| n.as_str().map(str::to_string).or_else(|| n.as_i64().map(|x| x.to_string())));
        let mut changes = Changes::default();
        let mut seen_sources: Vec<(String, Option<String>)> = Vec::new();
        if let Some(entries) = v.get("entries").and_then(Value::as_array) {
            for ev in entries {
                let kind = ev.get("event_type").and_then(Value::as_str).unwrap_or("");
                if matches!(kind, "ITEM_TRASH" | "ITEM_UNDELETE_VIA_TRASH") {
                    changes.trash = true;
                }
                let parent_id = ev.pointer("/source/parent/id").and_then(Value::as_str);
                if let Some(pid) = parent_id {
                    changes.folders.insert(pid.to_string());
                }
                if let Some(src_id) = ev.pointer("/source/id").and_then(Value::as_str) {
                    if ev.pointer("/source/type").and_then(Value::as_str) == Some("folder") {
                        changes.folders.insert(src_id.to_string());
                    }
                    seen_sources.push((src_id.to_string(), parent_id.map(str::to_string)));
                }
            }
        }
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(np) = next_pos {
            st.stream_position = Some(np);
            st.dirty = true;
        }
        // Box's ITEM_MOVE event only reports the new parent, so also invalidate any cached
        // previous parent still holding the moved item ID.
        for (src_id, new_parent) in seen_sources {
            for (fid, items) in &st.folders {
                if new_parent.as_deref() != Some(fid.as_str()) && items.iter().any(|e| e.id == src_id) {
                    changes.folders.insert(fid.clone());
                }
            }
        }
        for id in &changes.folders {
            st.folders.remove(id);
        }
        Ok(changes)
    }

    pub fn save_cache(&self) {
        let Some((file, secret)) = &self.cache_file else { return };
        let snap = {
            let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if !st.dirty {
                return;
            }
            st.dirty = false;
            Snapshot { folders: st.folders.clone(), stream_position: st.stream_position.clone() }
        };
        let _ = cache::write_unless(file, secret, &snap, &self.forgotten, self.cache_mark);
    }

    pub fn forget_cache(&self) {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).folders.clear();
        self.state.lock().unwrap_or_else(PoisonError::into_inner).stream_position = None;
    }

    pub fn mark_forgotten(&self) {
        let mut fg = self.token_gate.lock().unwrap_or_else(PoisonError::into_inner);
        *fg = true;
        self.forgotten.store(true, Ordering::SeqCst);
        if let Some((file, _)) = &self.cache_file {
            cache::forget_file(file);
        }
        crate::store::forget_refresh_token(&self.email);
        crate::store::forget_cache_key(&self.email);
    }

    /// Ensures a parent folder path exists, returning its Box folder ID.
    pub(crate) fn ensure_parent(&self, path: &str) -> Result<(String, String)> {
        let Some((parent_dir, name)) = split_parent(path) else {
            return Err(t!("box.cant_create_here").into());
        };
        let Some((Area::Files, segs)) = parse_area(&parent_dir) else {
            return Err(t!("box.cant_create_here").into());
        };
        let parent_id = self.resolve_folder_id(&segs)?;
        Ok((parent_id, name))
    }

    /// Checks whether a Box path is affected by `changes` (best-effort via cached folder IDs).
    pub fn changes_touch(&self, changes: &Changes, path: &str) -> bool {
        if changes.all {
            return true;
        }
        let Some(segs) = split_path(path) else {
            return false;
        };
        let Some(first) = segs.first() else {
            return !changes.is_empty();
        };
        match Area::of(first) {
            Some(Area::Trash) => changes.trash,
            Some(Area::Files) => match self.cached_folder_id(&segs[1..]) {
                Some(id) => changes.folders.contains(&id),
                None => !changes.folders.is_empty(),
            },
            None => false,
        }
    }
}

fn area_entry(area: Area) -> Entry {
    Entry {
        id: match area { Area::Files => "0", Area::Trash => "trash" }.into(),
        name: area.label().into(),
        dir: true,
        size: 0,
        modified: None,
        sha1: String::new(),
        etag: String::new(),
        parent_id: String::new(),
    }
}

/// Extracts conflicting item `(id, is_dir)` from a Box `409 item_name_in_use` error.
pub(crate) fn conflict_item(fail: &Fail) -> Option<(String, bool)> {
    let Fail::Status { context_info, .. } = fail else { return None };
    let conflicts = context_info.get("conflicts")?;
    let first = match conflicts {
        Value::Array(arr) => arr.first()?,
        obj @ Value::Object(_) => obj,
        _ => return None,
    };
    let id = first.get("id").and_then(Value::as_str)?.to_string();
    let is_dir = first.get("type").and_then(Value::as_str) == Some("folder");
    Some((id, is_dir))
}

// ---------------------------------------------------------------------------------------------
// Open accounts registry

static OPEN: LazyLock<Mutex<HashMap<String, Arc<Account>>>> = LazyLock::new(Default::default);
static OPENING: LazyLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = LazyLock::new(Default::default);

pub fn cached(email: &str) -> Option<Arc<Account>> {
    OPEN.lock().unwrap_or_else(PoisonError::into_inner).get(&normal_email(email)).cloned()
}

fn open_gate(key: &str) -> Arc<Mutex<()>> {
    OPENING.lock().unwrap_or_else(PoisonError::into_inner).entry(key.to_string()).or_default().clone()
}

/// Opens a stored account from its keyring refresh token, reusing any already open handle.
/// Serialized per email so concurrent callers never create two handles sharing a single-use
/// Box refresh token.
pub fn reach(email: &str) -> Result<Arc<Account>> {
    let key = normal_email(email);
    if let Some(a) = cached(&key) {
        return Ok(a);
    }
    let gate = open_gate(&key);
    let _opening = gate.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(a) = cached(&key) {
        return Ok(a);
    }
    let store = crate::store::Store::at(crate::config_dir().join("box-accounts.json"));
    let meta = store.accounts().into_iter().find(|a| a.email == key);
    let client_id = meta.as_ref().map(|a| a.client_id.as_str()).unwrap_or("");
    let cfg = ClientConfig::for_account(client_id)?;
    let refresh = crate::store::refresh_token(&key)?;
    let cache_key = crate::store::ensure_cache_key(&key);
    let forgotten = Arc::new(Mutex::new(false));
    let api = Api::new(Hosts::default(), &cfg.client_id, &cfg.client_secret, &refresh, Some(store_hook(key.clone(), Arc::clone(&forgotten))));
    let user_id = meta.as_ref().map(|a| a.user_id.clone()).unwrap_or_default();
    let name = meta.as_ref().map(|a| a.name.clone()).unwrap_or_default();
    let account = Arc::new(Account::open_with_options(key.clone(), name, user_id, api, cache_key, forgotten));
    OPEN.lock().unwrap_or_else(PoisonError::into_inner).insert(key, account.clone());
    Ok(account)
}

/// Finishes a browser login: fetches `/users/me`, saves the refresh token in the OS keyring,
/// and registers the open account handle.
pub fn connect(cfg: &ClientConfig, tokens: &Tokens) -> Result<Arc<Account>> {
    let refresh = tokens.refresh_token.as_deref().ok_or_else(|| t!("box.no_refresh_token").to_string())?;
    let api = Api::logged_in(
        Hosts::default(),
        &cfg.client_id,
        &cfg.client_secret,
        refresh,
        &tokens.access_token,
        tokens.expires_in,
        None,
    );
    let probe = Account::open_with_options(String::new(), String::new(), String::new(), api, None, Arc::new(Mutex::new(false)));
    let me = probe.me()?;
    let current_refresh = probe.api.refresh_token().unwrap_or_else(|| refresh.to_string());
    let (current_access, current_expires) = probe.api.current_access().unwrap_or_else(|| (tokens.access_token.clone(), tokens.expires_in));
    let email = normal_email(&me.email);
    let gate = open_gate(&email);
    let _opening = gate.lock().unwrap_or_else(PoisonError::into_inner);
    let existing = cached(&email);
    if let Some(ref old) = existing {
        // Hold old.token_gate across writing the new refresh token so an in-flight refresh on
        // the replaced handle can never overwrite the newly-connected account's keyring entry.
        let mut old_fg = old.token_gate.lock().unwrap_or_else(PoisonError::into_inner);
        crate::store::set_refresh_token(&email, &current_refresh)?;
        *old_fg = true;
        old.forgotten.store(true, Ordering::SeqCst);
    } else {
        crate::store::set_refresh_token(&email, &current_refresh)?;
    }
    let cache_key = crate::store::ensure_cache_key(&email);
    let forgotten = Arc::new(Mutex::new(false));
    let live_api = Api::logged_in(
        Hosts::default(),
        &cfg.client_id,
        &cfg.client_secret,
        &current_refresh,
        &current_access,
        current_expires,
        Some(store_hook(email.clone(), Arc::clone(&forgotten))),
    );
    let account = Arc::new(Account::open_with_options(email.clone(), me.name, me.id, live_api, cache_key, forgotten));
    let replaced = OPEN.lock().unwrap_or_else(PoisonError::into_inner).insert(email, account.clone());
    if let Some(old) = replaced {
        *old.token_gate.lock().unwrap_or_else(PoisonError::into_inner) = true;
        old.forgotten.store(true, Ordering::SeqCst);
    }
    Ok(account)
}

/// Disconnects `email`: serializes with `reach()`/`connect()` via `open_gate`, removes the
/// handle, marks its credentials forgotten, clears its cache and keyring entries without holding
/// `OPEN`, and revokes the token off-thread.
pub fn disconnect(email: &str) {
    let key = normal_email(email);
    let gate = open_gate(&key);
    let account = {
        let _opening = gate.lock().unwrap_or_else(PoisonError::into_inner);
        let account = OPEN.lock().unwrap_or_else(PoisonError::into_inner).remove(&key);
        if let Some(ref acc) = account {
            acc.mark_forgotten();
        } else {
            if let Some(file) = cache::file_of(&key) {
                cache::forget_file(&file);
            }
            crate::store::forget_refresh_token(&key);
            crate::store::forget_cache_key(&key);
        }
        account
    };
    if let Some(account) = account {
        std::thread::spawn(move || account.api.revoke_current());
    }
}

pub fn save_caches() {
    let accounts: Vec<Arc<Account>> = OPEN.lock().unwrap_or_else(PoisonError::into_inner).values().cloned().collect();
    for a in accounts {
        a.save_cache();
    }
}

pub(crate) fn forget_kept() {
    let accounts: Vec<Arc<Account>> = OPEN.lock().unwrap_or_else(PoisonError::into_inner).values().cloned().collect();
    for a in accounts {
        a.forget_cache();
    }
}

/// Clears cached stream download URLs after wake (stale connections).
pub fn woke() {
    let accounts: Vec<Arc<Account>> = OPEN.lock().unwrap_or_else(PoisonError::into_inner).values().cloned().collect();
    for a in accounts {
        a.stream_cache.lock().unwrap_or_else(PoisonError::into_inner).clear();
    }
}

/// Registers an in-memory/fake account under `email` for tests.
#[cfg(any(test, feature = "fake"))]
pub fn adopt(email: &str, account: Arc<Account>) {
    OPEN.lock().unwrap_or_else(PoisonError::into_inner).insert(normal_email(email), account);
}
