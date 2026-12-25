//! Dropbox's `content_hash`: the file split in blocks of 4 MiB, each block's SHA-256, and the
//! SHA-256 of those digests one after the other, in hex. Every file's metadata carries it, so a
//! transfer checks what arrived, and a file already on Dropbox with the same bytes isn't sent
//! again.

use std::io::Read;
use std::path::Path;

use sha2::{Digest, Sha256};

pub const BLOCK: usize = 4 << 20;

/// Takes the bytes as they go by.
#[derive(Clone, Default)]
pub struct Hasher {
    whole: Sha256,
    block: Sha256,
    in_block: usize,
}

impl Hasher {
    pub fn update(&mut self, mut data: &[u8]) {
        while !data.is_empty() {
            let take = (BLOCK - self.in_block).min(data.len());
            self.block.update(&data[..take]);
            self.in_block += take;
            data = &data[take..];
            if self.in_block == BLOCK {
                let done = std::mem::take(&mut self.block).finalize();
                self.whole.update(done);
                self.in_block = 0;
            }
        }
    }

    pub fn finish(mut self) -> String {
        if self.in_block > 0 {
            let done = std::mem::take(&mut self.block).finalize();
            self.whole.update(done);
        }
        self.whole.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }
}

/// The block digests of a run of bytes that starts where a block does, as they go by: a part of
/// a file fetched on its own, whose digests [`joined`] with the other parts' give the hash.
#[derive(Default)]
pub struct Blocks {
    digests: Vec<[u8; 32]>,
    block: Sha256,
    in_block: usize,
}

impl Blocks {
    pub fn update(&mut self, mut data: &[u8]) {
        while !data.is_empty() {
            let take = (BLOCK - self.in_block).min(data.len());
            self.block.update(&data[..take]);
            self.in_block += take;
            data = &data[take..];
            if self.in_block == BLOCK {
                self.digests.push(std::mem::take(&mut self.block).finalize().into());
                self.in_block = 0;
            }
        }
    }

    pub fn finish(mut self) -> Vec<[u8; 32]> {
        if self.in_block > 0 {
            self.digests.push(std::mem::take(&mut self.block).finalize().into());
        }
        self.digests
    }
}

/// The hash of a file from its blocks' digests, in order.
pub fn joined(digests: impl IntoIterator<Item = [u8; 32]>) -> String {
    let mut whole = Sha256::new();
    for d in digests {
        whole.update(d);
    }
    whole.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// The hash of what `src` reads, to its end. `stop` is asked between blocks.
pub fn of_reader(src: &mut dyn Read, stop: &dyn Fn() -> bool) -> std::io::Result<String> {
    let mut h = Hasher::default();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        if stop() {
            return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, crate::CANCELLED));
        }
        match src.read(&mut buf) {
            Ok(0) => return Ok(h.finish()),
            Ok(n) => h.update(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

/// Computes Dropbox's `content_hash` for `file` (`size` bytes) across CPU threads in independent
/// 4 MiB blocks using positional reads. Setting `stop` cancels between blocks.
pub fn of_file_parallel(file: &std::fs::File, size: u64, stop: &std::sync::atomic::AtomicBool, mut poll: impl FnMut() -> bool) -> Result<String, String> {
    if size == 0 {
        return if poll() { Ok(joined(std::iter::empty())) } else { Err(crate::CANCELLED.into()) };
    }
    let block_u64 = BLOCK as u64;
    let count = size.div_ceil(block_u64) as usize;
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get()).min(8).min(count);
    let digests: Vec<std::sync::Mutex<Option<[u8; 32]>>> = (0..count).map(|_| std::sync::Mutex::new(None)).collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let failed: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
    let fail = |e: String| {
        failed.lock().unwrap_or_else(|p| p.into_inner()).get_or_insert(e);
    };
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                let (digests, next, failed) = (&digests, &next, &failed);
                scope.spawn(move || {
                    let mut buf = vec![0u8; 256 << 10];
                    loop {
                        if failed.lock().unwrap_or_else(|p| p.into_inner()).is_some() {
                            return;
                        }
                        if stop.load(std::sync::atomic::Ordering::Relaxed) {
                            fail(crate::CANCELLED.into());
                            return;
                        }
                        let idx = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if idx >= count {
                            return;
                        }
                        let mut at = idx as u64 * block_u64;
                        let end = (at + block_u64).min(size);
                        let mut h = Sha256::new();
                        while at < end {
                            let take = buf.len().min((end - at) as usize);
                            match openexplorer_cloud::segmented::read_at(file, &mut buf[..take], at) {
                                Ok(0) => {
                                    fail("unexpected EOF while verifying content_hash".into());
                                    return;
                                }
                                Ok(n) => {
                                    h.update(&buf[..n]);
                                    at += n as u64;
                                }
                                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                                Err(e) => {
                                    fail(e.to_string());
                                    return;
                                }
                            }
                        }
                        let digest: [u8; 32] = h.finalize().into();
                        *digests[idx].lock().unwrap_or_else(|p| p.into_inner()) = Some(digest);
                    }
                })
            })
            .collect();
        while !handles.iter().all(|h| h.is_finished()) {
            if !poll() {
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    });
    if let Some(err) = failed.into_inner().unwrap_or_else(|p| p.into_inner()) {
        return Err(err);
    }
    let ordered: Vec<[u8; 32]> = digests
        .into_iter()
        .map(|d| d.into_inner().unwrap_or_else(|p| p.into_inner()).expect("every block hashed"))
        .collect();
    Ok(joined(ordered))
}

