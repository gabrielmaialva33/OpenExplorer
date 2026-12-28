//! Video and audio in the preview: how a file is opened (from its path, streamed in blocks,
//! or read into memory), the stream that reads a cloud's or a server's file in blocks, and the
//! media bar's play, seek and sound controls.

use super::*;

/// Block size fetched on demand and cached for remote media streaming (`512 KiB`).
pub(super) const STREAM_BLOCK: u64 = 512 << 10;
/// Maximum cached blocks per open remote media stream (`24 × 512 KiB = 12 MiB`).
pub(super) const STREAM_CACHE_BLOCKS: usize = 24;

/// The video and audio formats this system's player is tried on: others show why there's no
/// preview, and nothing is downloaded for them. On macOS, only the formats AVFoundation is known
/// to read (Rune refuses Ogg, WebM and Matroska there; AVI, Windows Media and MPEG files aren't
/// AVFoundation's either); on Windows, Media Foundation opens all but Flash video; on Linux,
/// GStreamer opens what its plugins installed do, and says so when it can't.
pub(super) fn plays(e: &Entry) -> bool {
    if !is_media(e) {
        return false;
    }
    let mut buf = [0u8; 8];
    let ext = e.ext_ascii_lower(&mut buf);
    if cfg!(target_os = "macos") {
        matches!(ext, Some("mp4" | "m4v" | "mov" | "mp3" | "m4a" | "aac" | "wav" | "flac"))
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
        "ogg" => "audio/ogg",
        "m4a" => "audio/mp4",
        "opus" => "audio/opus",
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

/// On-demand range-backed [`ByteStream`] for cloud and server media files over [`CAP`], with a
/// bounded block LRU cache and immediate cancellation when `latest != seq`.
pub(super) struct RemoteMediaStream {
    source: MediaRangeSource,
    len: u64,
    mime: String,
    ext: String,
    latest: Arc<AtomicU64>,
    seq: u64,
    block_size: u64,
    pub(super) cache: Mutex<BlockCache>,
}

impl std::fmt::Debug for RemoteMediaStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let cached = self.cache.lock().map(|c| c.entries.len()).unwrap_or(0);
        f.debug_struct("RemoteMediaStream")
            .field("len", &self.len)
            .field("mime", &self.mime)
            .field("ext", &self.ext)
            .field("seq", &self.seq)
            .field("block_size", &self.block_size)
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
        Self { source, len, mime, ext, latest, seq, block_size: block_size.max(1), cache: Mutex::new(BlockCache::new(max_blocks)) }
    }

    fn for_drive(drive: Arc<openexplorer_gdrive::Drive>, file: openexplorer_gdrive::DriveFile, len: u64, ext: String, latest: Arc<AtomicU64>, seq: u64) -> Self {
        Self::new(MediaRangeSource::Drive { drive, file }, len, ext, latest, seq, STREAM_BLOCK, STREAM_CACHE_BLOCKS)
    }

    fn for_server(pool: Arc<openexplorer_remote::Pool>, server: openexplorer_remote::Server, path: String, len: u64, ext: String, latest: Arc<AtomicU64>, seq: u64) -> Self {
        Self::new(MediaRangeSource::Server { pool, server, path }, len, ext, latest, seq, STREAM_BLOCK, STREAM_CACHE_BLOCKS)
    }

    fn alive(&self) -> bool {
        self.latest.load(Ordering::Relaxed) == self.seq
    }

    fn cache_get(&self, block: u64) -> Option<Arc<[u8]>> {
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).get(block)
    }

    fn cache_put(&self, block: u64, bytes: Arc<[u8]>) {
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).put(block, bytes);
    }

    fn fetch_block(&self, start: u64, end: u64) -> io::Result<Vec<u8>> {
        if !self.alive() {
            return Err(interrupted());
        }
        let keep_going = || self.latest.load(Ordering::Relaxed) == self.seq;
        let res = match &self.source {
            MediaRangeSource::Drive { drive, file } => drive.read_range(file, start, end, &keep_going),
            MediaRangeSource::Server { pool, server, path } => {
                let mut conn = pool
                    .take(server, || openexplorer_remote::store::secret(&server.id))
                    .map_err(|e| if !self.alive() { interrupted() } else { io::Error::other(e) })?;
                if !self.alive() {
                    conn.done();
                    return Err(interrupted());
                }
                let out = conn.read_range(path, self.seq, start, end, &keep_going);
                conn.done();
                out
            }
            #[cfg(test)]
            MediaRangeSource::Custom(f) => f(start, end, &keep_going),
        };
        res.map_err(|e| {
            if !self.alive() || e == openexplorer_remote::CANCELLED || e == openexplorer_gdrive::CANCELLED {
                interrupted()
            } else {
                io::Error::other(e)
            }
        })
    }
}

impl ByteStream for RemoteMediaStream {
    fn len(&self) -> u64 {
        self.len
    }

    fn mime(&self) -> &str {
        &self.mime
    }

    fn ext(&self) -> &str {
        &self.ext
    }

    fn read_at(&self, offset: u64, dst: &mut [u8]) -> io::Result<usize> {
        if !self.alive() {
            return Err(interrupted());
        }
        if dst.is_empty() || offset >= self.len {
            return Ok(0);
        }
        let target_end = offset.saturating_add(dst.len() as u64).min(self.len);
        let target_len = (target_end - offset) as usize;
        let mut cursor = offset;
        let mut written = 0usize;
        while cursor < target_end {
            if !self.alive() {
                return Err(interrupted());
            }
            let block_idx = cursor / self.block_size;
            let block_start = block_idx * self.block_size;
            let in_block = (cursor - block_start) as usize;
            let block = match self.cache_get(block_idx) {
                Some(b) => b,
                None => {
                    let block_end = (block_start + self.block_size).min(self.len);
                    let bytes = self.fetch_block(block_start, block_end)?;
                    if !self.alive() {
                        return Err(interrupted());
                    }
                    let arc: Arc<[u8]> = Arc::from(bytes);
                    self.cache_put(block_idx, arc.clone());
                    arc
                }
            };
            if in_block >= block.len() {
                break;
            }
            let take = (block.len() - in_block).min(target_len - written);
            dst[written..written + take].copy_from_slice(&block[in_block..in_block + take]);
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
            let player = if e.kind() == Kind::Audio { Player::audio(path) } else { Player::file(path) };
            lb.shown = Shown::Media(play(player, waker, volume, muted));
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
    lb.shown = match result {
        Ok(bytes) => {
            let ext = e.ext().unwrap_or_default();
            let stream = MediaStream::from_bytes(bytes, media_mime(&ext), ext);
            Shown::Media(play_stream(e, stream, waker, volume, muted))
        }
        Err(why) => Shown::Failed(why),
    };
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
