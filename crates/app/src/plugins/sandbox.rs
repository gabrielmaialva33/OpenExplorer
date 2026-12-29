//! Filesystem confinement, move validation, and plugin storage serialization.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use rune_psychoscript::Data;

use super::{MAX_STORAGE_BYTES, PluginPermissions};
use crate::model::Location;

pub(super) const MAX_READ_TEXT_BYTES: usize = 256 * 1024;
const MAX_STORAGE_DEPTH: usize = 32;

pub(crate) fn effective_roots(
    shared: &Arc<Mutex<Vec<PathBuf>>>,
    action_roots: &Arc<Mutex<Vec<PathBuf>>>,
) -> Vec<PathBuf> {
    let mut roots = shared.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let ars = action_roots.lock().unwrap_or_else(|e| e.into_inner());
    for ar in ars.iter() {
        if !roots.iter().any(|r| r == ar) {
            roots.push(ar.clone());
        }
    }
    roots
}

pub(crate) struct ValidatedMove {
    pub sources: Vec<PathBuf>,
    pub dst: PathBuf,
    pub folders: Vec<(String, usize)>,
    pub reload: Vec<Location>,
}

pub(crate) fn validate_move_request(
    raw_paths: &[String],
    raw_to: &str,
    roots: &[PathBuf],
) -> Result<ValidatedMove, String> {
    let raw_to_path = Path::new(raw_to);
    if !raw_to_path.is_absolute() {
        return Err("destination path must be absolute".into());
    }
    let clean_to = normalize_lexical(raw_to_path)
        .ok_or_else(|| "path traversal (`..`) is not allowed".to_string())?;
    let to_meta = std::fs::symlink_metadata(&clean_to).map_err(|e| e.to_string())?;
    if to_meta.file_type().is_symlink() {
        return Err("symlinks cannot be used as a move destination".into());
    }
    if !to_meta.is_dir() {
        return Err("destination path must be an existing folder".into());
    }
    let canon_to = check_confined_no_symlinks(&clean_to, roots)?;

    if raw_paths.is_empty() {
        return Ok(ValidatedMove {
            sources: Vec::new(),
            dst: clean_to,
            folders: Vec::new(),
            reload: Vec::new(),
        });
    }

    let mut sources = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut folder_counts: HashMap<String, usize> = HashMap::new();
    let mut reload_paths: Vec<PathBuf> = vec![clean_to.clone()];
    let mut reload_seen: HashSet<PathBuf> = HashSet::from([canon_to.clone()]);

    for raw_src in raw_paths {
        let src_path = Path::new(raw_src);
        if !src_path.is_absolute() {
            return Err("source path must be absolute".into());
        }
        let clean_src = normalize_lexical(src_path)
            .ok_or_else(|| "path traversal (`..`) is not allowed".to_string())?;
        let meta = std::fs::symlink_metadata(&clean_src).map_err(|e| e.to_string())?;
        if meta.file_type().is_symlink() {
            return Err("symlinks cannot be moved by plugins".into());
        }
        if !meta.is_file() {
            return Err("only regular files can be moved by plugins".into());
        }
        let parent = clean_src
            .parent()
            .ok_or_else(|| "source path has no parent folder".to_string())?;
        let canon_parent = check_confined_no_symlinks(parent, roots)?;
        let canon_src = check_confined_no_symlinks(&clean_src, roots)?;
        if !seen.insert(canon_src) {
            continue;
        }
        if canon_parent == canon_to {
            continue;
        }
        let label = canon_parent
            .strip_prefix(&canon_to)
            .ok()
            .and_then(|rel| rel.components().next())
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .or_else(|| parent.file_name().map(|n| n.to_string_lossy().into_owned()))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| parent.display().to_string());
        *folder_counts.entry(label).or_default() += 1;
        if reload_seen.insert(canon_parent) {
            reload_paths.push(parent.to_path_buf());
        }
        sources.push(clean_src);
    }

    let mut folders: Vec<(String, usize)> = folder_counts.into_iter().collect();
    folders.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let reload = reload_paths.into_iter().map(Location::Local).collect();

    Ok(ValidatedMove {
        sources,
        dst: clean_to,
        folders,
        reload,
    })
}

