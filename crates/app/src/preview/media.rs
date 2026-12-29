//! Video and audio in the preview: how a file is opened (from its path, streamed in blocks,
//! or read into memory), the stream that reads a cloud's or a server's file in blocks, and the
//! media bar's play, seek and sound controls.

use std::collections::HashMap;
use std::sync::Condvar;
use std::sync::atomic::{AtomicBool, AtomicUsize};

use super::*;

/// Block size fetched on demand and cached for remote media streaming (`512 KiB`).
pub(super) const STREAM_BLOCK: u64 = 512 << 10;
/// Maximum cached blocks per open remote media stream (`24 × 512 KiB = 12 MiB`).
pub(super) const STREAM_CACHE_BLOCKS: usize = 24;

/// The video and audio formats this system's player is tried on: others show why there's no
/// preview, and nothing is downloaded for them. On macOS, AVFoundation handles MP4/MOV/M4V and
/// common audio containers, while Rune's `ogg-audio` decoder adds Ogg Vorbis/Opus and
/// WebM/Matroska audio (`ogg`, `oga`, `opus`, `mka`, `weba`); video-only WebM/Matroska, AVI,
/// Windows Media, FLV and MPEG stay rejected there. On Windows, Media Foundation (with `ogg-audio`
/// fallback for Ogg Vorbis/Opus and WebM/Matroska audio when OS codecs are absent) opens all but
/// Flash video. On Linux, GStreamer opens what its installed plugins do, and says so when it can't.
pub(super) fn plays(e: &Entry) -> bool {
    if !is_media(e) {
        return false;
    }
    let mut buf = [0u8; 8];
    let ext = e.ext_ascii_lower(&mut buf);
    if cfg!(target_os = "macos") {
        matches!(ext, Some("mp4" | "m4v" | "mov" | "mp3" | "m4a" | "aac" | "wav" | "flac" | "ogg" | "oga" | "opus" | "mka" | "weba"))
    } else if cfg!(windows) {
        ext != Some("flv")
    } else {
        true
    }
}

