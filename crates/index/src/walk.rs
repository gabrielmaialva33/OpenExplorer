//! A [`Tree`] from walking folders, as any user can: what the service does when it can't read a
//! volume's MFT (not NTFS), and how the index is tried without being an administrator
//! (`openexplorer index console --walk`, the timing example).

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::UNIX_EPOCH;

use crate::tree::{self, ROOT, Tree};

/// Folders listed at once.
const WALKERS: usize = 16;

struct Item {
    record: u32,
    parent: u32,
    name: String,
    flags: u8,
    size: u64,
    modified: u32,
}

#[cfg(windows)]
fn is_reparse_point(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    meta.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
fn is_reparse_point(_: &std::fs::Metadata) -> bool {
    false
}

/// Every file and folder under `root` ("C:\"), listed [`WALKERS`] folders at a time. Folders
/// that can't be read are left out; links to folders aren't followed.
pub fn walk(root: &str) -> Tree {
    walk_with(root, true)
}

fn walk_with(root: &str, use_win: bool) -> Tree {
    let next = AtomicU32::new(ROOT + 19);
    let queue = Mutex::new((VecDeque::from([(PathBuf::from(root), ROOT)]), 0usize));
    let ready = Condvar::new();
    let found = Mutex::new(Vec::<Vec<Item>>::new());
    std::thread::scope(|s| {
        for _ in 0..WALKERS {
            s.spawn(|| {
                let mut mine = Vec::new();
                loop {
                    let (dir, parent) = {
                        let mut q = queue.lock().unwrap();
                        loop {
                            if let Some(d) = q.0.pop_front() {
                                q.1 += 1;
                                break d;
                            }
                            if q.1 == 0 {
                                ready.notify_all();
                                found.lock().unwrap().push(mine);
                                return;
                            }
                            q = ready.wait(q).unwrap();
                        }
                    };
                    let mut sub = Vec::new();
                    #[cfg(windows)]
                    let done = use_win && read_dir_win(&dir, &next, parent, &mut sub, &mut mine).is_some();
                    #[cfg(not(windows))]
                    let (done, _) = (false, use_win);
                    if !done {
                        read_dir_std(&dir, &next, parent, &mut sub, &mut mine);
                    }
                    let mut q = queue.lock().unwrap();
                    q.0.extend(sub);
                    q.1 -= 1;
                    drop(q);
                    ready.notify_all();
                }
            });
        }
    });
    let mut t = Tree::new(root);
    let mut all = found.into_inner().unwrap().into_iter().flatten().collect::<Vec<_>>();
    // In record order, so the arenas are laid out as an MFT read lays them.
    all.sort_unstable_by_key(|i| i.record);
    t.reserve(next.into_inner() as usize, all.iter().map(|i| i.name.len()).sum());
    for i in all {
        t.set(i.record, i.parent, &i.name, i.flags, i.size, i.modified);
    }
    t.shrink();
    t
}

fn read_dir_std(dir: &std::path::Path, next: &AtomicU32, parent: u32, sub: &mut Vec<(PathBuf, u32)>, mine: &mut Vec<Item>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let Ok(meta) = e.metadata() else { continue };
        let record = next.fetch_add(1, Ordering::Relaxed);
        // Junctions and links to folders aren't followed: what they point to is
        // listed where it really is (as the MFT has it).
        let is_dir = meta.is_dir() && !meta.is_symlink() && !is_reparse_point(&meta);
        if is_dir {
            sub.push((e.path(), record));
        }
        let modified = meta.modified().ok().and_then(|m| m.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs().min(u32::MAX as u64) as u32);
        mine.push(Item { record, parent, name: e.file_name().to_string_lossy().into_owned(), flags: if is_dir { tree::DIR } else { 0 }, size: if is_dir { 0 } else { meta.len() }, modified });
    }
}