fn component_eq(a: Component<'_>, b: Component<'_>) -> bool {
    if crate::ops::IGNORES_CASE {
        a.as_os_str().to_string_lossy().to_lowercase() == b.as_os_str().to_string_lossy().to_lowercase()
    } else {
        a == b
    }
}

/// Whether `candidate` sits inside `root` (component-by-component, respecting platform case rules).
pub(super) fn is_within_root(candidate: &Path, root: &Path) -> bool {
    let mut cand = candidate.components();
    for rc in root.components() {
        let Some(cc) = cand.next() else {
            return false;
        };
        if !component_eq(cc, rc) {
            return false;
        }
    }
    true
}

/// Normalizes a path without touching disk, rejecting `..` traversal and Windows verbatim/device prefixes (`\\?\`, `\\.\`).
pub(super) fn normalize_lexical(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::ParentDir => return None,
            Component::CurDir => {}
            Component::Prefix(p)
                if matches!(
                    p.kind(),
                    Prefix::Verbatim(_)
                        | Prefix::VerbatimUNC(_, _)
                        | Prefix::VerbatimDisk(_)
                        | Prefix::DeviceNS(_)
                ) =>
            {
                return None;
            }
            other => out.push(other.as_os_str()),
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

/// Pre-canonicalized `(normalized_lexical, canonical)` root pair for fast batch confinement checks.
pub(super) fn prepare_roots(roots: &[PathBuf]) -> Vec<(PathBuf, PathBuf)> {
    roots
        .iter()
        .filter_map(|root| {
            let norm = normalize_lexical(root)?;
            let canon = std::fs::canonicalize(root).ok()?;
            Some((norm, canon))
        })
        .collect()
}

/// Checks `clean_path` against pre-canonicalized roots with no intermediate symlinks.
pub(super) fn check_confined_no_symlinks_prepared(
    clean_path: &Path,
    prepared: &[(PathBuf, PathBuf)],
) -> Result<PathBuf, String> {
    let canon = std::fs::canonicalize(clean_path).map_err(|e| e.to_string())?;
    for (norm_root, canon_root) in prepared {
        if is_within_root(&canon, canon_root) && is_within_root(clean_path, norm_root) {
            let root_comps = norm_root.components().count();
            let mut cur = PathBuf::new();
            for (i, comp) in clean_path.components().enumerate() {
                cur.push(comp.as_os_str());
                if i >= root_comps {
                    let meta = std::fs::symlink_metadata(&cur).map_err(|e| e.to_string())?;
                    if meta.file_type().is_symlink() {
                        return Err("symlinks are not allowed in plugin paths".into());
                    }
                }
            }
            return Ok(canon);
        }
    }
    Err("path is outside allowed plugin roots".into())
}

/// Verifies `clean_path` sits inside a root both canonically and lexically with no intermediate symlinks.
pub(super) fn check_confined_no_symlinks(clean_path: &Path, roots: &[PathBuf]) -> Result<PathBuf, String> {
    let prepared = prepare_roots(roots);
    check_confined_no_symlinks_prepared(clean_path, &prepared)
}

/// Zero-I/O lexical pre-check for `ui.image` on the UI thread (full symlink safety is checked off-thread).
pub(crate) fn check_confined_lexical(path: &Path, roots: &[PathBuf]) -> bool {
    let Some(norm_path) = normalize_lexical(path) else {
        return false;
    };
    roots.iter().any(|root| {
        normalize_lexical(root).is_some_and(|norm_root| is_within_root(&norm_path, &norm_root))
    })
}

/// Disk-backed confinement check for `@openexplorer` (`list`, `walk`) and `ui.image`.
pub(crate) fn check_confined_disk(path: &Path, roots: &[PathBuf]) -> Result<PathBuf, String> {
    if normalize_lexical(path).is_none() {
        return Err("path traversal (`..`) is not allowed".into());
    }
    let canon = std::fs::canonicalize(path).map_err(|e| e.to_string())?;
    for root in roots {
        if let Ok(canon_root) = std::fs::canonicalize(root)
            && is_within_root(&canon, &canon_root)
        {
            return Ok(canon);
        }
    }
    Err("path is outside allowed plugin roots".into())
}

pub(super) fn verify_image_path(path: &Path, roots: &[PathBuf]) -> Result<PathBuf, String> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if meta.file_type().is_symlink() {
        return Err("symlink images are not allowed".into());
    }
    let canon = check_confined_disk(path, roots)?;
    if !canon.is_file() {
        return Err("image path is not a regular file".into());
    }
    Ok(canon)
}