/// The MIME type of a video or audio file named with `ext`, which the player is handed with
/// the bytes read into memory.
pub(super) fn media_mime(ext: &str) -> &'static str {
    match ext {
        "mp4" => "video/mp4",
        "m4v" => "video/x-m4v",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "avi" => "video/x-msvideo",
        "wmv" => "video/x-ms-wmv",
        "flv" => "video/x-flv",
        "mpg" | "mpeg" => "video/mpeg",
        "m2ts" => "video/mp2t",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "aac" => "audio/aac",
        "ogg" | "oga" => "audio/ogg",
        "m4a" => "audio/mp4",
        "opus" => "audio/opus",
        "mka" => "audio/x-matroska",
        "weba" => "audio/webm",
        "wma" => "audio/x-ms-wma",
        _ => "application/octet-stream",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MediaPlan {
    Local,
    Stream(u64),
    Buffered,
    TooLarge,
}

pub(super) fn is_google_doc(e: &Entry) -> bool {
    e.mime.as_deref().is_some_and(|m| m.starts_with("application/vnd.google-apps."))
}

/// Decides how video or audio file `e` in `loc` is opened: local path, on-demand range stream
/// (when over [`CAP`], sized, and supported by the provider), buffered into memory up to [`CAP`],
/// or refused as too large.
pub(super) fn media_plan(e: &Entry, loc: &Location) -> MediaPlan {
    if matches!(loc, Location::Local(_) | Location::Found(_)) {
        return MediaPlan::Local;
    }
    let streamable = match loc {
        Location::Drive { .. } | Location::DriveSearch(_) => !is_google_doc(e),
        Location::Server { server, .. } => server.supports_stream(),
        Location::Local(_) | Location::Found(_) | Location::Mock(_) | Location::Computer => false,
    };
    match e.size {
        Some(len) if len > CAP && streamable => MediaPlan::Stream(len),
        Some(len) if len > CAP => MediaPlan::TooLarge,
        _ => MediaPlan::Buffered,
    }
}

#[cfg(test)]
pub(super) type RangeReader = Arc<dyn Fn(u64, u64, &dyn Fn() -> bool) -> Result<Vec<u8>, String> + Send + Sync>;

#[derive(Clone)]
pub(super) enum MediaRangeSource {
    Drive { drive: Arc<openexplorer_gdrive::Drive>, file: openexplorer_gdrive::DriveFile },
    Server { pool: Arc<openexplorer_remote::Pool>, server: openexplorer_remote::Server, path: String },
    #[cfg(test)]
    Custom(RangeReader),
}

pub(super) struct BlockCache {
    pub(super) entries: Vec<(u64, Arc<[u8]>)>,
    max_blocks: usize,
}

impl BlockCache {
    fn new(max_blocks: usize) -> Self {
        Self { entries: Vec::with_capacity(max_blocks), max_blocks }
    }

    fn contains(&self, block: u64) -> bool {
        self.entries.iter().any(|(idx, _)| *idx == block)
    }

    fn get(&mut self, block: u64) -> Option<Arc<[u8]>> {
        let pos = self.entries.iter().position(|(idx, _)| *idx == block)?;
        let item = self.entries.remove(pos);
        let bytes = item.1.clone();
        self.entries.push(item);
        Some(bytes)
    }

    fn put(&mut self, block: u64, bytes: Arc<[u8]>) {
        if self.max_blocks == 0 {
            return;
        }
        if let Some(pos) = self.entries.iter().position(|(idx, _)| *idx == block) {
            self.entries.remove(pos);
        } else if self.entries.len() >= self.max_blocks {
            self.entries.remove(0);
        }
        self.entries.push((block, bytes));
    }
}

fn has_tail_metadata(ext: &str) -> bool {
    matches!(ext, "mp4" | "m4v" | "mov" | "m4a" | "mkv" | "mka" | "webm" | "weba" | "avi")
}

fn prefetch_concurrency(source: &MediaRangeSource, len: u64, block_size: u64, max_blocks: usize) -> usize {
    if max_blocks < 8 || len <= block_size.saturating_mul(2) {
        return 0;
    }
    match source {
        MediaRangeSource::Server { server, .. } => server.limit().saturating_sub(1).min(2),
        MediaRangeSource::Drive { .. } => 2,
        #[cfg(test)]
        MediaRangeSource::Custom(_) => 2,
    }
}

struct InFlight {
    done: Mutex<Option<Result<Arc<[u8]>, String>>>,
    cv: Condvar,
}

impl InFlight {
    fn new() -> Self {
        Self { done: Mutex::new(None), cv: Condvar::new() }
    }

    fn finish(&self, res: Result<Arc<[u8]>, String>) {
        let mut g = self.done.lock().unwrap_or_else(|e| e.into_inner());
        if g.is_none() {
            *g = Some(res);
            self.cv.notify_all();
        }
    }
}

#[derive(Default)]
struct SeqState {
    last_read_end: u64,
    last_block: Option<u64>,
    sequential_hits: u32,
}

struct StreamInner {
    source: MediaRangeSource,
    len: u64,
    ext: String,
    latest: Arc<AtomicU64>,
    seq: u64,
    block_size: u64,
    max_prefetch: usize,
    open: AtomicBool,
    cache: Arc<Mutex<BlockCache>>,
    inflight: Mutex<HashMap<u64, Arc<InFlight>>>,
    active_prefetch: AtomicUsize,
    seq_state: Mutex<SeqState>,
}

struct FetchGuard<'a> {
    inner: &'a StreamInner,
    block_idx: u64,
    flight: Arc<InFlight>,
    finished: bool,
    is_prefetch: bool,
}

impl FetchGuard<'_> {
    fn complete(mut self, res: Result<Arc<[u8]>, String>) {
        self.finished = true;
        self.inner.inflight.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.block_idx);
        self.flight.finish(res);
        if self.is_prefetch {
            self.inner.active_prefetch.fetch_sub(1, Ordering::Release);
        }
    }
}

impl Drop for FetchGuard<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.inner.inflight.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.block_idx);
            self.flight.finish(Err(openexplorer_remote::CANCELLED.into()));
            if self.is_prefetch {
                self.inner.active_prefetch.fetch_sub(1, Ordering::Release);
            }
        }
    }
}

impl StreamInner {
    fn alive(&self) -> bool {
        self.open.load(Ordering::Acquire) && self.latest.load(Ordering::Relaxed) == self.seq
    }

