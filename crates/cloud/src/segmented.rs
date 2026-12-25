//! Shared work-stealing segmented download engine for cloud and server providers that support
//! HTTP/protocol byte-range reads.
//!
//! Ported from `openexplorer-gdrive`'s download engine: a file is split into parallel spans inside
//! one preallocated file; each worker writes directly to its offset with `write_at`, abandons a
//! stalled request without blocking cancellation or work-stealing, and when finished takes over
//! the tail of whichever active span would finish last.

use std::fs::File;
use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Files from this size are fetched in parallel segments when requested.
pub const SEGMENT_MIN: u64 = 64 * 1024 * 1024;

/// Default number of parallel segments for a large file.
pub const SEGMENTS: usize = 8;

/// Default work-stealing and stall thresholds: `ask` is the expected wait for a new request's
/// first byte, `after` how long a request must receive before trusting its speed, `min` the
/// smallest tail worth splitting into a new request, and `stall` the quiet time after which a
/// request is abandoned and retried (three times `stall` before its first byte).
pub const SPLIT: Split = Split { ask: 0.7, after: 0.5, min: 256 * 1024, stall: Duration::from_secs(2) };

/// Default number of consecutive zero-progress retries before giving up.
pub const DEFAULT_RETRIES: u32 = 6;

const CHUNK_SIZE: usize = 256 * 1024;
const POLL_MAX: Duration = Duration::from_millis(50);
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);
const WAIT_INTERVAL: Duration = Duration::from_millis(50);
const BACKOFF_TICK: Duration = Duration::from_millis(100);

/// Work-stealing and stall parameters for [`download_file`].
#[derive(Clone, Copy, Debug)]
pub struct Split {
    pub ask: f64,
    pub after: f64,
    pub min: u64,
    pub stall: Duration,
}

/// Configuration for [`download_file`].
#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub pieces: usize,
    pub split: Split,
    pub retries: u32,
    pub cancelled: &'static str,
}

impl Config {
    pub const fn default_with(cancelled: &'static str) -> Self {
        Self { pieces: SEGMENTS, split: SPLIT, retries: DEFAULT_RETRIES, cancelled }
    }
}

/// Outcome of opening a single `[at, end)` byte range.
pub enum RangeOpen {
    /// Opened stream yielding bytes starting at `at`.
    Stream(Box<dyn Read + Send>),
    /// Transient failure worth retrying after `wait` (or default exponential backoff).
    Retry { reason: String, wait: Option<Duration> },
    /// Permanent failure: abort all segments and surface this error.
    Fatal(String),
}