/// The hash of a file on this computer.
pub fn of_file(path: &Path, stop: &dyn Fn() -> bool) -> std::io::Result<String> {
    of_reader(&mut std::fs::File::open(path)?, stop)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(d: &[u8]) -> String {
        d.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// By the definition: the digest of the blocks' digests.
    fn by_definition(data: &[u8]) -> String {
        let mut all = Vec::new();
        for block in data.chunks(BLOCK) {
            all.extend_from_slice(&Sha256::digest(block));
        }
        hex(&Sha256::digest(&all))
    }

    #[test]
    fn the_hash_follows_its_definition_whatever_the_reads() {
        // An empty file has no block: the hash of nothing.
        assert_eq!(Hasher::default().finish(), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        let data: Vec<u8> = (0..(2 * BLOCK + 12_345)).map(|i| (i * 31 % 251) as u8).collect();
        for cut in [1usize, 1000, BLOCK - 1, BLOCK, BLOCK + 7] {
            let mut h = Hasher::default();
            for piece in data.chunks(cut) {
                h.update(piece);
            }
            assert_eq!(h.finish(), by_definition(&data), "pieces of {cut}");
        }
        // Exactly one block isn't followed by an empty one.
        assert_eq!(of_reader(&mut &data[..BLOCK], &|| false).unwrap(), by_definition(&data[..BLOCK]));
        // It's not the plain SHA-256 of the bytes once there's more than one block.
        assert_ne!(by_definition(&data), hex(&Sha256::digest(&data)));
    }

    #[test]
    fn parallel_hash_matches_definition_across_sizes() {
        let dir = std::env::temp_dir();
        for (tag, len) in [("zero", 0usize), ("small", 12_345), ("one-block", BLOCK), ("multi", 2 * BLOCK + 12_345)] {
            let p = dir.join(format!("oe-dbx-parhash-{tag}-{}.bin", std::process::id()));
            let data: Vec<u8> = (0..len).map(|i| ((i * 37 + 11) % 251) as u8).collect();
            std::fs::write(&p, &data).unwrap();
            let f = std::fs::File::open(&p).unwrap();
            let stop = std::sync::atomic::AtomicBool::new(false);
            let got = of_file_parallel(&f, data.len() as u64, &stop, || true).unwrap();
            assert_eq!(got, by_definition(&data), "size {len}");
            drop(f);
            let _ = std::fs::remove_file(&p);
        }
    }
}