    fn cache_get(&self, block: u64) -> Option<Arc<[u8]>> {
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).get(block)
    }

    fn cache_contains(&self, block: u64) -> bool {
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).contains(block)
    }

    fn cache_put(&self, block: u64, bytes: Arc<[u8]>) {
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).put(block, bytes);
    }

    fn fetch_block_raw(&self, start: u64, end: u64) -> Result<Vec<u8>, String> {
        if !self.alive() {
            return Err(openexplorer_remote::CANCELLED.into());
        }
        let keep_going = || self.alive();
        match &self.source {
            MediaRangeSource::Drive { drive, file } => drive.read_range(file, start, end, &keep_going),
            MediaRangeSource::Server { pool, server, path } => {
                let mut conn = pool
                    .take(server, || openexplorer_remote::store::secret(&server.id))
                    .map_err(|e| if !self.alive() { openexplorer_remote::CANCELLED.into() } else { e })?;
                if !self.alive() {
                    conn.done();
                    return Err(openexplorer_remote::CANCELLED.into());
                }
                let out = conn.read_range(path, self.seq, start, end, &keep_going);
                conn.done();
                out
            }
            #[cfg(test)]
            MediaRangeSource::Custom(f) => f(start, end, &keep_going),
        }
    }

    fn to_io_err(&self, e: String) -> io::Error {
        if !self.alive() || e == openexplorer_remote::CANCELLED || e == openexplorer_gdrive::CANCELLED {
            interrupted()
        } else {
            io::Error::other(e)
        }
    }

    fn spawn_prefetch(self: &Arc<Self>, block_idx: u64) {
        if self.max_prefetch == 0 || !self.alive() {
            return;
        }
        let block_start = block_idx.saturating_mul(self.block_size);
        if block_start >= self.len {
            return;
        }
        if self.cache_contains(block_idx) {
            return;
        }
        let flight = {
            let mut inflight = self.inflight.lock().unwrap_or_else(|e| e.into_inner());
            if self.cache_contains(block_idx) || inflight.contains_key(&block_idx) {
                return;
            }
            let mut cur = self.active_prefetch.load(Ordering::Acquire);
            loop {
                if cur >= self.max_prefetch {
                    return;
                }
                match self.active_prefetch.compare_exchange_weak(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire) {
                    Ok(_) => break,
                    Err(actual) => cur = actual,
                }
            }
            let f = Arc::new(InFlight::new());
            inflight.insert(block_idx, f.clone());
            f
        };
        let inner = self.clone();
        let block_end = block_start.saturating_add(self.block_size).min(self.len);
        let worker_flight = flight.clone();
        let spawned = std::thread::Builder::new()
            .name("oe-media-prefetch".into())
            .spawn(move || {
                let guard = FetchGuard { inner: &inner, block_idx, flight: worker_flight, finished: false, is_prefetch: true };
                let res = inner.fetch_block_raw(block_start, block_end).map(|bytes| {
                    let arc: Arc<[u8]> = Arc::from(bytes);
                    if inner.alive() {
                        inner.cache_put(block_idx, arc.clone());
                    }
                    arc
                });
                guard.complete(res);
            });
        if spawned.is_err() {
            let guard = FetchGuard { inner: self, block_idx, flight, finished: false, is_prefetch: true };
            guard.complete(Err(openexplorer_remote::CANCELLED.into()));
        }
    }

    fn get_or_fetch_block(self: &Arc<Self>, block_idx: u64) -> io::Result<Arc<[u8]>> {
        if !self.alive() {
            return Err(interrupted());
        }
        if let Some(b) = self.cache_get(block_idx) {
            return Ok(b);
        }
        let (waiter, owned_flight) = {
            let mut inflight = self.inflight.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(b) = self.cache_get(block_idx) {
                return Ok(b);
            }
            if let Some(existing) = inflight.get(&block_idx) {
                (Some(existing.clone()), None)
            } else {
                let f = Arc::new(InFlight::new());
                inflight.insert(block_idx, f.clone());
                (None, Some(f))
            }
        };
        if let Some(flight) = waiter {
            let mut g = flight.done.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if !self.alive() {
                    return Err(interrupted());
                }
                if let Some(res) = g.as_ref() {
                    return match res {
                        Ok(arc) => Ok(arc.clone()),
                        Err(e) => Err(self.to_io_err(e.clone())),
                    };
                }
                let (ng, _) = flight.cv.wait_timeout(g, Duration::from_millis(10)).unwrap_or_else(|e| e.into_inner());
                g = ng;
            }
        }
        let flight = owned_flight.unwrap();
        let guard = FetchGuard { inner: self, block_idx, flight, finished: false, is_prefetch: false };
        // Overlap head (block 0) and tail (`moov`/cues) fetches on the very first RTT.
        if block_idx == 0 && self.max_prefetch > 0 && has_tail_metadata(&self.ext) {
            let last_block = (self.len - 1) / self.block_size;
            if last_block > 0 {
                self.spawn_prefetch(last_block);
            }
        }
        let block_start = block_idx.saturating_mul(self.block_size);
        let block_end = block_start.saturating_add(self.block_size).min(self.len);
        let res = self.fetch_block_raw(block_start, block_end);
        match res {
            Ok(bytes) => {
                if !self.alive() {
                    guard.complete(Err(openexplorer_remote::CANCELLED.into()));
                    return Err(interrupted());
                }
                let arc: Arc<[u8]> = Arc::from(bytes);
                self.cache_put(block_idx, arc.clone());
                guard.complete(Ok(arc.clone()));
                Ok(arc)
            }
            Err(e) => {
                let err = self.to_io_err(e.clone());
                guard.complete(Err(e));
                Err(err)
            }
        }
    }

    fn maybe_read_ahead(self: &Arc<Self>, cursor: u64, block_idx: u64, take: usize) {
        if self.max_prefetch == 0 || !self.alive() {
            return;
        }
        let ahead = {
            let mut st = self.seq_state.lock().unwrap_or_else(|e| e.into_inner());
            let is_seq = cursor == st.last_read_end
                && (st.last_block == Some(block_idx)
                    || (block_idx > 0 && st.last_block == Some(block_idx - 1)));
            if is_seq {
                st.sequential_hits = st.sequential_hits.saturating_add(1);
            } else {
                st.sequential_hits = 0;
            }
            st.last_block = Some(block_idx);
            st.last_read_end = cursor.saturating_add(take as u64);
            if st.sequential_hits >= 2 {
                2u64
            } else if st.sequential_hits >= 1 {
                1u64
            } else {
                0u64
            }
        };
        if ahead > 0 {
            let total_blocks = self.len.div_ceil(self.block_size);
            let end = (block_idx + 1 + ahead).min(total_blocks);
            for b in (block_idx + 1)..end {
                self.spawn_prefetch(b);
            }
        }
    }
}