/// Writes all of `buf` into `file` starting at byte offset `at` without modifying the file's
/// shared seek position. Safe to call concurrently from multiple threads.
#[cfg(windows)]
pub fn write_at(file: &File, mut buf: &[u8], mut at: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        match file.seek_write(buf, at) {
            Ok(0) => return Err(std::io::ErrorKind::WriteZero.into()),
            Ok(n) => {
                buf = &buf[n..];
                at += n as u64;
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Writes all of `buf` into `file` starting at byte offset `at` without modifying the file's
/// shared seek position. Safe to call concurrently from multiple threads.
#[cfg(unix)]
pub fn write_at(file: &File, buf: &[u8], at: u64) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.write_all_at(buf, at)
}

#[cfg(windows)]
fn read_at(file: &File, buf: &mut [u8], at: u64) -> std::io::Result<usize> {
    use std::os::windows::fs::FileExt;
    file.seek_read(buf, at)
}

#[cfg(unix)]
fn read_at(file: &File, buf: &mut [u8], at: u64) -> std::io::Result<usize> {
    use std::os::unix::fs::FileExt;
    file.read_at(buf, at)
}

/// Reads `file` sequentially from offset `0` in 256 KiB chunks without depending on mutable
/// seek state on `file`.
pub fn read_file_chunks(file: &File, mut on_chunk: impl FnMut(&[u8]) -> Result<(), String>) -> Result<(), String> {
    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut at = 0u64;
    loop {
        match read_at(file, &mut buf, at) {
            Ok(0) => return Ok(()),
            Ok(n) => {
                on_chunk(&buf[..n])?;
                at += n as u64;
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// A segment: where it is and where it ends (`None`: open-ended), and its current request's
/// timing. Only its own worker advances `at`; an idle worker may pull `until` back to take over
/// its tail.
struct Seg {
    at: u64,
    until: Option<u64>,
    asked: Instant,
    first: Option<Instant>,
    last: Instant,
    from: u64,
}

impl Seg {
    fn new(at: u64, until: Option<u64>) -> Self {
        let now = Instant::now();
        Seg { at, until, asked: now, first: None, last: now, from: at }
    }

    fn left(&self) -> u64 {
        self.until.map_or(0, |u| u.saturating_sub(self.at))
    }

    /// Bytes a second since the first byte arrived, once long enough to trust; 0 when quiet
    /// long enough to look stalled.
    fn speed(&self, split: Split) -> Option<f64> {
        if self.first.is_some() && self.last.elapsed() >= split.stall / 2 {
            return Some(0.0);
        }
        match self.first {
            Some(t) if t.elapsed().as_secs_f64() >= split.after => Some((self.at - self.from) as f64 / t.elapsed().as_secs_f64()),
            Some(_) => None,
            None if self.asked.elapsed().as_secs_f64() >= split.ask * 3.0 => Some(0.0),
            None => None,
        }
    }
}

type Span = Mutex<Seg>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What a worker that finished its span does next.
#[derive(PartialEq, Debug)]
enum Next {
    /// Took over part of another span, now stored in its own slot.
    Took,
    /// Other spans are still active, none worth splitting yet.
    Wait,
    /// Every span is done.
    Done,
}

/// Gives idle worker `idle` the tail of the span that would finish last at its current speed,
/// sized so both finish together accounting for `split.ask`.
fn take_over(spans: &[Span], idle: usize, split: Split) -> Next {
    let (mut last, mut fastest, mut busy) = (None::<(usize, f64)>, 0f64, false);
    for (j, span) in spans.iter().enumerate().filter(|&(j, _)| j != idle) {
        let s = lock(span);
        if s.left() == 0 {
            continue;
        }
        busy = true;
        let Some(v) = s.speed(split) else { continue };
        fastest = fastest.max(v);
        let eta = s.left() as f64 / v.max(1.0);
        if last.is_none_or(|(_, e)| eta > e) {
            last = Some((j, eta));
        }
    }
    if !busy {
        return Next::Done;
    }
    let Some((j, _)) = last else { return Next::Wait };
    let (mid, end) = {
        let mut s = lock(&spans[j]);
        let (Some(rv), Some(end)) = (s.speed(split), s.until) else { return Next::Wait };
        // The slow one keeps x, the taker the rest: x / rv = ask + (rest - x) / rt.
        let rest = s.left() as f64;
        let rt = fastest.max(rv).max(1.0);
        let x = (rv * (split.ask * rt + rest) / (rt + rv)).min(rest) as u64;
        if s.left() - x < split.min {
            return Next::Wait;
        }
        let mid = s.at + x;
        s.until = Some(mid);
        (mid, end)
    };
    *lock(&spans[idle]) = Seg::new(mid, Some(end));
    Next::Took
}

/// Events produced by a range reader thread.
enum Got {
    Opened,
    Bytes(Vec<u8>),
    End,
    Retry { reason: String, wait: Option<Duration> },
    Fatal(String),
}

/// Opens `[at, end)` and reads chunks on a dedicated thread so a hung connect, slow header, or
/// stalled body can be abandoned without blocking cancellation or work-stealing.
fn ask_range(
    open_range: Arc<dyn Fn(u64, u64, Duration) -> RangeOpen + Send + Sync>,
    at: u64,
    end: u64,
    stall: Duration,
) -> std::sync::mpsc::Receiver<Got> {
    let (tx, rx) = std::sync::mpsc::sync_channel(8);
    std::thread::spawn(move || {
        let mut body = match open_range(at, end, stall) {
            RangeOpen::Stream(r) => r,
            RangeOpen::Retry { reason, wait } => {
                let _ = tx.send(Got::Retry { reason, wait });
                return;
            }
            RangeOpen::Fatal(err) => {
                let _ = tx.send(Got::Fatal(err));
                return;
            }
        };
        if tx.send(Got::Opened).is_err() {
            return;
        }
        let mut buf = vec![0u8; CHUNK_SIZE];
        loop {
            let got = match body.read(&mut buf) {
                Ok(0) => Got::End,
                Ok(n) => Got::Bytes(buf[..n].to_vec()),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => Got::Retry { reason: e.to_string(), wait: None },
            };
            let last = !matches!(got, Got::Bytes(_));
            if tx.send(got).is_err() || last {
                return;
            }
        }
    });
    rx
}

/// Sleeps for `delay` in cancel-aware ticks; returns `false` if `stop` turns true.
fn wait_cancelable(delay: Duration, stop: &AtomicBool) -> bool {
    let until = Instant::now() + delay;
    while Instant::now() < until {
        if stop.load(Ordering::Relaxed) {
            return false;
        }
        let left = until.saturating_duration_since(Instant::now());
        std::thread::sleep(left.min(BACKOFF_TICK));
    }
    !stop.load(Ordering::Relaxed)
}

/// Fetches a span until it reaches its (possibly shortened) `until`, retrying transient errors
/// and stalls with exponential backoff. Progress resets the consecutive failure counter.
fn fetch_span(
    file: &File,
    span: &Span,
    cfg: Config,
    open_range: &Arc<dyn Fn(u64, u64, Duration) -> RangeOpen + Send + Sync>,
    total: &AtomicU64,
    stop: &AtomicBool,
    log: &Arc<dyn Fn(&str) + Send + Sync>,
) -> Result<(), String> {
    let mut at = lock(span).at;
    let until = || lock(span).until;
    let mut failures = 0u32;
    let poll = cfg.split.stall.min(POLL_MAX).max(Duration::from_millis(5));
    loop {
        let Some(end) = until() else { return Ok(()) };
        if at >= end {
            return Ok(());
        }
        if stop.load(Ordering::Relaxed) {
            return Err(cfg.cancelled.into());
        }
        let before = at;
        let asked = Instant::now();
        {
            let mut s = lock(span);
            (s.asked, s.first, s.from) = (asked, None, at);
        }
        let answer = ask_range(Arc::clone(open_range), at, end, cfg.split.stall);
        let mut last = asked;
        let mut started = false;
        let (why, retry_wait) = loop {
            if until() == Some(at) {
                return Ok(());
            }
            if stop.load(Ordering::Relaxed) {
                return Err(cfg.cancelled.into());
            }
            let quiet = last.elapsed();
            let limit = if started { cfg.split.stall } else { cfg.split.stall * 3 };
            if quiet >= limit {
                break (format!("nothing for {:.1} s", quiet.as_secs_f64()), None);
            }
            let got = match answer.recv_timeout(poll) {
                Ok(got) => got,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break ("the request ended".into(), None),
            };
            last = Instant::now();
            match got {
                Got::Opened => {
                    started = true;
                }
                Got::Bytes(bytes) => {
                    let (offset, keep) = {
                        let mut s = lock(span);
                        let offset = s.at;
                        let keep = s.until.map_or(bytes.len() as u64, |u| (bytes.len() as u64).min(u.saturating_sub(s.at)));
                        s.at += keep;
                        s.last = last;
                        s.first.get_or_insert(last);
                        (offset, keep as usize)
                    };
                    if keep == 0 {
                        return Ok(());
                    }
                    write_at(file, &bytes[..keep], offset).map_err(|e| e.to_string())?;
                    at += keep as u64;
                    total.fetch_add(keep as u64, Ordering::Relaxed);
                    if until() == Some(at) {
                        return Ok(());
                    }
                    if stop.load(Ordering::Relaxed) {
                        return Err(cfg.cancelled.into());
                    }
                }
                Got::End if until().is_none_or(|u| at >= u) => return Ok(()),
                Got::End => break ("the answer ended early".into(), None),
                Got::Retry { reason, wait } => break (reason, wait),
                Got::Fatal(err) => return Err(err),
            }
        };
        log(&format!("download {at}..{:?}: {why} after {:.1} s and {} bytes; asking again", until(), asked.elapsed().as_secs_f64(), at - before));
        if until() == Some(at) {
            return Ok(());
        }
        if at > before {
            failures = 0;
            continue;
        }
        if failures >= cfg.retries {
            return Err(why);
        }
        let delay = retry_wait.unwrap_or_else(|| Duration::from_secs(1 << failures.min(5)));
        if !wait_cancelable(delay, stop) {
            return Err(cfg.cancelled.into());
        }
        failures += 1;
    }
}

/// Downloads `size` bytes into `file` using up to `cfg.pieces` parallel range workers with
/// work-stealing and stall recovery.
pub fn download_file(
    file: &File,
    size: u64,
    cfg: Config,
    open_range: Arc<dyn Fn(u64, u64, Duration) -> RangeOpen + Send + Sync>,
    mut progress: impl FnMut(u64) -> bool,
    log: Arc<dyn Fn(&str) + Send + Sync>,
) -> Result<(), String> {
    if size == 0 {
        file.set_len(0).map_err(|e| e.to_string())?;
        return if progress(0) { Ok(()) } else { Err(cfg.cancelled.into()) };
    }
    file.set_len(size).map_err(|e| e.to_string())?;
    let pieces = cfg.pieces.max(1) as u64;
    let step = size.div_ceil(pieces);
    let spans: Vec<Span> = (0..pieces)
        .map(|i| (i * step, ((i + 1) * step).min(size)))
        .filter(|(a, b)| a < b)
        .map(|(from, until)| Mutex::new(Seg::new(from, Some(until))))
        .collect();
    let total = AtomicU64::new(0);
    let stop = AtomicBool::new(false);
    let results: Vec<Result<(), String>> = std::thread::scope(|scope| {
        let runs: Vec<_> = (0..spans.len())
            .map(|i| {
                let (spans, total, stop, open_range, log) = (&spans, &total, &stop, &open_range, &log);
                scope.spawn(move || loop {
                    let out = fetch_span(file, &spans[i], cfg, open_range, total, stop, log);
                    if out.is_err() {
                        stop.store(true, Ordering::Relaxed);
                        return out;
                    }
                    loop {
                        if stop.load(Ordering::Relaxed) {
                            return Err(cfg.cancelled.into());
                        }
                        match take_over(spans, i, cfg.split) {
                            Next::Took => break,
                            Next::Done => return Ok(()),
                            Next::Wait => std::thread::sleep(WAIT_INTERVAL),
                        }
                    }
                })
            })
            .collect();
        while !runs.iter().all(|r| r.is_finished()) {
            if !progress(total.load(Ordering::Relaxed)) {
                stop.store(true, Ordering::Relaxed);
            }
            std::thread::sleep(PROGRESS_INTERVAL);
        }
        runs.into_iter().map(|r| r.join().unwrap_or_else(|_| Err("segmented download worker panicked".into()))).collect()
    });
    if let Some(e) = results
        .iter()
        .filter_map(|r| r.as_ref().err())
        .find(|e| e.as_str() != cfg.cancelled)
        .or_else(|| results.iter().find_map(|r| r.as_ref().err()))
    {
        return Err(e.clone());
    }
    if !progress(size) {
        return Err(cfg.cancelled.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;
    use std::io::Cursor;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicUsize;

    const CANCELLED: &str = "cancelled";

    fn temp_file(tag: &str) -> (PathBuf, File) {
        let path = std::env::temp_dir().join(format!("oe-seg-{tag}-{}-{:?}.bin", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_file(&path);
        let file = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).unwrap();
        (path, file)
    }

    fn pattern(len: usize) -> Vec<u8> {
        (0..len as u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect()
    }

    fn noop_log() -> Arc<dyn Fn(&str) + Send + Sync> {
        Arc::new(|_| {})
    }

    fn fast_cfg(pieces: usize, retries: u32) -> Config {
        Config {
            pieces,
            split: Split { ask: 0.02, after: 0.02, min: 16 * 1024, stall: Duration::from_millis(200) },
            retries,
            cancelled: CANCELLED,
        }
    }

    #[test]
    fn eight_segments_write_exact_bytes() {
        let data = Arc::new(pattern(2 * 1024 * 1024 + 137));
        let (path, file) = temp_file("eight");
        let calls = Arc::new(AtomicUsize::new(0));
        let open_data = Arc::clone(&data);
        let open_calls = Arc::clone(&calls);
        let mut last = 0u64;
        let res = download_file(
            &file,
            data.len() as u64,
            fast_cfg(8, 2),
            Arc::new(move |at, end, _| {
                open_calls.fetch_add(1, Ordering::Relaxed);
                RangeOpen::Stream(Box::new(Cursor::new(open_data[at as usize..end as usize].to_vec())))
            }),
            |n| {
                last = n;
                true
            },
            noop_log(),
        );
        res.unwrap();
        assert_eq!(last, data.len() as u64);
        assert!(calls.load(Ordering::Relaxed) >= 8);
        assert_eq!(std::fs::read(&path).unwrap(), *data);
        drop(file);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn zero_byte_file_and_cancel() {
        let (path, file) = temp_file("empty");
        let mut seen = Vec::new();
        download_file(
            &file,
            0,
            Config::default_with(CANCELLED),
            Arc::new(|_, _, _| panic!("must not open range for empty file")),
            |n| {
                seen.push(n);
                true
            },
            noop_log(),
        )
        .unwrap();
        assert_eq!(seen, [0]);
        assert_eq!(std::fs::read(&path).unwrap(), b"");

        let err = download_file(
            &file,
            0,
            Config::default_with(CANCELLED),
            Arc::new(|_, _, _| panic!("must not open range for empty file")),
            |_| false,
            noop_log(),
        );
        assert_eq!(err, Err(CANCELLED.into()));
        drop(file);
        let _ = std::fs::remove_file(path);
    }

    struct SlowReader {
        data: Vec<u8>,
        pos: usize,
        delay: Duration,
    }

    impl Read for SlowReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.pos >= self.data.len() {
                return Ok(0);
            }
            std::thread::sleep(self.delay);
            let n = buf.len().min(self.data.len() - self.pos).min(8 * 1024);
            buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    #[test]
    fn slow_segment_is_taken_over_by_fast_workers() {
        let data = Arc::new(pattern(2 * 1024 * 1024));
        let (path, file) = temp_file("steal");
        let slow_once = Arc::new(AtomicBool::new(false));
        let open_data = Arc::clone(&data);
        let open_slow = Arc::clone(&slow_once);
        let cfg = Config {
            pieces: 4,
            split: Split { ask: 0.02, after: 0.02, min: 32 * 1024, stall: Duration::from_secs(5) },
            retries: 2,
            cancelled: CANCELLED,
        };
        let started = Instant::now();
        download_file(
            &file,
            data.len() as u64,
            cfg,
            Arc::new(move |at, end, _| {
                let slice = open_data[at as usize..end as usize].to_vec();
                // Make the very first request for segment 0 crawl (would take > 12 s alone).
                if at == 0 && !open_slow.swap(true, Ordering::SeqCst) {
                    RangeOpen::Stream(Box::new(SlowReader { data: slice, pos: 0, delay: Duration::from_millis(200) }))
                } else {
                    RangeOpen::Stream(Box::new(Cursor::new(slice)))
                }
            }),
            |_| true,
            noop_log(),
        )
        .unwrap();
        let elapsed = started.elapsed();
        assert!(elapsed < Duration::from_secs(3), "expected work stealing to finish promptly, took {elapsed:?}");
        assert_eq!(std::fs::read(&path).unwrap(), *data);
        drop(file);
        let _ = std::fs::remove_file(path);
    }

    struct StallAfter {
        data: Vec<u8>,
        pos: usize,
        limit: usize,
        sleep: Duration,
    }

    impl Read for StallAfter {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.pos >= self.limit {
                std::thread::sleep(self.sleep);
                return Ok(0);
            }
            let n = buf.len().min(self.limit - self.pos);
            buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    #[test]
    fn header_and_body_stalls_abandon_and_retry_from_offset() {
        let data = Arc::new(pattern(512 * 1024));
        let (path, file) = temp_file("stall");
        let calls = Arc::new(Mutex::new(Vec::<u64>::new()));
        let open_data = Arc::clone(&data);
        let open_calls = Arc::clone(&calls);
        let cfg = Config {
            pieces: 1,
            split: Split { ask: 0.02, after: 0.02, min: 16 * 1024, stall: Duration::from_millis(120) },
            retries: 3,
            cancelled: CANCELLED,
        };
        let started = Instant::now();
        download_file(
            &file,
            data.len() as u64,
            cfg,
            Arc::new(move |at, end, _| {
                let mut seen = open_calls.lock().unwrap();
                seen.push(at);
                let n = seen.len();
                drop(seen);
                if n == 1 {
                    // Header stall: blocks far longer than stall * 3.
                    std::thread::sleep(Duration::from_secs(3));
                    return RangeOpen::Fatal("should have been abandoned".into());
                }
                if n == 2 {
                    // Delivers 128 KiB, then stalls in the body.
                    let slice = open_data[at as usize..end as usize].to_vec();
                    return RangeOpen::Stream(Box::new(StallAfter { data: slice, pos: 0, limit: 128 * 1024, sleep: Duration::from_secs(3) }));
                }
                RangeOpen::Stream(Box::new(Cursor::new(open_data[at as usize..end as usize].to_vec())))
            }),
            |_| true,
            noop_log(),
        )
        .unwrap();
        let elapsed = started.elapsed();
        assert!(elapsed < Duration::from_secs(3), "expected stall recovery faster than sleep, took {elapsed:?}");
        assert_eq!(*calls.lock().unwrap(), [0, 0, 128 * 1024]);
        assert_eq!(std::fs::read(&path).unwrap(), *data);
        drop(file);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn zero_progress_retries_respect_wait_and_progress_resets_count() {
        // Case 1: zero-progress retries wait and fail after `retries`.
        let (path, file) = temp_file("retry-fail");
        let attempts = Arc::new(AtomicUsize::new(0));
        let open_attempts = Arc::clone(&attempts);
        let cfg = Config {
            pieces: 1,
            split: Split { ask: 0.02, after: 0.02, min: 16 * 1024, stall: Duration::from_millis(200) },
            retries: 2,
            cancelled: CANCELLED,
        };
        let started = Instant::now();
        let err = download_file(
            &file,
            1024,
            cfg,
            Arc::new(move |_, _, _| {
                open_attempts.fetch_add(1, Ordering::Relaxed);
                RangeOpen::Retry { reason: "server busy".into(), wait: Some(Duration::from_millis(60)) }
            }),
            |_| true,
            noop_log(),
        );
        assert_eq!(err, Err("server busy".into()));
        assert_eq!(attempts.load(Ordering::Relaxed), 3); // initial + 2 retries
        assert!(started.elapsed() >= Duration::from_millis(110), "expected retry wait, got {:?}", started.elapsed());
        drop(file);
        let _ = std::fs::remove_file(path);

        // Case 2: progress resets the failure counter so download finishes despite > retries total failures.
        let data = Arc::new(pattern(1024));
        let (path, file) = temp_file("retry-reset");
        let step = Arc::new(AtomicUsize::new(0));
        let open_step = Arc::clone(&step);
        let open_data = Arc::clone(&data);
        let cfg = Config { pieces: 1, retries: 1, ..fast_cfg(1, 1) };
        download_file(
            &file,
            data.len() as u64,
            cfg,
            Arc::new(move |at, end, _| match open_step.fetch_add(1, Ordering::SeqCst) {
                0 => RangeOpen::Retry { reason: "transient 1".into(), wait: Some(Duration::from_millis(10)) },
                // Makes progress (256 bytes), then drops (early EOF) -> resets failures to 0.
                1 => RangeOpen::Stream(Box::new(Cursor::new(open_data[at as usize..(at + 256).min(end) as usize].to_vec()))),
                2 => RangeOpen::Retry { reason: "transient 2".into(), wait: Some(Duration::from_millis(10)) },
                _ => RangeOpen::Stream(Box::new(Cursor::new(open_data[at as usize..end as usize].to_vec()))),
            }),
            |_| true,
            noop_log(),
        )
        .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), *data);
        drop(file);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn fatal_stops_all_workers_and_surfaces_fatal_error() {
        let (path, file) = temp_file("fatal");
        let started = Instant::now();
        let err = download_file(
            &file,
            4 * 1024 * 1024,
            fast_cfg(4, 3),
            Arc::new(|at, _, _| {
                if at == 0 {
                    RangeOpen::Fatal("404 not found".into())
                } else {
                    RangeOpen::Stream(Box::new(SlowReader { data: vec![0; 1024 * 1024], pos: 0, delay: Duration::from_millis(300) }))
                }
            }),
            |_| true,
            noop_log(),
        );
        assert_eq!(err, Err("404 not found".into()));
        assert!(started.elapsed() < Duration::from_secs(2), "fatal did not stop sibling workers promptly: {:?}", started.elapsed());
        drop(file);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn progress_false_cancels_promptly() {
        let (path, file) = temp_file("cancel");
        let calls = Arc::new(AtomicUsize::new(0));
        let started = Instant::now();
        let err = download_file(
            &file,
            4 * 1024 * 1024,
            fast_cfg(4, 3),
            Arc::new(|_, _, _| RangeOpen::Stream(Box::new(SlowReader { data: vec![0; 1024 * 1024], pos: 0, delay: Duration::from_millis(200) }))),
            |_| {
                calls.fetch_add(1, Ordering::Relaxed);
                false
            },
            noop_log(),
        );
        assert_eq!(err, Err(CANCELLED.into()));
        assert!(started.elapsed() < Duration::from_secs(2), "cancel took too long: {:?}", started.elapsed());
        drop(file);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn read_file_chunks_reads_full_file_from_zero() {
        let data = pattern(CHUNK_SIZE * 2 + 12_345);
        let (path, file) = temp_file("chunks");
        write_at(&file, &data, 0).unwrap();
        let mut out = Vec::new();
        let mut chunk_count = 0usize;
        read_file_chunks(&file, |c| {
            chunk_count += 1;
            out.extend_from_slice(c);
            Ok(())
        })
        .unwrap();
        assert_eq!(chunk_count, 3);
        assert_eq!(out, data);
        drop(file);
        let _ = std::fs::remove_file(path);
    }
}
