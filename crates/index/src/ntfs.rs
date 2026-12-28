//! An NTFS volume's files: its MFT read whole into a [`Tree`], then kept current from the
//! volume's USN journal, where NTFS records every change, even those made while nothing ran.
//! Both need an administrator's access to the raw volume (`\\.\C:`): the service's.

use std::time::UNIX_EPOCH;

use ntfs_reader::{HistorySize, Journal, JournalOptions, MftScan, NextUsn, NtfsAttributeType, NtfsFile, NtfsReaderError, Reason, UsnRecord, Volume};

use openexplorer_i18n::{t, tr};

use crate::tree::{self, Tree};

const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;

fn device(letter: char) -> String {
    format!(r"\\.\{letter}:")
}

fn err(what: &str, e: NtfsReaderError) -> String {
    format!("{what}: {e}")
}

fn flags(attributes: u32, is_dir: bool) -> u8 {
    let mut f = 0;
    if is_dir {
        f |= tree::DIR;
    }
    if attributes & FILE_ATTRIBUTE_HIDDEN != 0 {
        f |= tree::HIDDEN;
    }
    if attributes & FILE_ATTRIBUTE_SYSTEM != 0 {
        f |= tree::SYSTEM;
    }
    f
}

/// Every file and folder of the volume `letter`, from its MFT. Each file is held under one
/// name (Windows' own when it has several hard links).
pub fn scan(letter: char) -> Result<Tree, String> {
    let volume = Volume::new(device(letter)).map_err(|e| err(t!("index.open_the_volume"), e))?;
    let mut scan = MftScan::new(volume).map_err(|e| err(t!("index.read_the_mft"), e))?;
    let mut t = Tree::new(&format!("{letter}:\\"));
    let records = scan.record_count() as usize;
    t.reserve(records, records * 20);
    // `t` is the tree here.
    while let Some(chunk) = scan.next_chunk().map_err(|e| err(openexplorer_i18n::t!("index.read_the_mft"), e))? {
        for file in chunk.files() {
            add(&mut t, &file);
        }
    }
    t.shrink();
    Ok(t)
}

fn add(t: &mut Tree, file: &NtfsFile) {
    let Some(name) = file.best_name() else { return };
    let (mut attributes, mut modified, mut size) = (0, 0, 0);
    for a in file.attributes() {
        match a.attribute_type() {
            Some(NtfsAttributeType::StandardInformation) => {
                if let Some(si) = a.standard_information() {
                    attributes = si.file_attributes();
                    modified = si.modified().unix_timestamp().clamp(0, u32::MAX as i64) as u32;
                }
            }
            Some(NtfsAttributeType::Data) if a.name().is_none() => size = a.value_size().unwrap_or(0),
            _ => {}
        }
    }
    let is_dir = file.is_directory();
    t.set(file.number() as u32, name.parent_number() as u32, &name.to_string(), flags(attributes, is_dir), if is_dir { 0 } else { size }, modified);
}

/// The volume's journal, read from now on: opened before [`scan`], so what changes during the
/// scan is read after it. Created when the volume has none.
pub fn journal(letter: char) -> Result<Journal, String> {
    let open = || Journal::new(Volume::new(device(letter))?, JournalOptions { reason_mask: Reason::ALL, next_usn: NextUsn::Next, max_history_size: HistorySize::Limited(0) });
    match open() {
        Err(NtfsReaderError::JournalNotActive) => {
            create_journal(letter)?;
            open().map_err(|e| err(t!("index.open_the_usn_journal"), e))
        }
        other => other.map_err(|e| err(t!("index.open_the_usn_journal"), e)),
    }
}

/// Turns on the volume's USN journal, as `fsutil usn createjournal` does: 32 MB, growing by 8.
fn create_journal(letter: char) -> Result<(), String> {
    use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE};
    use windows::Win32::Storage::FileSystem::{CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Ioctl::{CREATE_USN_JOURNAL_DATA, FSCTL_CREATE_USN_JOURNAL};
    use windows::core::HSTRING;
    unsafe {
        let h = CreateFileW(&HSTRING::from(device(letter)), (GENERIC_READ | GENERIC_WRITE).0, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES(0), None).map_err(|e| tr!("index.open_the_volume_error", error = e))?;
        let data = CREATE_USN_JOURNAL_DATA { MaximumSize: 32 << 20, AllocationDelta: 8 << 20 };
        let done = DeviceIoControl(h, FSCTL_CREATE_USN_JOURNAL, Some(&data as *const _ as *const _), size_of::<CREATE_USN_JOURNAL_DATA>() as u32, None, 0, None, None);
        let _ = CloseHandle(h);
        done.map_err(|e| tr!("index.create_the_usn_journal_error", error = e))
    }
}

/// A change read from the journal, ready to apply: what the file is now, or that it's gone.
pub enum Change {
    Gone(u32),
    Now { record: u32, parent: u32, name: String, flags: u8 },
}

/// What `records` say changed. NTFS gathers everything one handle did into the record written
/// when it's closed, so only those are read.
pub fn changes(records: &[UsnRecord]) -> Vec<Change> {
    let number = |id: ntfs_reader::FileId| id.as_reference().map(|r| (r & 0xFFFF_FFFF_FFFF) as u32);
    records
        .iter()
        .filter(|r| r.reason.contains(Reason::CLOSE))
        .filter_map(|r| {
            let record = number(r.file_id)?;
            if r.reason.contains(Reason::FILE_DELETE) {
                return Some(Change::Gone(record));
            }
            let is_dir = r.file_attributes & FILE_ATTRIBUTE_DIRECTORY != 0;
            Some(Change::Now { record, parent: number(r.parent_id)?, name: r.name.to_string_lossy().into_owned(), flags: flags(r.file_attributes, is_dir) })
        })
        .collect()
}