/// On-demand range-backed [`ByteStream`] for cloud and server media files over [`CAP`], with a
/// bounded block LRU cache, parallel head+tail metadata prefetch, bounded sequential read-ahead,
/// and immediate cancellation when dropped or when `latest != seq`.
pub(super) struct RemoteMediaStream {
    inner: Arc<StreamInner>,
    mime: String,
    pub(super) cache: Arc<Mutex<BlockCache>>,
}

impl Drop for RemoteMediaStream {
    fn drop(&mut self) {
        self.inner.open.store(false, Ordering::Release);
        let pending: Vec<Arc<InFlight>> = self
            .inner
            .inflight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect();
        for f in pending {
            f.cv.notify_all();
        }
    }
}

impl std::fmt::Debug for RemoteMediaStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let cached = self.cache.lock().map(|c| c.entries.len()).unwrap_or(0);
        f.debug_struct("RemoteMediaStream")
            .field("len", &self.inner.len)
            .field("mime", &self.mime)
            .field("ext", &self.inner.ext)
            .field("seq", &self.inner.seq)
            .field("block_size", &self.inner.block_size)
            .field("cached_blocks", &cached)
            .finish()
    }
}

pub(super) fn interrupted() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "")
}

impl RemoteMediaStream {
    pub(super) fn new(source: MediaRangeSource, len: u64, ext: String, latest: Arc<AtomicU64>, seq: u64, block_size: u64, max_blocks: usize) -> Self {
        let mime = media_mime(&ext).to_string();
        let block_size = block_size.max(1);
        let max_prefetch = prefetch_concurrency(&source, len, block_size, max_blocks);
        let cache = Arc::new(Mutex::new(BlockCache::new(max_blocks)));
        let inner = Arc::new(StreamInner {
            source,
            len,
            ext,
            latest,
            seq,
            block_size,
            max_prefetch,
            open: AtomicBool::new(true),
            cache: cache.clone(),
            inflight: Mutex::new(HashMap::new()),
            active_prefetch: AtomicUsize::new(0),
            seq_state: Mutex::new(SeqState::default()),
        });
        Self { inner, mime, cache }
    }