/// Fast Windows directory listing using `FindFirstFileExW` with `FindExInfoBasic` (skips 8.3
/// short names) and avoiding `PathBuf` allocations for non-directory files. (`LARGE_FETCH` is
/// omitted because `walk` opens many small directories concurrently, where it regressed 500×100
/// synthetic trees.) Returns `None` to fall back to [`read_dir_std`] for long non-extended paths.
#[cfg(windows)]
fn read_dir_win(dir: &std::path::Path, next: &AtomicU32, parent: u32, sub: &mut Vec<(PathBuf, u32)>, mine: &mut Vec<Item>) -> Option<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, HANDLE};
    use windows::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FIND_FIRST_EX_FLAGS,
        FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW,
        WIN32_FIND_DATAW,
    };
    use windows::core::PCWSTR;

    const EPOCH_DIFF_100NS: u64 = 116_444_736_000_000_000;

    let mut pattern: Vec<u16> = dir.as_os_str().encode_wide().collect();
    if pattern.is_empty() {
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
    if !has_verbatim && pattern.len() >= 248 {
        return None;
    }
    pattern.push(0);

    struct FindGuard(HANDLE);
    impl Drop for FindGuard {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a valid search handle returned by `FindFirstFileExW`.
            unsafe {
                let _ = FindClose(self.0);
            }
        }
    }

    let mut data = WIN32_FIND_DATAW::default();
    // SAFETY: `pattern` is NUL-terminated UTF-16 and `data` is valid writable memory.
    let handle = match unsafe {
        FindFirstFileExW(
            PCWSTR(pattern.as_ptr()),
            FindExInfoBasic,
            (&raw mut data).cast(),
            FindExSearchNameMatch,
            None,
            FIND_FIRST_EX_FLAGS(0),
        )
    } {
        Ok(h) => h,
        Err(err) => {
            if err.code().0 as u32 & 0xFFFF == ERROR_FILE_NOT_FOUND.0 {
                return Some(());
            }
            return Some(());
        }
    };
    let _guard = FindGuard(handle);
    loop {
        let len = data.cFileName.iter().position(|&c| c == 0).unwrap_or(data.cFileName.len());
        let raw = &data.cFileName[..len];
        let is_dots = (len == 1 && raw[0] == b'.' as u16)
            || (len == 2 && raw[0] == b'.' as u16 && raw[1] == b'.' as u16);
        if !is_dots && len > 0 {
            let attrs = data.dwFileAttributes;
            let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0 && (attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) == 0;
            let name = String::from_utf16_lossy(raw);
            let record = next.fetch_add(1, Ordering::Relaxed);
            if is_dir {
                sub.push((dir.join(&name), record));
            }
            let size = if is_dir {
                0
            } else {
                (u64::from(data.nFileSizeHigh) << 32) | u64::from(data.nFileSizeLow)
            };
            let ft = (u64::from(data.ftLastWriteTime.dwHighDateTime) << 32)
                | u64::from(data.ftLastWriteTime.dwLowDateTime);
            let modified = (ft.saturating_sub(EPOCH_DIFF_100NS) / 10_000_000).min(u64::from(u32::MAX)) as u32;
            mine.push(Item {
                record,
                parent,
                name,
                flags: if is_dir { tree::DIR } else { 0 },
                size,
                modified,
            });
        }
        // SAFETY: `handle` is live for the lifetime of `_guard`.
        if unsafe { FindNextFileW(handle, &mut data) }.is_err() {
            break;
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::Query;

    #[test]
    fn a_walked_folder_is_searchable() {
        let dir = std::env::temp_dir().join(format!("oe-walk-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Sub Pasta")).unwrap();
        std::fs::write(dir.join("Sub Pasta").join("Relatório.txt"), "abc").unwrap();
        std::fs::write(dir.join("outro.bin"), "").unwrap();
        let sep = std::path::MAIN_SEPARATOR;
        let root = format!("{}{sep}", dir.display());
        let t = walk(&root);
        assert_eq!(t.len(), 3);
        let mut out = Vec::new();
        assert_eq!(t.search(&Query::new("relatorio").unwrap(), None, false, 10, 2, &mut out), 1);
        let row = t.row(out[0]).unwrap();
        assert_eq!(row.path, format!("{root}Sub Pasta{sep}Relatório.txt"));
        assert_eq!((row.is_dir, row.size), (false, 3));
        assert!(t.find(&format!("{root}Sub Pasta")).is_some());
        // Windows names a folder whatever the case; Linux only exactly.
        assert_eq!(t.find(&format!("{root}sub pasta")).is_some(), cfg!(windows));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn walk_win_matches_std() {
        let dir = std::env::temp_dir().join(format!("oe-walk-parity-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Sub Pasta").join("Nested")).unwrap();
        std::fs::create_dir_all(dir.join("Empty")).unwrap();
        std::fs::write(dir.join("Sub Pasta").join("Relatório.txt"), "abcdef").unwrap();
        std::fs::write(dir.join("Sub Pasta").join("Nested").join("empty.bin"), "").unwrap();
        std::fs::write(dir.join("top.dat"), vec![42u8; 4096]).unwrap();
        let root = format!("{}\\", dir.display());
        let win = walk_with(&root, true);
        let std_tree = walk_with(&root, false);
        assert_eq!(win.len(), std_tree.len());
        let collect = |t: &Tree| {
            let mut out = Vec::new();
            for q in ["a", "e", "o", "t", "s", "n"] {
                let mut hits = Vec::new();
                t.search(&Query::new(q).unwrap(), None, false, usize::MAX, 1, &mut hits);
                for r in hits {
                    out.push(t.row(r).unwrap());
                }
            }
            out.sort_by(|a, b| a.path.cmp(&b.path));
            out.dedup();
            out
        };
        assert_eq!(collect(&win), collect(&std_tree));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "benchmark"]
    fn walk_bench() {
        let (dir_owned, root) = if let Ok(p) = std::env::var("OE_BENCH_WALK_DIR") {
            let sep = std::path::MAIN_SEPARATOR;
            let r = if p.ends_with(sep) { p } else { format!("{p}{sep}") };
            (None, r)
        } else {
            let d = std::env::temp_dir().join(format!("oe-walk-bench-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            for i in 0..100 {
                let sub = d.join(format!("d_{i:03}"));
                std::fs::create_dir_all(&sub).unwrap();
                for j in 0..100 {
                    std::fs::write(sub.join(format!("file_{j:03}.txt")), b"x").unwrap();
                }
            }
            let r = format!("{}{}", d.display(), std::path::MAIN_SEPARATOR);
            (Some(d), r)
        };
        let run = |use_win: bool| {
            let _ = walk_with(&root, use_win);
            let mut ms = Vec::with_capacity(5);
            let mut count = 0usize;
            for _ in 0..5 {
                let t = std::time::Instant::now();
                let tree = walk_with(&root, use_win);
                ms.push(t.elapsed().as_secs_f64() * 1000.0);
                count = tree.len();
            }
            ms.sort_by(f64::total_cmp);
            (count, ms[0], ms[2])
        };
        if cfg!(windows) {
            let (c_std, b_std, m_std) = run(false);
            let (c_win, b_win, m_win) = run(true);
            assert_eq!(c_std, c_win);
            println!("walk_bench std: {c_std} items, {b_std:.2} ms best, {m_std:.2} ms median of 5");
            println!("walk_bench win: {c_win} items, {b_win:.2} ms best, {m_win:.2} ms median of 5");
        } else {
            let (c, b, m) = run(false);
            println!("walk_bench: {c} items, {b:.2} ms best, {m:.2} ms median of 5");
        }
        if let Some(d) = dir_owned {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}