fn modified_secs(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

pub(crate) fn list_dir_confined(path: &Path, roots: &[PathBuf]) -> Result<Vec<Data>, String> {
    let canon = check_confined_disk(path, roots)?;
    let rd = std::fs::read_dir(&canon).map_err(|e| e.to_string())?;
    let mut rows: Vec<(String, Data)> = Vec::new();
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(meta) = std::fs::symlink_metadata(entry.path()) else { continue };
        if meta.file_type().is_symlink() {
            continue;
        }
        let is_dir = meta.is_dir();
        let size = if is_dir { 0 } else { i64::try_from(meta.len()).unwrap_or(i64::MAX) };
        let modified = modified_secs(&meta);
        let mut map = BTreeMap::new();
        map.insert("name".into(), Data::String(name.clone()));
        map.insert("isDir".into(), Data::Bool(is_dir));
        map.insert("size".into(), Data::Integer(size));
        map.insert("modified".into(), Data::Integer(modified));
        rows.push((name, Data::Map(map)));
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(rows.into_iter().map(|(_, d)| d).collect())
}

pub(crate) fn walk_dir_confined(path: &Path, roots: &[PathBuf], live: impl Fn() -> bool) -> Result<Vec<Data>, String> {
    let canon = check_confined_disk(path, roots)?;
    let mut stack = vec![(canon, String::new())];
    let mut rows: Vec<(String, Data)> = Vec::new();
    while let Some((dir, prefix)) = stack.pop() {
        if !live() {
            return Err("cancelled".into());
        }
        let rd = std::fs::read_dir(&dir).map_err(|e| e.to_string())?;
        for entry in rd.flatten() {
            if !live() {
                return Err("cancelled".into());
            }
            let child = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&child) else { continue };
            if meta.file_type().is_symlink() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let rel = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
            if meta.is_dir() {
                stack.push((child, rel));
            } else if meta.is_file() {
                let size = i64::try_from(meta.len()).unwrap_or(i64::MAX);
                let mut map = BTreeMap::new();
                map.insert("path".into(), Data::String(rel.clone()));
                map.insert("size".into(), Data::Integer(size));
                rows.push((rel, Data::Map(map)));
            }
        }
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(rows.into_iter().map(|(_, d)| d).collect())
}

pub(super) fn effective_perms(
    declared: &Arc<Mutex<PluginPermissions>>,
    granted: &Arc<Mutex<PluginPermissions>>,
) -> PluginPermissions {
    let dec = declared.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let gr = granted.lock().unwrap_or_else(|e| e.into_inner()).clone();
    dec.effective_against(&gr)
}

pub(super) fn data_to_json(d: &Data, depth: usize, budget: &mut usize) -> Result<serde_json::Value, String> {
    use serde_json::Value as J;
    if depth > MAX_STORAGE_DEPTH {
        return Err("plugin storage value exceeds maximum nesting depth".into());
    }
    let charge = |budget: &mut usize, cost: usize| -> Result<(), String> {
        *budget = budget
            .checked_sub(cost)
            .ok_or_else(|| "plugin storage size limit exceeded".to_string())?;
        Ok(())
    };
    charge(budget, 4)?;
    match d {
        Data::Nil => Ok(J::Null),
        Data::Bool(b) => Ok(J::Bool(*b)),
        Data::Integer(i) => Ok(J::from(*i)),
        Data::Number(n) => Ok(serde_json::Number::from_f64(*n).map_or(J::Null, J::Number)),
        Data::String(s) => {
            charge(budget, s.len())?;
            Ok(J::String(s.clone()))
        }
        Data::Bytes(b) => {
            charge(budget, b.len() * 4)?;
            Ok(J::Array(b.iter().map(|&x| J::from(x)).collect()))
        }
        Data::List(items) => {
            let mut arr = Vec::with_capacity(items.len().min(1024));
            for item in items {
                arr.push(data_to_json(item, depth + 1, budget)?);
            }
            Ok(J::Array(arr))
        }
        Data::Map(fields) => {
            let mut obj = serde_json::Map::new();
            for (k, v) in fields {
                charge(budget, k.len())?;
                obj.insert(k.clone(), data_to_json(v, depth + 1, budget)?);
            }
            Ok(J::Object(obj))
        }
    }
}

pub(super) fn json_to_data(v: &serde_json::Value, depth: usize) -> Data {
    use serde_json::Value as J;
    if depth > MAX_STORAGE_DEPTH {
        return Data::Nil;
    }
    match v {
        J::Null => Data::Nil,
        J::Bool(b) => Data::Bool(*b),
        J::Number(n) => n
            .as_i64()
            .map_or_else(|| Data::Number(n.as_f64().unwrap_or(0.0)), Data::Integer),
        J::String(s) => Data::String(s.clone()),
        J::Array(items) => Data::List(items.iter().map(|x| json_to_data(x, depth + 1)).collect()),
        J::Object(fields) => Data::Map(
            fields
                .iter()
                .map(|(k, val)| (k.clone(), json_to_data(val, depth + 1)))
                .collect(),
        ),
    }
}

pub(super) fn load_plugin_storage(path: &Path) -> BTreeMap<String, serde_json::Value> {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return BTreeMap::new();
    };
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_STORAGE_BYTES as u64 {
        return BTreeMap::new();
    }
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub(crate) fn check_action_confined_path(path: &Path, roots: &[PathBuf], need_dir: bool) -> Result<PathBuf, String> {
    let clean = normalize_lexical(path).ok_or_else(|| "path traversal (`..`) is not allowed".to_string())?;
    if !clean.is_absolute() {
        return Err("expected an absolute path".into());
    }
    let meta = std::fs::symlink_metadata(&clean).map_err(|e| e.to_string())?;
    if meta.file_type().is_symlink() {
        return Err("symlinks are not allowed in plugin paths".into());
    }
    if need_dir && !meta.is_dir() {
        return Err("expected a folder path".into());
    }
    check_confined_no_symlinks(&clean, roots)?;
    Ok(clean)
}

pub(super) fn read_text_confined(path: &Path, roots: &[PathBuf]) -> Result<String, String> {
    let clean = normalize_lexical(path).ok_or_else(|| "path traversal (`..`) is not allowed".to_string())?;
    if !clean.is_absolute() {
        return Err("expected an absolute path".into());
    }
    let meta = std::fs::symlink_metadata(&clean).map_err(|e| e.to_string())?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("readText requires a regular non-symlink file".into());
    }
    if meta.len() > MAX_READ_TEXT_BYTES as u64 {
        return Err("file exceeds 256 KB readText limit".into());
    }
    let canon = check_confined_no_symlinks(&clean, roots)?;
    use std::io::Read as _;
    let file = std::fs::File::open(&canon).map_err(|e| e.to_string())?;
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("readText requires a regular non-symlink file".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_READ_TEXT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > MAX_READ_TEXT_BYTES {
        return Err("file exceeds 256 KB readText limit".into());
    }
    String::from_utf8(bytes).map_err(|_| "file is not valid UTF-8 text".into())
}