    /// Whether blocks are being read ahead now. While too many are, no more are asked for.
    #[cfg(test)]
    pub(super) fn reading_ahead(&self) -> bool {
        self.inner.active_prefetch.load(Ordering::Acquire) > 0
    }

    fn for_drive(drive: Arc<openexplorer_gdrive::Drive>, file: openexplorer_gdrive::DriveFile, len: u64, ext: String, latest: Arc<AtomicU64>, seq: u64) -> Self {
        Self::new(MediaRangeSource::Drive { drive, file }, len, ext, latest, seq, STREAM_BLOCK, STREAM_CACHE_BLOCKS)
    }

    fn for_server(pool: Arc<openexplorer_remote::Pool>, server: openexplorer_remote::Server, path: String, len: u64, ext: String, latest: Arc<AtomicU64>, seq: u64) -> Self {
        Self::new(MediaRangeSource::Server { pool, server, path }, len, ext, latest, seq, STREAM_BLOCK, STREAM_CACHE_BLOCKS)
    }
}

impl ByteStream for RemoteMediaStream {
    fn len(&self) -> u64 {
        self.inner.len
    }

    fn mime(&self) -> &str {
        &self.mime
    }

    fn ext(&self) -> &str {
        &self.inner.ext
    }

    fn read_at(&self, offset: u64, dst: &mut [u8]) -> io::Result<usize> {
        if !self.inner.alive() {
            return Err(interrupted());
        }
        if dst.is_empty() || offset >= self.inner.len {
            return Ok(0);
        }
        let target_end = offset.saturating_add(dst.len() as u64).min(self.inner.len);
        let target_len = (target_end - offset) as usize;
        let mut cursor = offset;
        let mut written = 0usize;
        while cursor < target_end {
            if !self.inner.alive() {
                return Err(interrupted());
            }
            let block_idx = cursor / self.inner.block_size;
            let block_start = block_idx * self.inner.block_size;
            let in_block = (cursor - block_start) as usize;
            let block = self.inner.get_or_fetch_block(block_idx)?;
            if in_block >= block.len() {
                break;
            }
            let take = (block.len() - in_block).min(target_len - written);
            dst[written..written + take].copy_from_slice(&block[in_block..in_block + take]);
            self.inner.maybe_read_ahead(cursor, block_idx, take);
            written += take;
            cursor += take as u64;
        }
        Ok(written)
    }
}