fn stat_path(r: u32, p: &str) -> Option<(u32, u64, u32)> {
    let m = std::fs::symlink_metadata(p).ok()?;
    let modified = m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs().min(u32::MAX as u64) as u32);
    Some((r, if m.is_dir() { 0 } else { m.len() }, modified))
}

/// Applies `changes` to `t`. Sizes and dates aren't in the journal: once the names and folders
/// are in (a file can sit in a folder made in the same batch), each changed file is looked at by
/// its path, without holding `t`, so searches don't wait on the disk.
pub fn apply(t: &std::sync::RwLock<Tree>, changes: Vec<Change>) {
    let mut touched = Vec::new();
    {
        let mut tree = t.write().unwrap();
        for c in changes {
            match c {
                Change::Gone(record) => tree.remove(record),
                Change::Now { record, parent, name, flags } => {
                    let (size, modified) = tree.meta(record).unwrap_or((0, 0));
                    tree.set(record, parent, &name, flags, size, modified);
                    touched.push(record);
                }
            }
        }
        tree.maybe_compact();
    }
    touched.sort_unstable();
    touched.dedup();
    let paths: Vec<(u32, String)> = {
        let tree = t.read().unwrap();
        touched.into_iter().filter_map(|r| tree.path(r).map(|p| (r, p))).collect()
    };
    let stats = collect_stats(&paths);
    let mut tree = t.write().unwrap();
    for (r, size, modified) in stats {
        tree.touch(r, size, modified);
    }
}

fn collect_stats(paths: &[(u32, String)]) -> Vec<(u32, u64, u32)> {
    if paths.len() < 64 {
        return paths.iter().filter_map(|(r, p)| stat_path(*r, p)).collect();
    }
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get().clamp(1, 8));
    if workers <= 1 {
        return paths.iter().filter_map(|(r, p)| stat_path(*r, p)).collect();
    }
    let chunk_size = paths.len().div_ceil(workers);
    std::thread::scope(|scope| {
        let handles: Vec<_> = paths
            .chunks(chunk_size)
            .map(|chunk| {
                scope.spawn(move || {
                    chunk.iter().filter_map(|(r, p)| stat_path(*r, p)).collect::<Vec<_>>()
                })
            })
            .collect();
        let mut out = Vec::with_capacity(paths.len());
        for h in handles {
            if let Ok(part) = h.join() {
                out.extend(part);
            }
        }
        out
    })
}

/// The NTFS volumes on fixed disks, by letter.
pub fn volumes() -> Vec<char> {
    use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW};
    use windows::core::HSTRING;
    const DRIVE_FIXED: u32 = 3;
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| (b'A' + i) as char)
        .filter(|l| {
            let root = HSTRING::from(format!("{l}:\\"));
            let mut fs = [0u16; 32];
            unsafe { GetDriveTypeW(&root) == DRIVE_FIXED && GetVolumeInformationW(&root, None, None, None, None, Some(&mut fs)).is_ok() && String::from_utf16_lossy(&fs).trim_end_matches('\0') == "NTFS" }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::RwLock;

    #[test]
    fn apply_populates_metadata_for_large_batch() {
        let dir = std::env::temp_dir().join(format!("oe-ntfs-apply-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let root = format!("{}\\", dir.display());
        let tree = RwLock::new(Tree::new(&root));
        let mut batch = Vec::with_capacity(100);
        for i in 0..100u32 {
            let name = format!("f_{i:03}.dat");
            let data = vec![b'x'; (i as usize + 1) * 10];
            std::fs::write(dir.join(&name), data).unwrap();
            batch.push(Change::Now { record: 100 + i, parent: tree::ROOT, name, flags: 0 });
        }
        apply(&tree, batch);
        let guard = tree.read().unwrap();
        for i in 0..100u32 {
            let (size, modified) = guard.meta(100 + i).expect("meta populated");
            assert_eq!(size, (i as u64 + 1) * 10);
            assert!(modified > 0);
        }
        drop(guard);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "benchmark"]
    fn ntfs_apply_bench() {
        let dir = std::env::temp_dir().join(format!("oe-ntfs-bench-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut paths = Vec::with_capacity(2000);
        for i in 0..2000u32 {
            let p = dir.join(format!("f_{i:04}.dat"));
            std::fs::write(&p, b"hello").unwrap();
            paths.push((100 + i, p.to_string_lossy().into_owned()));
        }
        let mut serial_ms = Vec::with_capacity(5);
        let mut par_ms = Vec::with_capacity(5);
        for pair in 0..5 {
            let order = if pair % 2 == 0 { [false, true] } else { [true, false] };
            for parallel in order {
                let t = std::time::Instant::now();
                let res = if parallel {
                    collect_stats(&paths)
                } else {
                    paths.iter().filter_map(|(r, p)| stat_path(*r, p)).collect()
                };
                let ms = t.elapsed().as_secs_f64() * 1000.0;
                assert_eq!(res.len(), 2000);
                if parallel {
                    par_ms.push(ms);
                } else {
                    serial_ms.push(ms);
                }
            }
        }
        serial_ms.sort_by(f64::total_cmp);
        par_ms.sort_by(f64::total_cmp);
        println!("ntfs_apply_bench (2000 files): serial {:.2} ms, parallel {:.2} ms [median of 5 alt pairs]", serial_ms[2], par_ms[2]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