/// Plays video or audio file `e` in `loc`: one here from its path, whatever its size; one in a
/// cloud or on a server either streamed on demand when over [`CAP`] and supported by the provider,
/// or read into memory up to [`CAP`] (its bytes come as [`Msg::PreviewMedia`], and [`arrived_media`]
/// plays them). A format the system's player doesn't open, or one elsewhere over the cap without
/// streaming support, says why at once, nothing read.
pub(super) fn start_media(s: &mut State, e: Entry, loc: Location, seq: u64) {
    let Some(lb) = &mut s.preview else { return };
    let plan = media_plan(&e, &loc);
    lb.shown = if !plays(&e) {
        Shown::Failed(t!("preview.no_preview_for_this_format").into())
    } else if plan == MediaPlan::TooLarge {
        Shown::Failed(too_large(CAP))
    } else {
        Shown::Loading
    };
    if !matches!(lb.shown, Shown::Loading) || s.previews.images.is_none() {
        return;
    }
    let Some(waker) = s.waker.clone() else { return };
    let (latest, volume, muted) = (s.previews.latest.clone(), lb.volume, lb.muted);
    match (&loc, plan) {
        (_, MediaPlan::Local) => {
            let Some(path) = loc.local_path(&e) else { return };
            let is_audio = e.kind() == Kind::Audio;
            let player = if is_audio { Player::audio(path.clone()) } else { Player::file(path.clone()) };
            let size = e.size;
            lb.shown = Shown::Media(play(player, waker.clone(), volume, muted));
            lb.media_info_loading = true;
            if !is_audio {
                let (asset_id, scope) = s.previews.next_scrub_ids();
                let pool = s.previews.ensure_scrub_pool();
                pool.register(asset_id, path.clone(), None);
                if let Some(lb) = &mut s.preview {
                    lb.scrubber.asset_id = Some(asset_id);
                    lb.scrubber.scope = scope;
                }
            } else {
                super::waveform::start_local(s, path.clone(), size, seq, latest.clone(), waker);
            }
            let probe_path = path;
            let probe_latest = latest;
            crate::background(s, move |emit| {
                if probe_latest.load(Ordering::Relaxed) != seq {
                    return;
                }
                let info = crate::catch_panic(t!("preview.read_the_file"), || Ok(crate::media_probe::probe_local(&probe_path)))
                    .ok()
                    .flatten();
                emit(Msg::PreviewMediaInfo { seq, info });
            });
            return;
        }
        (Location::Drive { .. } | Location::DriveSearch(_), MediaPlan::Stream(len)) => {
            let Some(email) = crate::actions::item_account(&loc, &e).map(str::to_string) else { return };
            let file = crate::actions::drive_file(&e);
            let ext = e.ext().unwrap_or_default();
            if let Some(drive) = s.drives.get(&email).cloned() {
                let stream = MediaStream::new(Arc::new(RemoteMediaStream::for_drive(drive, file, len, ext, latest, seq)));
                lb.shown = Shown::Media(play_stream(&e, stream, waker, volume, muted));
                return;
            }
            let account = crate::AccountRef::of(s, &email);
            crate::background(s, move |emit| {
                let result = account.open(emit).map(|drive| MediaStream::new(Arc::new(RemoteMediaStream::for_drive(drive, file, len, ext, latest, seq))));
                emit(Msg::PreviewStream { seq, result });
            });
        }
        (Location::Server { server, .. }, MediaPlan::Stream(len)) => {
            let Some(path) = crate::servers::path_of(&loc, &e) else { return };
            let ext = e.ext().unwrap_or_default();
            let stream = MediaStream::new(Arc::new(RemoteMediaStream::for_server(s.servers.pool.clone(), (**server).clone(), path, len, ext, latest, seq)));
            lb.shown = Shown::Media(play_stream(&e, stream, waker, volume, muted));
            return;
        }
        // The bytes go to the window's thread ready for the player: a copy of up to 64 MB
        // made here, not there.
        (Location::Drive { .. } | Location::DriveSearch(_) | Location::Server { .. }, MediaPlan::Buffered) => {
            spawn_read_bytes(
                s,
                &e,
                &loc,
                seq,
                CAP,
                |bytes| Ok(Arc::<[u8]>::from(bytes)),
                move |result| Msg::PreviewMedia { seq, result },
            );
            return;
        }
        (Location::Local(_) | Location::Found(_) | Location::Mock(_) | Location::Computer, _) | (_, MediaPlan::TooLarge) => return,
    }
    if let Some(lb) = &mut s.preview {
        lb.reading = true;
    }
}

/// `player` started, at `volume` and `muted` (a video otherwise starts muted), telling `waker`
/// when it loads, ends or fails.
pub(super) fn play(player: Player, waker: Waker, volume: f32, muted: bool) -> Player {
    player.set_volume(volume);
    player.set_muted(muted);
    player.set_waker(waker);
    player.play();
    player
}

pub(super) fn play_stream(e: &Entry, stream: MediaStream, waker: Waker, volume: f32, muted: bool) -> Player {
    let player = if e.kind() == Kind::Audio { Player::audio_stream(stream) } else { Player::stream(stream) };
    play(player, waker, volume, muted)
}

/// What a read on a thread brought for video or audio file `seq`: its bytes, played from
/// memory, or why not. One for a file left behind is dropped.
pub fn arrived_media(s: &mut State, seq: u64, result: Result<Arc<[u8]>, String>) {
    let Some(lb) = &mut s.preview else { return };
    if lb.seq != seq {
        return;
    }
    let Some(waker) = s.waker.clone() else { return };
    lb.reading = false;
    let e = &lb.items[lb.at];
    let (volume, muted) = (lb.volume, lb.muted);
    let is_audio = e.kind() == Kind::Audio;
    let ext = e.ext().unwrap_or_default();
    let probe_input = result.as_ref().ok().cloned();
    let latest = s.previews.latest.clone();
    lb.shown = match result {
        Ok(bytes) => {
            let stream = MediaStream::from_bytes(bytes, media_mime(&ext), ext.clone());
            Shown::Media(play_stream(e, stream, waker.clone(), volume, muted))
        }
        Err(why) => Shown::Failed(why),
    };
    if let Some(bytes) = probe_input {
        if let Some(lb) = &mut s.preview {
            lb.media_info_loading = true;
        }
        if is_audio {
            super::waveform::start_bytes(s, bytes.clone(), ext.clone(), seq, latest.clone(), waker);
        }
        crate::background(s, move |emit| {
            if latest.load(Ordering::Relaxed) != seq {
                return;
            }
            let info = crate::catch_panic(t!("preview.read_the_file"), || Ok(crate::media_probe::probe_bytes(&bytes, &ext)))
                .ok()
                .flatten();
            emit(Msg::PreviewMediaInfo { seq, info });
        });
    }
}

/// Applies off-UI-thread probed container metadata to preview `seq`, dropping stale answers.
pub fn arrived_media_info(s: &mut State, seq: u64, info: Option<crate::media_probe::MediaMetadata>) {
    let Some(lb) = &mut s.preview else { return };
    if lb.seq != seq {
        return;
    }
    lb.media_info_loading = false;
    lb.media_info = info;
}

/// What opening a streaming account brought for video or audio file `seq`: its stream, played on
/// demand, or why not. One for a file left behind is dropped.
pub fn arrived_stream(s: &mut State, seq: u64, result: Result<MediaStream, String>) {
    let Some(lb) = &mut s.preview else { return };
    if lb.seq != seq {
        return;
    }
    let Some(waker) = s.waker.clone() else { return };
    lb.reading = false;
    let e = &lb.items[lb.at];
    let (volume, muted) = (lb.volume, lb.muted);
    lb.shown = match result {
        Ok(stream) => Shown::Media(play_stream(e, stream, waker, volume, muted)),
        Err(why) => Shown::Failed(why),
    };
}

/// The video or audio file the preview shows.
pub(super) fn player(s: &State) -> Option<&Player> {
    match &s.preview {
        Some(Lightbox { shown: Shown::Media(player), .. }) => Some(player),
        _ => None,
    }
}

/// Play, or pause: a press on the video, the audio file's card, or the bar's play button.
pub(crate) fn toggle_play(s: &mut State) {
    if let Some(player) = player(s) {
        if player.is_playing() { player.pause() } else { player.play() }
    }
}

/// To `seconds` in: to the nearest keyframe while a scrub bar is dragged, to the exact frame
/// once `done`.
pub(crate) fn seek(s: &mut State, seconds: f64, done: bool) {
    if let Some(player) = player(s) {
        if done { player.seek(seconds) } else { player.seek_fast(seconds) }
    }
}

/// Sound off, or back on at [`Lightbox::volume`].
pub(crate) fn toggle_mute(s: &mut State) {
    let Some(lb) = &mut s.preview else { return };
    lb.muted = !lb.muted;
    if !lb.muted && lb.volume <= 0.001 {
        lb.volume = 1.0;
    }
    if let Shown::Media(player) = &lb.shown {
        player.set_muted(lb.muted);
        if !lb.muted {
            player.set_volume(lb.volume);
        }
    }
}

/// Sound level from `0.0` (muted) to `1.0` (full).
pub(crate) fn set_volume(s: &mut State, volume: f32) {
    let Some(lb) = &mut s.preview else { return };
    let v = if volume.is_finite() { volume.clamp(0.0, 1.0) } else { return };
    lb.muted = v <= 0.001;
    if !lb.muted {
        lb.volume = v;
    }
    if let Shown::Media(player) = &lb.shown {
        player.set_volume(v);
        player.set_muted(lb.muted);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn audio_entry(name: &str) -> Entry {
        Entry {
            id: name.into(),
            name: name.into(),
            is_dir: false,
            size: Some(1024),
            modified: None,
            target: None,
            mime: None,
            md5: None,
            starred: false,
            drive_origin: None,
        }
    }

    #[test]
    fn ogg_and_webm_audio_extensions_play_and_have_mimes() {
        for (name, mime) in [
            ("song.ogg", "audio/ogg"),
            ("song.oga", "audio/ogg"),
            ("voice.opus", "audio/opus"),
            ("track.mka", "audio/x-matroska"),
            ("audio.weba", "audio/webm"),
        ] {
            let e = audio_entry(name);
            assert_eq!(e.kind(), Kind::Audio, "{name}");
            assert!(plays(&e), "{name} should play with ogg-audio enabled");
            assert_eq!(media_mime(&e.ext().unwrap()), mime, "{name}");
        }
        assert!(has_tail_metadata("mka"));
        assert!(has_tail_metadata("weba"));
    }
}
