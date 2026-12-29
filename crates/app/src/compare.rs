//! Visual image comparison (side-by-side and swipe overlay) and text diff comparison
//! (powered by [`rune_kit::diff`]) for two selected files across panes or from an overwrite
//! conflict prompt.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use openexplorer_i18n::{t, tn, tr};
use rune::{Align, Color, Cursor, Drag, El, Image, ImageCache, ImageLimits, Key, KeyEvent, Phase, Tx, col, el, icon, row, text};
use rune_kit::diff::{DiffLabel, DiffMode, DiffOptions, DiffState, DiffView, FileDiff, FileStatus};
use rune_kit::{Button, ButtonVariant, Kit, SegmentedControl, Spinner};

use crate::State;
use crate::conflict::FileInfo;
use crate::model::{Entry, Kind, Location, Pane, Space, format_size, shown};
use crate::settings::PaneLayout;

/// Maximum image file size compared (`64 MiB`, matching `preview::CAP`).
pub const MAX_COMPARE_IMAGE_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum text file size compared (`4 MiB`, matching `preview_text::CAP`).
pub const MAX_COMPARE_TEXT_BYTES: u64 = 4 * 1024 * 1024;

/// Longest image side decoded whole by Rune; larger images use `load_scaled_with_limits`.
const MAX_IMAGE_SIDE: usize = 8192;
/// Limits for downsampling oversized images (`> 8192` px a side, matching `preview::BIG`).
const BIG_IMAGE_LIMITS: ImageLimits = ImageLimits::new().with_max_source_side(1 << 20).with_max_source_pixels(1 << 30);

/// Coarse keyboard step for swipe split (`Left` / `Right`).
pub const SWIPE_STEP: f32 = 0.05;
/// Fine keyboard step for swipe split (`Shift+Left` / `Shift+Right`).
pub const SWIPE_FINE_STEP: f32 = 0.01;

/// Which kind of comparison a pair of files uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompareKind {
    Image,
    Text,
}

impl CompareKind {
    /// Maximum readable byte size for this comparison kind.
    pub const fn max_bytes(self) -> u64 {
        match self {
            CompareKind::Image => MAX_COMPARE_IMAGE_BYTES,
            CompareKind::Text => MAX_COMPARE_TEXT_BYTES,
        }
    }
}

/// Source location of one side of a comparison.
#[derive(Clone, Debug)]
pub enum CompareRef {
    Local(PathBuf),
    Drive { email: String, file: openexplorer_gdrive::DriveFile },
    Server { server: Box<openexplorer_remote::Server>, path: String },
    Mock { bytes: Arc<[u8]> },
}

/// Display mode when comparing two images.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ImageCompareMode {
    #[default]
    SideBySide,
    Swipe,
}

/// Display mode when comparing two text files.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextDiffMode {
    #[default]
    Unified,
    Split,
}

impl From<TextDiffMode> for DiffMode {
    fn from(mode: TextDiffMode) -> DiffMode {
        match mode {
            TextDiffMode::Unified => DiffMode::Unified,
            TextDiffMode::Split => DiffMode::Split,
        }
    }
}

/// One side (`Before` / Left or `After` / Right) of a file comparison.
#[derive(Clone, Debug)]
pub struct CompareSide {
    pub name: String,
    pub place: String,
    pub size: Option<u64>,
    pub target: CompareRef,
    pub byte_len: Option<u64>,
    pub image: Option<Image>,
    pub dimensions: Option<[u32; 2]>,
    pub scaled: bool,
    pub decode_error: Option<String>,
}

impl CompareSide {
    pub fn new(name: String, place: String, size: Option<u64>, target: CompareRef) -> Self {
        Self {
            name,
            place,
            size,
            target,
            byte_len: None,
            image: None,
            dimensions: None,
            scaled: false,
            decode_error: None,
        }
    }

    pub fn from_conflict(info: &FileInfo, target: CompareRef) -> Self {
        Self::new(info.name.clone(), info.place.clone(), info.size, target)
    }

    /// Label shown in diff headers and tooltips (including folder when non-empty).
    pub fn display_label(&self) -> String {
        let name = shown(&self.name);
        if self.place.is_empty() {
            name
        } else if self.place.ends_with('/') || self.place.ends_with('\\') {
            format!("{}{name}", self.place)
        } else {
            format!("{}{}{name}", self.place, crate::model::SHOWN_SEP)
        }
    }

    /// Localized `"{{w}} × {{h}} px · {{size}}"` fact line once image dimensions and size are known.
    pub fn dimensions_summary(&self) -> Option<String> {
        let [w, h] = self.dimensions?;
        let bytes = self.byte_len.or(self.size)?;
        Some(tr!("compare.summary_dimensions", w, h, size = format_size(bytes)))
    }
}

/// Resolved pair of files ready to open in [`CompareModal`].
#[derive(Clone, Debug)]
pub struct ComparePair {
    pub kind: CompareKind,
    pub left: CompareSide,
    pub right: CompareSide,
}

/// Background worker output sent back to the UI thread (`Send + Sync + 'static`).
#[derive(Debug)]
pub enum CompareLoaded {
    Images { left: Arc<[u8]>, right: Arc<[u8]> },
    Text { diff: FileDiff, left_len: u64, right_len: u64 },
}

/// Active state of the Compare Files overlay modal.
pub struct CompareModal {
    pub seq: u64,
    pub kind: CompareKind,
    pub left: CompareSide,
    pub right: CompareSide,
    pub image_mode: ImageCompareMode,
    pub text_mode: TextDiffMode,
    pub swipe_split: f32,
    pub dragging_swipe: bool,
    pub diff_state: Option<DiffState>,
    pub added: usize,
    pub removed: usize,
    pub loading: bool,
    pub error: Option<String>,
    pub image_zoom: crate::compare_zoom::CompareImageViewState,
}

impl CompareModal {
    pub fn new(seq: u64, pair: ComparePair) -> Self {
        Self {
            seq,
            kind: pair.kind,
            left: pair.left,
            right: pair.right,
            image_mode: ImageCompareMode::SideBySide,
            text_mode: TextDiffMode::Unified,
            swipe_split: 0.5,
            dragging_swipe: false,
            diff_state: None,
            added: 0,
            removed: 0,
            loading: true,
            error: None,
            image_zoom: crate::compare_zoom::CompareImageViewState::new(),
        }
    }

    /// Checks known metadata sizes against [`CompareKind::max_bytes`] before starting I/O.
    pub fn preflight_size_error(&self) -> Option<String> {
        let cap = self.kind.max_bytes();
        if self.left.size.is_some_and(|n| n > cap) {
            return Some(too_large(&self.left.name, cap));
        }
        if self.right.size.is_some_and(|n| n > cap) {
            return Some(too_large(&self.right.name, cap));
        }
        None
    }

    /// Sets the swipe overlay divider position, clamped to `0.0..=1.0`.
    pub fn set_split(&mut self, split: f32) {
        if split.is_finite() {
            self.swipe_split = split.clamp(0.0, 1.0);
        }
    }

    /// Steps the swipe overlay divider position by `delta`, clamped to `0.0..=1.0`.
    pub fn step_swipe(&mut self, delta: f32) {
        if delta.is_finite() {
            self.set_split(self.swipe_split + delta);
        }
    }

    pub fn set_image_mode(&mut self, mode: ImageCompareMode) {
        self.image_mode = mode;
        self.dragging_swipe = false;
        self.image_zoom.reset();
    }

    pub fn set_text_mode(&mut self, mode: TextDiffMode) {
        self.text_mode = mode;
        if let Some(diff) = &mut self.diff_state {
            diff.set_mode(mode.into());
        }
    }

    /// Switches between the two modes of the current [`CompareKind`].
    #[cfg(test)]
    pub fn toggle_mode(&mut self) {
        match self.kind {
            CompareKind::Image => {
                let next = match self.image_mode {
                    ImageCompareMode::SideBySide => ImageCompareMode::Swipe,
                    ImageCompareMode::Swipe => ImageCompareMode::SideBySide,
                };
                self.set_image_mode(next);
            }
            CompareKind::Text => {
                let next = match self.text_mode {
                    TextDiffMode::Unified => TextDiffMode::Split,
                    TextDiffMode::Split => TextDiffMode::Unified,
                };
                self.set_text_mode(next);
            }
        }
    }

    pub fn set_error(&mut self, err: String) {
        self.error = Some(err);
        self.loading = false;
        self.dragging_swipe = false;
        self.image_zoom.reset();
    }

    /// Submits both image payloads to Rune's off-thread [`ImageCache`] decoder.
    pub fn apply_images(&mut self, images: &ImageCache, left_bytes: Arc<[u8]>, right_bytes: Arc<[u8]>) {
        self.left.byte_len = Some(left_bytes.len() as u64);
        self.right.byte_len = Some(right_bytes.len() as u64);
        let (left_img, left_scaled) = decode_image_bytes(images, left_bytes);
        let (right_img, right_scaled) = decode_image_bytes(images, right_bytes);
        self.left.image = Some(left_img);
        self.left.scaled = left_scaled;
        self.left.decode_error = None;
        self.right.image = Some(right_img);
        self.right.scaled = right_scaled;
        self.right.decode_error = None;
        self.error = None;
        self.loading = true;
        let _ = self.tick();
    }

    /// Installs a computed [`FileDiff`] on the UI thread inside [`DiffState`].
    pub fn apply_text_diff(&mut self, diff: FileDiff, left_len: u64, right_len: u64) {
        if diff.binary {
            self.set_error(t!("compare.binary_file").into());
            return;
        }
        self.left.byte_len = Some(left_len);
        self.right.byte_len = Some(right_len);
        self.added = diff.additions();
        self.removed = diff.deletions();
        let mut state = DiffState::new(vec![diff]);
        state.set_mode(self.text_mode.into());
        self.diff_state = Some(state);
        self.loading = false;
        self.error = None;
    }

    /// Applies the background fetch/diff answer to this modal.
    pub fn apply_loaded(&mut self, result: Result<CompareLoaded, String>, images: Option<&ImageCache>) {
        match result {
            Err(err) => {
                if !err.is_empty() {
                    self.set_error(err);
                }
            }
            Ok(CompareLoaded::Images { left, right }) => {
                if let Some(images) = images {
                    self.apply_images(images, left, right);
                } else {
                    self.set_error(couldnt_read(&self.left.name, "image decoder unavailable"));
                }
            }
            Ok(CompareLoaded::Text { diff, left_len, right_len }) => {
                self.apply_text_diff(diff, left_len, right_len);
            }
        }
    }

    /// Whether the loaded text comparison found zero added and zero removed lines.
    pub fn is_identical_text(&self) -> bool {
        self.kind == CompareKind::Text && self.diff_state.is_some() && self.added == 0 && self.removed == 0
    }

    /// Polls async image decodes, capturing pixel dimensions or decode errors once ready.
    pub fn tick(&mut self) -> bool {
        if self.kind != CompareKind::Image || self.error.is_some() {
            return false;
        }
        let mut changed = false;
        let mut failed: Option<String> = None;
        for side in [&mut self.left, &mut self.right] {
            let Some(img) = &side.image else { continue };
            if !img.is_ready() {
                continue;
            }
            if let Some(err) = img.error() {
                if side.decode_error.is_none() {
                    let msg = couldnt_read(&side.name, &err.0);
                    side.decode_error = Some(msg.clone());
                    failed.get_or_insert(msg);
                    changed = true;
                }
            } else if side.dimensions.is_none() {
                side.dimensions = img.size().or_else(|| img.intrinsic_size().map(|[w, h]| [w.round() as u32, h.round() as u32]));
                changed = true;
            }
        }
        if let Some(err) = failed {
            self.set_error(err);
            return true;
        }
        let both_ready = self.left.image.as_ref().is_some_and(Image::is_ready) && self.right.image.as_ref().is_some_and(Image::is_ready);
        if both_ready && self.loading {
            self.loading = false;
            changed = true;
        }
        changed
    }

    /// Whether headless `--settle` can capture this modal without pending fetches or decodes.
    pub fn settled(&self) -> bool {
        if self.error.is_some() {
            return true;
        }
        match self.kind {
            CompareKind::Text => !self.loading && self.diff_state.is_some(),
            CompareKind::Image => {
                !self.loading
                    && self.left.image.as_ref().is_some_and(Image::is_ready)
                    && self.right.image.as_ref().is_some_and(Image::is_ready)
            }
        }
    }
}

/// Decodes image bytes through Rune's [`ImageCache`] (or via `image` for TIFF), scaling down
/// if either side exceeds `8192` px.
pub fn decode_image_bytes(images: &ImageCache, bytes: Arc<[u8]>) -> (Image, bool) {
    let size = imagesize::blob_size(&bytes);
    let oversized = size.as_ref().is_ok_and(|s| s.width > MAX_IMAGE_SIDE || s.height > MAX_IMAGE_SIDE);
    if crate::preview::is_tiff_bytes(&bytes) {
        let img = if oversized {
            crate::preview::load_tiff_bytes(images, bytes, 1 << 20, 1 << 30, Some(MAX_IMAGE_SIDE as u32), BIG_IMAGE_LIMITS)
        } else {
            crate::preview::load_tiff_bytes(images, bytes, MAX_IMAGE_SIDE as u32, (MAX_IMAGE_SIDE * MAX_IMAGE_SIDE) as u64, None, ImageLimits::new())
        };
        return (img, oversized);
    }
    if oversized {
        (images.load_scaled_with_limits(bytes, MAX_IMAGE_SIDE as f32, 1.0, BIG_IMAGE_LIMITS), true)
    } else {
        (images.load(bytes), false)
    }
}

/// Lowercased extension matching `Entry::ext`.
fn ext_of(name: &str) -> Option<String> {
    let (stem, ext) = name.rsplit_once('.')?;
    (!stem.is_empty() && !ext.is_empty() && ext.len() <= 8 && !ext.contains(' ')).then(|| ext.to_ascii_lowercase())
}

/// Whether `name` uses an image format decoded by Rune (`preview::decodes` set).
fn is_decoded_image_ext(ext: Option<&str>) -> bool {
    matches!(
        ext,
        Some("jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "heic" | "heif" | "ico" | "svg" | "tif" | "tiff" | "avif" | "jxl" | "exr")
    )
}

/// Binary extensions that `Entry::kind()` leaves as `Kind::Other` (must never compare as text).
fn is_known_binary_ext(ext: Option<&str>) -> bool {
    matches!(
        ext,
        Some(
            "pages"
                | "numbers"
                | "bin"
                | "dat"
                | "dll"
                | "so"
                | "dylib"
                | "o"
                | "obj"
                | "a"
                | "lib"
                | "pdb"
                | "class"
                | "jar"
                | "war"
                | "pyc"
                | "pyo"
                | "wasm"
                | "woff"
                | "woff2"
                | "ttf"
                | "otf"
                | "eot"
                | "sqlite"
                | "sqlite3"
                | "db"
                | "mdb"
                | "psd"
                | "ai"
                | "eps"
                | "indd"
                | "blend"
                | "fbx"
                | "glb"
                | "gltf"
                | "pak"
                | "vmdk"
                | "qcow2"
                | "img"
                | "cab"
                | "sys"
                | "drv"
                | "com"
                | "scr"
        )
    )
}

fn is_binary_mime(mime: Option<&str>) -> bool {
    let Some(m) = mime else { return false };
    let essence = m.split(';').next().unwrap_or("").trim();
    essence.starts_with("video/")
        || essence.starts_with("audio/")
        || (essence.starts_with("image/") && !essence.eq_ignore_ascii_case("image/svg+xml"))
        || matches!(
            essence,
            "application/pdf"
                | "application/zip"
                | "application/x-gzip"
                | "application/x-tar"
                | "application/x-7z-compressed"
                | "application/x-rar-compressed"
                | "application/octet-stream"
                | "application/x-executable"
                | "application/x-msdownload"
                | "application/wasm"
        )
}

fn classify_one(name: &str, mime: Option<&str>) -> Option<CompareKind> {
    if name.is_empty() || mime.is_some_and(|m| m.starts_with("application/vnd.google-apps.")) {
        return None;
    }
    let ext = ext_of(name);
    if is_decoded_image_ext(ext.as_deref()) {
        return Some(CompareKind::Image);
    }
    let synthetic = Entry {
        id: name.to_string(),
        name: name.to_string(),
        is_dir: false,
        size: None,
        modified: None,
        target: None,
        mime: mime.map(str::to_string),
        md5: None,
        starred: false,
        drive_origin: None,
    };
    if crate::preview_text::form(&synthetic).is_some() {
        return Some(CompareKind::Text);
    }
    if synthetic.kind() == Kind::Other && !is_known_binary_ext(ext.as_deref()) && !is_binary_mime(mime) {
        return Some(CompareKind::Text);
    }
    None
}

/// Classifies a pair of file names and optional MIME types into [`CompareKind`], returning
/// `None` if either is a Google Doc, unsupported, or their kinds do not match.
pub fn classify_names_and_mimes(left_name: &str, left_mime: Option<&str>, right_name: &str, right_mime: Option<&str>) -> Option<CompareKind> {
    let left = classify_one(left_name, left_mime)?;
    let right = classify_one(right_name, right_mime)?;
    (left == right).then_some(left)
}

/// Whether two conflict prompt items can be compared visually.
pub fn can_compare_conflict(src: &FileInfo, dst: &FileInfo, src_ref: Option<&CompareRef>, dst_ref: Option<&CompareRef>) -> Option<CompareKind> {
    if src.is_dir || dst.is_dir {
        return None;
    }
    let (Some(sr), Some(dr)) = (src_ref, dst_ref) else {
        return None;
    };
    fn ref_mime(r: &CompareRef) -> Option<&str> {
        match r {
            CompareRef::Drive { file, .. } if !file.mime.is_empty() => Some(file.mime.as_str()),
            _ => None,
        }
    }
    classify_names_and_mimes(&src.name, ref_mime(sr), &dst.name, ref_mime(dr))
}

fn entry_to_ref(loc: &Location, e: &Entry) -> Option<CompareRef> {
    if e.is_dir || e.mime.as_deref().is_some_and(|m| m.starts_with("application/vnd.google-apps.")) {
        return None;
    }
    match loc {
        Location::Local(_) | Location::Found(_) => loc.local_path(e).map(CompareRef::Local),
        Location::Drive { space: Space::Trash, .. } => None,
        Location::Drive { .. } | Location::DriveSearch(_) => {
            let email = crate::actions::item_account(loc, e)?.to_string();
            let file = crate::actions::drive_file(e);
            Some(CompareRef::Drive { email, file })
        }
        Location::Server { server, .. } => {
            let path = crate::servers::path_of(loc, e)?;
            Some(CompareRef::Server { server: server.clone(), path })
        }
        Location::Computer | Location::Mock(_) => None,
    }
}

fn entry_place(pane: &Pane, e: &Entry) -> String {
    match &pane.loc {
        Location::Local(dir) => dir.display().to_string(),
        Location::Found(_) => Path::new(&e.id).parent().map(|p| p.display().to_string()).unwrap_or_default(),
        _ => pane.title(),
    }
}

fn side_from_pane(pane: &Pane, e: &Entry) -> Option<CompareSide> {
    let target = entry_to_ref(&pane.loc, e)?;
    Some(CompareSide::new(e.name.clone(), entry_place(pane, e), e.size, target))
}

fn single_pane_entry(pane: &Pane) -> Option<&Entry> {
    if pane.selected.len() == 1 {
        let id = pane.selected.iter().next()?;
        pane.entry(id)
    } else if pane.selected.is_empty() {
        let id = pane.cursor.as_deref()?;
        pane.entry(id)
    } else {
        None
    }
}

/// Resolves two comparable files from the active pane (2 selected) or across active + partner
/// panes (`1` selected or cursor when `pane_layout.count() >= 2`).
pub fn resolve_from_panes(s: &State, pane: usize) -> Result<ComparePair, String> {
    resolve_panes(&s.panes, s.settings.pane_layout, pane)
}

/// Pure selection resolver over `panes` and `pane_layout`.
pub fn resolve_panes(panes: &[Pane], pane_layout: PaneLayout, pane: usize) -> Result<ComparePair, String> {
    let need = || Err(t!("compare.need_two_files").into());
    let count = pane_layout.count();
    if pane >= count || pane >= panes.len() {
        return need();
    }
    let active = &panes[pane];
    let ((left_pane, left_entry), (right_pane, right_entry)) = if active.selected.len() == 2 {
        let mut chosen = active.entries.iter().filter(|e| active.selected.contains(&e.id));
        let (Some(a), Some(b), None) = (chosen.next(), chosen.next(), chosen.next()) else {
            return need();
        };
        ((active, a), (active, b))
    } else if active.selected.len() <= 1 && count >= 2 {
        let partner = if count == 2 { 1 - pane } else { pane ^ 1 };
        if partner >= panes.len() {
            return need();
        }
        let left_idx = pane.min(partner);
        let right_idx = pane.max(partner);
        let (lp, rp) = (&panes[left_idx], &panes[right_idx]);
        let (Some(le), Some(re)) = (single_pane_entry(lp), single_pane_entry(rp)) else {
            return need();
        };
        ((lp, le), (rp, re))
    } else {
        return need();
    };

    if left_entry.is_dir || right_entry.is_dir {
        return need();
    }
    let Some(kind) = classify_names_and_mimes(&left_entry.name, left_entry.mime.as_deref(), &right_entry.name, right_entry.mime.as_deref()) else {
        return need();
    };
    let (Some(left), Some(right)) = (side_from_pane(left_pane, left_entry), side_from_pane(right_pane, right_entry)) else {
        return need();
    };
    Ok(ComparePair { kind, left, right })
}

pub(crate) fn too_large(name: &str, cap: u64) -> String {
    tr!("compare.too_large", name = shown(name), size = cap >> 20)
}

pub(crate) fn couldnt_read(name: &str, err: impl std::fmt::Display) -> String {
    tr!("compare.couldnt_read", name = shown(name), error = err)
}

/// Decodes text bytes (UTF-8 BOM, UTF-16LE/BE BOM, UTF-8, or Windows-1252), rejecting binary
/// files containing NUL bytes or excessive control characters.
pub fn decode_text(bytes: &[u8]) -> Result<String, String> {
    crate::preview_text::decode(bytes.to_vec()).ok_or_else(|| t!("compare.binary_file").into())
}

/// Reads bytes for `r`, enforcing [`CompareKind::max_bytes`] before and during reading.
pub fn fetch_ref_bytes(
    r: &CompareRef,
    name: &str,
    kind: CompareKind,
    keep_going: &dyn Fn() -> bool,
    drive: &dyn Fn(&str) -> Result<Arc<openexplorer_gdrive::Drive>, String>,
    pool: Option<&openexplorer_remote::Pool>,
) -> Result<Arc<[u8]>, String> {
    if !keep_going() {
        return Err(String::new());
    }
    let cap = kind.max_bytes();
    match r {
        CompareRef::Mock { bytes } => {
            if bytes.len() as u64 > cap {
                return Err(too_large(name, cap));
            }
            Ok(Arc::clone(bytes))
        }
        CompareRef::Local(path) => {
            if let Ok(meta) = std::fs::metadata(path)
                && meta.len() > cap
            {
                return Err(too_large(name, cap));
            }
            let file = std::fs::File::open(path).map_err(|e| couldnt_read(name, e))?;
            let mut out = Vec::new();
            file.take(cap + 1).read_to_end(&mut out).map_err(|e| couldnt_read(name, e))?;
            if !keep_going() {
                return Err(String::new());
            }
            if out.len() as u64 > cap {
                return Err(too_large(name, cap));
            }
            Ok(Arc::from(out))
        }
        CompareRef::Drive { email, file } => {
            if file.size.is_some_and(|n| n > cap) {
                return Err(too_large(name, cap));
            }
            let d = drive(email)?;
            let mut reader = d.open_media(file, 0).map_err(|e| couldnt_read(name, e))?;
            let mut out = Vec::new();
            let mut buf = vec![0u8; 64 << 10];
            loop {
                if !keep_going() {
                    return Err(String::new());
                }
                let n = reader.read(&mut buf).map_err(|e| couldnt_read(name, e))?;
                if n == 0 {
                    return Ok(Arc::from(out));
                }
                if out.len() as u64 + n as u64 > cap {
                    return Err(too_large(name, cap));
                }
                out.extend_from_slice(&buf[..n]);
            }
        }
        CompareRef::Server { server, path } => {
            let Some(pool) = pool else {
                return Err(couldnt_read(name, "server pool unavailable"));
            };
            crate::servers::with(pool, server, |c| {
                if !keep_going() {
                    return Err(String::new());
                }
                let mut out = Vec::new();
                let mut exceeded = false;
                let got = c.download(path, &mut out, &mut |n| {
                    if n > cap {
                        exceeded = true;
                        return false;
                    }
                    keep_going()
                });
                if !keep_going() {
                    return Err(String::new());
                }
                if exceeded || out.len() as u64 > cap {
                    return Err(too_large(name, cap));
                }
                match got {
                    Ok(()) => Ok(Arc::from(out)),
                    Err(e) => Err(couldnt_read(name, e)),
                }
            })
        }
    }
}

/// Fetches both sides off the UI thread and computes the [`FileDiff`] for text comparisons.
pub fn load_compare_pair(
    kind: CompareKind,
    left: &CompareSide,
    right: &CompareSide,
    keep_going: &dyn Fn() -> bool,
    drive: &dyn Fn(&str) -> Result<Arc<openexplorer_gdrive::Drive>, String>,
    pool: Option<&openexplorer_remote::Pool>,
) -> Result<CompareLoaded, String> {
    let cap = kind.max_bytes();
    if left.size.is_some_and(|n| n > cap) {
        return Err(too_large(&left.name, cap));
    }
    if right.size.is_some_and(|n| n > cap) {
        return Err(too_large(&right.name, cap));
    }
    let left_bytes = fetch_ref_bytes(&left.target, &left.name, kind, keep_going, drive, pool)?;
    let right_bytes = fetch_ref_bytes(&right.target, &right.name, kind, keep_going, drive, pool)?;
    match kind {
        CompareKind::Image => Ok(CompareLoaded::Images { left: left_bytes, right: right_bytes }),
        CompareKind::Text => {
            let left_text = decode_text(&left_bytes)?;
            let right_text = decode_text(&right_bytes)?;
            let diff = FileDiff::between_with(
                Some(left.display_label()),
                Some(right.display_label()),
                &left_text,
                &right_text,
                DiffOptions::new(),
            );
            if diff.binary {
                return Err(t!("compare.binary_file").into());
            }
            Ok(CompareLoaded::Text {
                diff,
                left_len: left_bytes.len() as u64,
                right_len: right_bytes.len() as u64,
            })
        }
    }
}

static LATEST_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Opens the Compare modal for two files selected in `pane` or across dual panes, or sets
/// `s.status` when the selection cannot be compared.
pub fn open_from_panes(s: &mut State, pane: usize) {
    match resolve_from_panes(s, pane) {
        Ok(pair) => open_pair(s, pair),
        Err(msg) => s.status = msg,
    }
}

/// Opens the Compare modal from the active overwrite conflict prompt without closing `Dialog::Conflict`.
pub fn open_from_conflict(s: &mut State) {
    let Some(crate::actions::Dialog::Conflict(prompt)) = &s.dialog else { return };
    let (Some(sr), Some(dr)) = (&prompt.src_ref, &prompt.dst_ref) else { return };
    let Some(kind) = can_compare_conflict(&prompt.src, &prompt.dst, Some(sr), Some(dr)) else {
        return;
    };
    let pair = ComparePair {
        kind,
        left: CompareSide::from_conflict(&prompt.src, sr.clone()),
        right: CompareSide::from_conflict(&prompt.dst, dr.clone()),
    };
    open_pair(s, pair);
}

/// Starts loading `pair` off the UI thread and installs the modal on [`State::compare`].
pub fn open_pair(s: &mut State, pair: ComparePair) {
    let seq = LATEST_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    let mut modal = CompareModal::new(seq, pair);
    if let Some(err) = modal.preflight_size_error() {
        modal.set_error(err);
        s.compare = Some(modal);
        return;
    }
    let kind = modal.kind;
    let left = modal.left.clone();
    let right = modal.right.clone();
    let left_acct = match &left.target {
        CompareRef::Drive { email, .. } => Some((email.clone(), crate::AccountRef::of(s, email))),
        _ => None,
    };
    let right_acct = match &right.target {
        CompareRef::Drive { email, .. } => Some((email.clone(), crate::AccountRef::of(s, email))),
        _ => None,
    };
    let pool = matches!(
        (&left.target, &right.target),
        (CompareRef::Server { .. }, _) | (_, CompareRef::Server { .. })
    )
    .then(|| s.servers.pool.clone());
    s.compare = Some(modal);

    crate::background(s, move |emit| {
        let left_acct = std::cell::RefCell::new(left_acct);
        let right_acct = std::cell::RefCell::new(right_acct);
        let opened = std::cell::RefCell::new(std::collections::HashMap::<String, Arc<openexplorer_gdrive::Drive>>::new());
        let drive = |email: &str| -> Result<Arc<openexplorer_gdrive::Drive>, String> {
            if let Some(d) = opened.borrow().get(email) {
                return Ok(Arc::clone(d));
            }
            let acct = if left_acct.borrow().as_ref().is_some_and(|(e, _)| e == email) {
                left_acct.borrow_mut().take().map(|(_, a)| a)
            } else if right_acct.borrow().as_ref().is_some_and(|(e, _)| e == email) {
                right_acct.borrow_mut().take().map(|(_, a)| a)
            } else {
                None
            };
            let Some(acct) = acct else {
                return Err(couldnt_read(email, "account unavailable"));
            };
            let d = acct.open(emit)?;
            opened.borrow_mut().insert(email.to_string(), Arc::clone(&d));
            Ok(d)
        };
        let keep_going = || LATEST_SEQ.load(std::sync::atomic::Ordering::Relaxed) == seq;
        let result = crate::catch_panic(t!("compare.title"), || {
            load_compare_pair(kind, &left, &right, &keep_going, &drive, pool.as_deref())
        });
        emit(crate::Msg::CompareLoaded { seq, result });
    });
}

/// Applies the background fetch/diff answer to the active Compare modal if `seq` is still current.
pub fn arrived(s: &mut State, seq: u64, result: Result<CompareLoaded, String>) {
    let Some(modal) = &mut s.compare else { return };
    if modal.seq != seq {
        return;
    }
    let images = s.previews.images();
    modal.apply_loaded(result, images);
}

/// Closes the Compare modal without touching any underlying dialog (such as `Dialog::Conflict`).
pub fn close(s: &mut State) {
    if s.compare.take().is_some() {
        LATEST_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Polls image decodes and active zoom/pan springs for the Compare modal.
pub fn tick(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    let Some(cmp) = &mut s.compare else { return false };
    let mut changed = cmp.tick();
    if cmp.kind == CompareKind::Image && cmp.image_zoom.zoom.gliding() {
        changed |= cmp.image_zoom.poll(now, tx);
    }
    changed
}

/// Handles keyboard shortcuts while the Compare modal is open (`Escape` fits zoom first, then
/// closes; `0`/`Cmd+0`/`+`/`-` control image zoom; `Left`/`Right` step swipe split).
pub fn key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(cmp) = &mut s.compare else { return false };
    if ev.key == Key::Escape {
        if cmp.kind == CompareKind::Image && cmp.image_zoom.is_zoomed() {
            cmp.image_zoom.fit(tx);
        } else {
            close(s);
        }
        return true;
    }
    if cmp.kind == CompareKind::Image {
        if cmp.image_zoom.zoom.pane_key(ev, tx) {
            return true;
        }
        if cmp.image_mode == ImageCompareMode::Swipe && !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt {
            let step = if ev.mods.shift { SWIPE_FINE_STEP } else { SWIPE_STEP };
            match ev.key {
                Key::Left => {
                    cmp.step_swipe(-step);
                    return true;
                }
                Key::Right => {
                    cmp.step_swipe(step);
                    return true;
                }
                _ => {}
            }
        }
    }
    false
}

/// Whether headless `--settle` can capture without pending compare fetches or image decodes.
pub fn settled(s: &State) -> bool {
    s.compare.as_ref().is_none_or(CompareModal::settled)
}

fn tone_pill(k: &Kit, tone: crate::ui::Tone, key: &'static str, words: String) -> El {
    let (_, fill, ink) = crate::ui::tone(k, tone);
    row()
        .key(key)
        .h(20.0)
        .px(8.0)
        .center_y()
        .radius(10.0)
        .fill(fill)
        .child(text(words).font(rune::TextStyle { weight: 600.0, ..k.ty.caption() }).color(ink))
}

fn overlay_pill(k: &Kit, tone: crate::ui::Tone, key: &'static str, words: String) -> El {
    let (_, tone_fill, ink) = crate::ui::tone(k, tone);
    let bg = crate::ui::popup_fill(k).mix(tone_fill, if k.dark { 0.35 } else { 0.25 });
    row()
        .key(key)
        .h(22.0)
        .px(9.0)
        .center_y()
        .radius(11.0)
        .fill(k.alpha(bg, 0.92))
        .border(1.0, k.alpha(k.c.text_base, if k.dark { 0.14 } else { 0.08 }))
        .child(text(words).font(rune::TextStyle { weight: 600.0, ..k.ty.caption() }).color(ink).truncate().max_w(260.0))
}

fn diff_label(label: DiffLabel<'_>) -> Option<String> {
    match label {
        DiffLabel::List => Some(t!("compare.diff_list").into()),
        DiffLabel::NoNewlineAtEndOfFile => Some(t!("compare.diff_no_newline").into()),
        DiffLabel::UnchangedLines(n) => Some(tn!("compare.diff_unchanged_lines", n)),
        DiffLabel::UnmodifiedLines(n) => Some(tn!("compare.diff_unmodified_lines", n)),
        DiffLabel::ShowHiddenLines(n) => Some(tr!("compare.diff_show_hidden_lines", count = n)),
        DiffLabel::ShowMoreLinesAbove(n) => Some(tr!("compare.diff_show_more_above", count = n)),
        DiffLabel::ShowMoreLinesBelow(n) => Some(tr!("compare.diff_show_more_below", count = n)),
        DiffLabel::ShowAllLines(n) => Some(tr!("compare.diff_show_all_lines", count = n)),
        DiffLabel::ExpandFile => Some(t!("compare.diff_expand_file").into()),
        DiffLabel::CollapseFile => Some(t!("compare.diff_collapse_file").into()),
        DiffLabel::FileStatus(status) => Some(
            match status {
                FileStatus::Added => t!("compare.diff_status_added"),
                FileStatus::Deleted => t!("compare.diff_status_deleted"),
                FileStatus::Renamed => t!("compare.diff_status_renamed"),
                FileStatus::Copied => t!("compare.diff_status_copied"),
                FileStatus::Modified => t!("compare.diff_status_modified"),
            }
            .into(),
        ),
        DiffLabel::BinaryFile => Some(t!("compare.diff_binary_file").into()),
        DiffLabel::EmptyFile => Some(t!("compare.diff_empty_file").into()),
        DiffLabel::NoChanges => Some(t!("compare.diff_no_changes").into()),
        _ => None,
    }
}

fn side_natural(side: &CompareSide, fallback: [f32; 2]) -> [f32; 2] {
    side.dimensions
        .map(|[w, h]| [w.max(1) as f32, h.max(1) as f32])
        .or_else(|| side.image.as_ref().and_then(Image::intrinsic_size))
        .unwrap_or(fallback)
}

fn compare_natural(cmp: &CompareModal, stage_size: [f32; 2]) -> [f32; 2] {
    let left = side_natural(&cmp.left, stage_size);
    if cmp.left.dimensions.is_some() || cmp.left.image.as_ref().and_then(Image::intrinsic_size).is_some() {
        left
    } else {
        side_natural(&cmp.right, stage_size)
    }
}

fn side_image_rect(side: &CompareSide, stage_w: f32, stage_h: f32, scale: f32) -> [f32; 4] {
    let [nw, nh] = side_natural(side, [stage_w, stage_h]);
    let k = (stage_w / nw.max(1.0)).min(stage_h / nh.max(1.0)).min(1.0);
    let w = nw * k * scale;
    let h = nh * k * scale;
    [(stage_w - w) / 2.0, (stage_h - h) / 2.0, w, h]
}

fn image_compare_head(k: &Kit, cmp: &CompareModal) -> El {
    let selected = match cmp.image_mode {
        ImageCompareMode::SideBySide => 0,
        ImageCompareMode::Swipe => 1,
    };
    let toggle = SegmentedControl::new(
        &[t!("compare.mode_side_by_side"), t!("compare.mode_swipe")],
        Some(selected),
    )
    .fit()
    .label(t!("compare.display_mode"))
    .on_pick(|s: &mut State, idx, _| {
        if let Some(cmp) = &mut s.compare {
            let next = if idx == 0 {
                ImageCompareMode::SideBySide
            } else {
                ImageCompareMode::Swipe
            };
            cmp.set_image_mode(next);
        }
    })
    .build(k)
    .key("compare-image-mode");

    let mut head = row()
        .key("dialog-head")
        .w_full()
        .pl(20.0)
        .pr(12.0)
        .pt(14.0)
        .pb(4.0)
        .gap(10.0)
        .center_y()
        .child(row().grow(1.0).w(0.0).min_w(0.0).child(crate::ui::dialog_title(k, t!("compare.title"))));

    if cmp.image_zoom.is_zoomed() {
        let pct = cmp.image_zoom.zoom_percent();
        let zoom_pill = Button::new(format!("{pct}% · {}", t!("compare.fit")))
            .variant(ButtonVariant::Neutral)
            .control_size(rune_kit::ControlSize::Regular)
            .help(t!("compare.reset_zoom"))
            .on_press(|s: &mut State, tx: &mut Tx| {
                if let Some(cmp) = &mut s.compare {
                    cmp.image_zoom.fit(tx);
                }
            })
            .build(k)
            .cursor(Cursor::Pointer)
            .key("compare-zoom-reset");
        head = head.child(zoom_pill);
    }

    head.child(toggle)
        .child(crate::ui::dialog_close_button(k, close))
}

fn image_side_card(
    k: &Kit,
    key: &'static str,
    pill: (&'static str, crate::ui::Tone, &str),
    side: &CompareSide,
    cmp: &CompareModal,
    stage_size: [f32; 2],
) -> El {
    let (pill_key, pill_tone, pill_text) = pill;
    let [stage_w, stage_h] = stage_size;
    let label = side.display_label();
    let facts = side.dimensions_summary().unwrap_or_default();
    let head = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(tone_pill(k, pill_tone, pill_key, pill_text.to_string()))
        .child(
            text(label.clone())
                .font(k.ty.text_xsmall)
                .color(k.c.text_base)
                .truncate()
                .grow(1.0)
                .w(0.0)
                .min_w(0.0)
                .help_when_truncated(label),
        )
        .child(text(facts).font(k.ty.text_xsmall).color(k.c.text_muted));

    let stage_cursor = if cmp.image_zoom.dragging() {
        Cursor::Grabbing
    } else if cmp.image_zoom.is_zoomed() {
        Cursor::Grab
    } else {
        Cursor::Default
    };

    let mut img_box = col()
        .key(format!("{key}-stage"))
        .w(stage_w)
        .h(stage_h)
        .radius(7.0)
        .clip_rounded(7.0)
        .fill(crate::ui::opt_page_color(k))
        .cursor(stage_cursor)
        .on_wheel(|s: &mut State, ev, tx| {
            s.compare.as_mut().is_some_and(|c| c.image_zoom.on_wheel(ev, tx))
        })
        .on_magnify(|s: &mut State, ev, tx| {
            s.compare.as_mut().is_some_and(|c| c.image_zoom.on_magnify(ev, tx))
        })
        .on_drag(|s: &mut State, d, tx| {
            if let Some(c) = &mut s.compare {
                let _ = c.image_zoom.on_drag(d, tx);
            }
        });
    if let Some(img) = &side.image {
        let [ix, iy, iw, ih] = side_image_rect(side, stage_w, stage_h, cmp.image_zoom.zoom.scale());
        img_box = img_box.child(
            el().absolute(ix, iy)
                .size(iw, ih)
                .live_offset(cmp.image_zoom.zoom.pan_live())
                .instant_changes()
                .pixels(img.pixels()),
        );
    }

    crate::ui::opt_card(k, key)
        .grow(1.0)
        .w(0.0)
        .min_w(0.0)
        .h_full()
        .padding(10.0)
        .gap(8.0)
        .child(head)
        .child(img_box)
}

fn image_swipe_body(k: &Kit, cmp: &CompareModal, stage_w: f32, stage_h: f32) -> El {
    let split_w = (stage_w * cmp.swipe_split).clamp(0.0, stage_w);
    let divider_x = (split_w - 1.0).clamp(0.0, (stage_w - 2.0).max(0.0));
    let handle_x = (split_w - 14.0).clamp(0.0, (stage_w - 28.0).max(0.0));
    let handle_y = ((stage_h - 28.0) / 2.0).max(0.0);

    let stage_cursor = if cmp.dragging_swipe || cmp.image_zoom.dragging() {
        Cursor::Grabbing
    } else if cmp.image_zoom.is_zoomed() {
        Cursor::Grab
    } else {
        Cursor::ResizeColumn
    };

    let mut stage = col()
        .key("compare-swipe-stage")
        .w(stage_w)
        .h(stage_h)
        .radius(7.0)
        .clip_rounded(7.0)
        .fill(crate::ui::opt_page_color(k))
        .cursor(stage_cursor)
        .on_wheel(|s: &mut State, ev, tx| {
            s.compare.as_mut().is_some_and(|c| c.image_zoom.on_wheel(ev, tx))
        })
        .on_magnify(|s: &mut State, ev, tx| {
            s.compare.as_mut().is_some_and(|c| c.image_zoom.on_magnify(ev, tx))
        })
        .on_drag(move |s: &mut State, d: &mut Drag, tx| {
            let Some(cmp) = &mut s.compare else { return };
            match d.phase {
                Phase::Down => {
                    let near_divider = !cmp.image_zoom.is_zoomed() || (d.x - split_w).abs() <= 20.0;
                    if near_divider {
                        cmp.dragging_swipe = true;
                        if d.w > 0.0 {
                            cmp.set_split(d.x / d.w);
                        }
                    } else {
                        cmp.dragging_swipe = false;
                        let _ = cmp.image_zoom.on_drag(d, tx);
                    }
                }
                Phase::Move => {
                    if cmp.dragging_swipe {
                        if d.w > 0.0 {
                            cmp.set_split(d.x / d.w);
                        }
                    } else {
                        let _ = cmp.image_zoom.on_drag(d, tx);
                    }
                }
                Phase::Up => {
                    if cmp.dragging_swipe {
                        cmp.dragging_swipe = false;
                        if d.w > 0.0 {
                            cmp.set_split(d.x / d.w);
                        }
                    } else {
                        let _ = cmp.image_zoom.on_drag(d, tx);
                    }
                }
            }
        });

    let scale = cmp.image_zoom.zoom.scale();
    if let Some(right_img) = &cmp.right.image {
        let [rx, ry, rw, rh] = side_image_rect(&cmp.right, stage_w, stage_h, scale);
        stage = stage.child(
            el().key("compare-swipe-after")
                .absolute(rx, ry)
                .size(rw, rh)
                .live_offset(cmp.image_zoom.zoom.pan_live())
                .instant_changes()
                .pixels(right_img.pixels()),
        );
    }
    if let Some(left_img) = &cmp.left.image {
        let [lx, ly, lw, lh] = side_image_rect(&cmp.left, stage_w, stage_h, scale);
        stage = stage.child(
            row()
                .key("compare-swipe-before-clip")
                .absolute(0.0, 0.0)
                .w(split_w)
                .h(stage_h)
                .clip_soft(0.0)
                .instant_changes()
                .child(
                    el().key("compare-swipe-before")
                        .absolute(lx, ly)
                        .size(lw, lh)
                        .live_offset(cmp.image_zoom.zoom.pan_live())
                        .instant_changes()
                        .pixels(left_img.pixels()),
                ),
        );
    }

    let before_badge = overlay_pill(
        k,
        crate::ui::Tone::Grey,
        "compare-swipe-before-pill",
        format!("{} · {}", t!("compare.before"), shown(&cmp.left.name)),
    )
    .absolute(10.0, 10.0);
    let after_badge = row()
        .key("compare-swipe-after-wrap")
        .pin(None, Some(10.0), Some(10.0), None)
        .justify_end()
        .child(overlay_pill(
            k,
            crate::ui::Tone::Blue,
            "compare-swipe-after-pill",
            format!("{} · {}", t!("compare.after"), shown(&cmp.right.name)),
        ));

    let divider = el()
        .key("compare-swipe-divider")
        .absolute(divider_x, 0.0)
        .w(2.0)
        .h(stage_h)
        .instant_changes()
        .fill(Color::WHITE)
        .box_shadow(rune::Shadow { blur: 6.0, color: k.dark_a(0.35), ..Default::default() });
    let handle = row()
        .key("compare-swipe-handle")
        .absolute(handle_x, handle_y)
        .size(28.0, 28.0)
        .radius(14.0)
        .instant_changes()
        .center()
        .fill(crate::ui::popup_fill(k))
        .border(1.0, k.alpha(k.c.text_base, if k.dark { 0.22 } else { 0.16 }))
        .box_shadow(rune::Shadow { y: 2.0, blur: 8.0, color: k.dark_a(0.24), ..Default::default() })
        .child(icon(&crate::icons::SYNC_SWAP, 13.0).color(k.c.text_base));

    stage = stage.child(before_badge).child(after_badge).child(divider).child(handle);

    let left_facts = cmp
        .left
        .dimensions_summary()
        .map(|s| format!("{}: {s}", t!("compare.before")))
        .unwrap_or_default();
    let right_facts = cmp
        .right
        .dimensions_summary()
        .map(|s| format!("{}: {s}", t!("compare.after")))
        .unwrap_or_default();

    let facts_row = row()
        .w_full()
        .px(4.0)
        .justify_between()
        .gap(12.0)
        .child(text(left_facts).font(k.ty.text_xsmall).color(k.c.text_muted).truncate().shrink().min_w(0.0))
        .child(text(right_facts).font(k.ty.text_xsmall).color(k.c.text_muted).truncate().shrink().min_w(0.0));

    crate::ui::opt_card(k, "compare-swipe-card")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .padding(10.0)
        .gap(8.0)
        .child(stage)
        .child(facts_row)
}

fn text_compare_body(s: &State, k: &Kit, cmp: &CompareModal) -> El {
    let pair_title = format!("{} → {}", shown(&cmp.left.name), shown(&cmp.right.name));
    let mut left_meta = row()
        .grow(1.0)
        .w(0.0)
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(text(pair_title.clone()).font(k.ty.text_small_medium).color(k.c.text_base).truncate().shrink().min_w(0.0).help_when_truncated(pair_title));
    if cmp.is_identical_text() {
        left_meta = left_meta.child(tone_pill(k, crate::ui::Tone::Blue, "compare-identical-pill", t!("compare.identical").into()));
    } else {
        left_meta = left_meta
            .child(tone_pill(k, crate::ui::Tone::Green, "compare-added-pill", format!("+{}", cmp.added)))
            .child(tone_pill(k, crate::ui::Tone::Red, "compare-removed-pill", format!("-{}", cmp.removed)));
    }

    let selected = match cmp.text_mode {
        TextDiffMode::Unified => 0,
        TextDiffMode::Split => 1,
    };
    let toggle = SegmentedControl::new(
        &[t!("compare.mode_unified"), t!("compare.mode_side_by_side")],
        Some(selected),
    )
    .fit()
    .label(t!("compare.display_mode"))
    .on_pick(|s: &mut State, idx, _| {
        if let Some(cmp) = &mut s.compare {
            let next = if idx == 0 {
                TextDiffMode::Unified
            } else {
                TextDiffMode::Split
            };
            cmp.set_text_mode(next);
        }
    })
    .build(k)
    .key("compare-text-mode");

    let sub_bar = row().key("compare-text-bar").w_full().gap(10.0).center_y().child(left_meta).child(toggle);

    let diff_view = DiffView::new(
        |s: &State| {
            s.compare
                .as_ref()
                .and_then(|c| c.diff_state.as_ref())
                .expect("diff_state present")
        },
        |s: &mut State| {
            s.compare
                .as_mut()
                .and_then(|c| c.diff_state.as_mut())
                .expect("diff_state present")
        },
    )
    .key(format!("compare-diff-{}", cmp.seq))
    .scroll_bar_styled(crate::ui::bar_style(k))
    .labels(diff_label)
    .build(s, k);

    let diff_frame = col()
        .key("compare-diff-frame")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .radius(10.0)
        .clip_rounded(10.0)
        .border(1.0, k.alpha(k.c.text_base, if k.dark { 0.12 } else { 0.09 }))
        .child(diff_view);

    col().w_full().grow(1.0).min_h(0.0).gap(10.0).child(sub_bar).child(diff_frame)
}

/// Renders the Compare Files overlay modal above dialogs/previews and below Licenses.
pub fn layer(s: &State, k: &Kit, window: [f32; 2], layer: &mut Vec<El>) {
    let Some(cmp) = &s.compare else { return };
    let modal_max_w = 960.0;
    let dialog_w = (window[0] - 34.0).clamp(320.0, modal_max_w);
    let content_h = (window[1] - 134.0).clamp(220.0, 560.0);

    let sbs_stage_w = (((dialog_w - 40.0) - 12.0) / 2.0 - 20.0).max(120.0);
    let sbs_stage_h = ((content_h - 20.0) - 20.0 - 28.0).max(120.0);
    let swipe_stage_w = (dialog_w - 40.0 - 20.0).max(200.0);
    let swipe_stage_h = (content_h - 20.0 - 46.0).max(150.0);

    if cmp.kind == CompareKind::Image && cmp.error.is_none() && !cmp.loading {
        cmp.image_zoom.zoom.set_reduced_motion(!s.settings.zoom_animated());
        let stage_size = match cmp.image_mode {
            ImageCompareMode::SideBySide => [sbs_stage_w, sbs_stage_h],
            ImageCompareMode::Swipe => [swipe_stage_w, swipe_stage_h],
        };
        let natural = compare_natural(cmp, stage_size);
        let _ = cmp.image_zoom.measure(stage_size, [0.0; 4], natural);
    }

    let head = if cmp.kind == CompareKind::Image && cmp.error.is_none() && !cmp.loading {
        image_compare_head(k, cmp)
    } else {
        crate::ui::dialog_head(k, t!("compare.title"), close)
    };

    let body = if cmp.loading {
        col()
            .key("compare-loading")
            .w_full()
            .grow(1.0)
            .center()
            .gap(10.0)
            .child(Spinner::new().size(20.0).color(k.c.text_base).build(k))
            .child(text(t!("common.loading")).font(k.ty.text_small).color(k.c.text_muted))
    } else if let Some(err) = &cmp.error {
        col()
            .key("compare-error")
            .w_full()
            .grow(1.0)
            .center()
            .child(
                crate::ui::opt_card(k, "compare-error-card")
                    .max_w(480.0)
                    .padding(18.0)
                    .child(text(err.clone()).font(k.ty.text_small).color(k.c.text_base).wrap().align(Align::Center).w_full().min_w(0.0)),
            )
    } else {
        match cmp.kind {
            CompareKind::Image => match cmp.image_mode {
                ImageCompareMode::SideBySide => row()
                    .key("compare-sbs")
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .gap(12.0)
                    .child(image_side_card(k, "compare-side-before", ("compare-before-pill", crate::ui::Tone::Grey, t!("compare.before")), &cmp.left, cmp, [sbs_stage_w, sbs_stage_h]))
                    .child(image_side_card(k, "compare-side-after", ("compare-after-pill", crate::ui::Tone::Blue, t!("compare.after")), &cmp.right, cmp, [sbs_stage_w, sbs_stage_h])),
                ImageCompareMode::Swipe => image_swipe_body(k, cmp, swipe_stage_w, swipe_stage_h),
            },
            CompareKind::Text => text_compare_body(s, k, cmp),
        }
    };

    let content = col()
        .key("compare-body")
        .w_full()
        .h(content_h)
        .px(20.0)
        .pt(6.0)
        .pb(14.0)
        .child(body);

    let hint = if !cmp.loading && cmp.error.is_none() {
        match cmp.kind {
            CompareKind::Image if cmp.image_mode == ImageCompareMode::Swipe => t!("compare.swipe_hint"),
            CompareKind::Text => t!("compare.diff_copy_hint"),
            CompareKind::Image => "",
        }
    } else {
        ""
    };
    let lead = if hint.is_empty() {
        el()
    } else {
        text(hint).font(k.ty.text_xsmall).color(k.c.text_muted).truncate().min_w(0.0)
    };
    let close_btn = Button::new(t!("common.close"))
        .variant(ButtonVariant::Neutral)
        .on_press(close)
        .build(k)
        .cursor(Cursor::Pointer)
        .key("compare-close");
    let foot = crate::ui::dialog_foot(lead, vec![close_btn], k);
    crate::ui::page_dialog(k, "compare", t!("compare.title"), modal_max_w, head, content, foot, close, layer);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn entry(name: &str, is_dir: bool) -> Entry {
        Entry {
            id: name.to_string(),
            name: name.to_string(),
            is_dir,
            size: Some(128),
            modified: None,
            target: None,
            mime: None,
            md5: None,
            starred: false,
            drive_origin: None,
        }
    }

    fn no_drive(_: &str) -> Result<Arc<openexplorer_gdrive::Drive>, String> {
        Err("unexpected drive access".into())
    }

    /// Valid 1x1 RGBA PNG (transparent pixel) for ImageCache decode tests.
    const ONE_BY_ONE_PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
        0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
        0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
        0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
        0x42, 0x60, 0x82,
    ];

    fn png_head(w: u32, h: u32) -> Vec<u8> {
        let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        b.extend(w.to_be_bytes());
        b.extend(h.to_be_bytes());
        b.extend([8, 6, 0, 0, 0]);
        b
    }

    #[test]
    fn classification_accepts_matching_images_and_text_and_excludes_docs_and_binaries() {
        assert_eq!(classify_names_and_mimes("a.png", None, "b.jpg", None), Some(CompareKind::Image));
        assert_eq!(classify_names_and_mimes("a.WEBP", None, "b.svg", None), Some(CompareKind::Image));
        assert_eq!(classify_names_and_mimes("a.rs", None, "b.txt", None), Some(CompareKind::Text));
        assert_eq!(classify_names_and_mimes("README.md", None, "data.csv", None), Some(CompareKind::Text));
        assert_eq!(classify_names_and_mimes("Makefile", None, ".gitignore", None), Some(CompareKind::Text));

        assert_eq!(classify_names_and_mimes("a.png", None, "b.txt", None), None);
        assert_eq!(classify_names_and_mimes("a.pdf", None, "b.pdf", None), None);
        assert_eq!(classify_names_and_mimes("a.zip", None, "b.zip", None), None);
        assert_eq!(classify_names_and_mimes("a.docx", None, "b.docx", None), None);
        assert_eq!(classify_names_and_mimes("a.pages", None, "b.pages", None), None);
        assert_eq!(classify_names_and_mimes("a.mp4", None, "b.mp4", None), None);
        assert_eq!(classify_names_and_mimes("a.mp3", None, "b.mp3", None), None);
        assert_eq!(classify_names_and_mimes("a.cr2", None, "b.cr2", None), None);
        assert_eq!(classify_names_and_mimes("a.bin", None, "b.bin", None), None);
        assert_eq!(
            classify_names_and_mimes("Doc", Some("application/vnd.google-apps.document"), "notes.txt", None),
            None
        );
        assert_eq!(
            classify_names_and_mimes(
                "Sheet1",
                Some("application/vnd.google-apps.spreadsheet"),
                "Sheet2",
                Some("application/vnd.google-apps.spreadsheet")
            ),
            None
        );
        assert_eq!(
            classify_names_and_mimes("blob", Some("application/octet-stream"), "blob2", None),
            None
        );
    }

    #[test]
    fn resolve_panes_handles_same_pane_and_dual_pane_and_rejects_invalid() {
        let mut p0 = Pane::new(Location::Local(PathBuf::from("left")));
        p0.set_entries(Ok(vec![entry("a.png", false), entry("b.jpg", false), entry("dir", true), entry("notes.txt", false)]));
        let mut p1 = Pane::new(Location::Local(PathBuf::from("right")));
        p1.set_entries(Ok(vec![entry("c.webp", false), entry("other.rs", false)]));
        let mut panes = [p0, p1];

        // 2 selected in active pane
        panes[0].selected = ["a.png".into(), "b.jpg".into()].into();
        let pair = resolve_panes(&panes, PaneLayout::Two, 0).unwrap();
        assert_eq!(pair.kind, CompareKind::Image);
        assert_eq!(pair.left.name, "a.png");
        assert_eq!(pair.right.name, "b.jpg");

        // 3 selected in active pane is rejected
        panes[0].selected = ["a.png".into(), "b.jpg".into(), "notes.txt".into()].into();
        assert_eq!(resolve_panes(&panes, PaneLayout::Two, 0).unwrap_err(), t!("compare.need_two_files"));

        // 1 selected in p0, cursor fallback in p1 (when p1.selected is empty), active = 1 still keeps left=p0, right=p1
        panes[0].selected = ["a.png".into()].into();
        panes[1].selected.clear();
        panes[1].cursor = Some("c.webp".into());
        let pair = resolve_panes(&panes, PaneLayout::Two, 1).unwrap();
        assert_eq!(pair.kind, CompareKind::Image);
        assert_eq!(pair.left.name, "a.png");
        assert_eq!(pair.right.name, "c.webp");

        // Single-pane layout cannot reach partner pane
        assert!(resolve_panes(&panes, PaneLayout::One, 0).is_err());

        // Directory rejected
        panes[0].selected = ["a.png".into(), "dir".into()].into();
        assert!(resolve_panes(&panes, PaneLayout::Two, 0).is_err());

        // Mismatched kinds across panes rejected
        panes[0].selected = ["a.png".into()].into();
        panes[1].cursor = Some("other.rs".into());
        assert!(resolve_panes(&panes, PaneLayout::Two, 0).is_err());

        // Google Doc rejected
        let mut doc = entry("My Doc", false);
        doc.mime = Some("application/vnd.google-apps.document".into());
        panes[0].set_entries(Ok(vec![doc, entry("notes.txt", false)]));
        panes[0].selected = ["My Doc".into(), "notes.txt".into()].into();
        assert!(resolve_panes(&panes, PaneLayout::Two, 0).is_err());

        // Computer / Mock / Drive Trash rejected
        let mut p1_copy = Pane::new(Location::Local(PathBuf::from("right")));
        p1_copy.set_entries(Ok(vec![entry("c.webp", false), entry("other.rs", false)]));
        p1_copy.cursor = Some("other.rs".into());

        let mut comp = Pane::new(Location::Computer);
        comp.set_entries(Ok(vec![entry("a.txt", false), entry("b.txt", false)]));
        comp.selected = ["a.txt".into(), "b.txt".into()].into();
        let comp_panes = [comp, p1_copy];
        assert!(resolve_panes(&comp_panes, PaneLayout::Two, 0).is_err());

        let mut p1_copy = Pane::new(Location::Local(PathBuf::from("right")));
        p1_copy.set_entries(Ok(vec![entry("c.webp", false), entry("other.rs", false)]));
        let mut mock = Pane::new(Location::Mock(Vec::new()));
        mock.set_entries(Ok(vec![entry("a.txt", false), entry("b.txt", false)]));
        mock.selected = ["a.txt".into(), "b.txt".into()].into();
        assert!(resolve_panes(&[mock, p1_copy], PaneLayout::Two, 0).is_err());

        let mut p1_copy = Pane::new(Location::Local(PathBuf::from("right")));
        p1_copy.set_entries(Ok(vec![entry("c.webp", false), entry("other.rs", false)]));
        let mut trash = Pane::new(Location::drive("u@example.com", Space::Trash));
        trash.set_entries(Ok(vec![entry("a.txt", false), entry("b.txt", false)]));
        trash.selected = ["a.txt".into(), "b.txt".into()].into();
        assert!(resolve_panes(&[trash, p1_copy], PaneLayout::Two, 0).is_err());

        // 4-pane layout partners 2 <-> 3
        let [p0, p1] = panes;
        let mut p2 = Pane::new(Location::Local(PathBuf::from("bl")));
        p2.set_entries(Ok(vec![entry("l.txt", false)]));
        p2.cursor = Some("l.txt".into());
        let mut p3 = Pane::new(Location::Local(PathBuf::from("br")));
        p3.set_entries(Ok(vec![entry("r.rs", false)]));
        p3.cursor = Some("r.rs".into());
        let pair = resolve_panes(&[p0, p1, p2, p3], PaneLayout::Four, 3).unwrap();
        assert_eq!(pair.kind, CompareKind::Text);
        assert_eq!(pair.left.name, "l.txt");
        assert_eq!(pair.right.name, "r.rs");
    }

    #[test]
    fn size_caps_and_fetching_enforce_text_4mib_and_image_64mib_limits() {
        let dir = std::env::temp_dir().join(format!("oe-compare-cap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let small_txt = dir.join("small.txt");
        std::fs::write(&small_txt, b"hello\n").unwrap();
        let big_txt = dir.join("big.txt");
        std::fs::write(&big_txt, vec![b'a'; MAX_COMPARE_TEXT_BYTES as usize + 1]).unwrap();

        let got = fetch_ref_bytes(&CompareRef::Local(small_txt), "small.txt", CompareKind::Text, &|| true, &no_drive, None).unwrap();
        assert_eq!(&*got, b"hello\n");

        let err = fetch_ref_bytes(&CompareRef::Local(big_txt), "big.txt", CompareKind::Text, &|| true, &no_drive, None).unwrap_err();
        assert_eq!(err, too_large("big.txt", MAX_COMPARE_TEXT_BYTES));

        let mock_big_img = CompareRef::Mock {
            bytes: Arc::from(vec![0u8; MAX_COMPARE_IMAGE_BYTES as usize + 1]),
        };
        let err = fetch_ref_bytes(&mock_big_img, "huge.png", CompareKind::Image, &|| true, &no_drive, None).unwrap_err();
        assert_eq!(err, too_large("huge.png", MAX_COMPARE_IMAGE_BYTES));

        let cancelled = AtomicBool::new(false);
        let small_mock = CompareRef::Mock { bytes: Arc::from(b"ok".as_slice()) };
        let err = fetch_ref_bytes(&small_mock, "ok.txt", CompareKind::Text, &|| cancelled.load(Ordering::Relaxed), &no_drive, None).unwrap_err();
        assert!(err.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn text_decoding_handles_utf8_utf16_win1252_and_rejects_binary_nul() {
        assert_eq!(decode_text("olá\n".as_bytes()).as_deref(), Ok("olá\n"));
        assert_eq!(decode_text(b"\xEF\xBB\xBFol\xC3\xA1").as_deref(), Ok("olá"));
        let utf16le: Vec<u8> = [0xFF, 0xFE].into_iter().chain("ação".encode_utf16().flat_map(u16::to_le_bytes)).collect();
        assert_eq!(decode_text(&utf16le).as_deref(), Ok("ação"));
        let utf16be: Vec<u8> = [0xFE, 0xFF].into_iter().chain("ação".encode_utf16().flat_map(u16::to_be_bytes)).collect();
        assert_eq!(decode_text(&utf16be).as_deref(), Ok("ação"));
        assert_eq!(decode_text(b"a\xe7\xe3o").as_deref(), Ok("ação"));

        assert_eq!(decode_text(b"abc\0def").unwrap_err(), t!("compare.binary_file"));
    }

    #[test]
    fn text_diff_uses_file_diff_counts_identical_state_and_mode_switch() {
        let left = CompareSide::new("a.txt".into(), "left".into(), Some(10), CompareRef::Mock { bytes: Arc::from(b"one\ntwo\nthree\n".as_slice()) });
        let right = CompareSide::new("a.txt".into(), "right".into(), Some(12), CompareRef::Mock { bytes: Arc::from(b"one\nTWO\nthree\nfour\n".as_slice()) });
        let loaded = load_compare_pair(CompareKind::Text, &left, &right, &|| true, &no_drive, None).unwrap();

        let mut modal = CompareModal::new(1, ComparePair { kind: CompareKind::Text, left, right });
        modal.apply_loaded(Ok(loaded), None);
        assert!(modal.settled());
        assert_eq!(modal.added, 2);
        assert_eq!(modal.removed, 1);
        assert!(!modal.is_identical_text());
        assert_eq!(modal.diff_state.as_ref().unwrap().mode(), DiffMode::Unified);

        modal.toggle_mode();
        assert_eq!(modal.text_mode, TextDiffMode::Split);
        assert_eq!(modal.diff_state.as_ref().unwrap().mode(), DiffMode::Split);

        // Identical files
        let same_l = CompareSide::new("same.txt".into(), String::new(), Some(5), CompareRef::Mock { bytes: Arc::from(b"hello".as_slice()) });
        let same_r = CompareSide::new("same.txt".into(), String::new(), Some(5), CompareRef::Mock { bytes: Arc::from(b"hello".as_slice()) });
        let loaded = load_compare_pair(CompareKind::Text, &same_l, &same_r, &|| true, &no_drive, None).unwrap();
        let mut same_modal = CompareModal::new(2, ComparePair { kind: CompareKind::Text, left: same_l, right: same_r });
        same_modal.apply_loaded(Ok(loaded), None);
        assert!(same_modal.is_identical_text());
        assert_eq!(same_modal.added, 0);
        assert_eq!(same_modal.removed, 0);

        // Binary payload rejected during load_compare_pair
        let bin_l = CompareSide::new("a.txt".into(), String::new(), Some(4), CompareRef::Mock { bytes: Arc::from(b"a\0b\0".as_slice()) });
        let bin_r = CompareSide::new("b.txt".into(), String::new(), Some(4), CompareRef::Mock { bytes: Arc::from(b"abcd".as_slice()) });
        let err = load_compare_pair(CompareKind::Text, &bin_l, &bin_r, &|| true, &no_drive, None).unwrap_err();
        assert_eq!(err, t!("compare.binary_file"));
    }

    #[test]
    fn image_decode_scales_over_8192_and_clamps_swipe_split() {
        let cache = ImageCache::new(Arc::new(|| {}));

        let (_, scaled_big) = decode_image_bytes(&cache, Arc::from(png_head(9000, 6000)));
        assert!(scaled_big);
        let (_, scaled_normal) = decode_image_bytes(&cache, Arc::from(png_head(4000, 3000)));
        assert!(!scaled_normal);

        let (tiff_img, scaled_tiff) = {
            let mut cur = std::io::Cursor::new(Vec::new());
            image::RgbImage::from_pixel(6, 4, image::Rgb([12, 34, 56])).write_to(&mut cur, image::ImageFormat::Tiff).unwrap();
            decode_image_bytes(&cache, Arc::from(cur.into_inner()))
        };
        assert!(!scaled_tiff);
        assert!(tiff_img.wait().is_ok());
        assert_eq!(tiff_img.intrinsic_size(), Some([6.0, 4.0]));

        let left = CompareSide::new("l.png".into(), String::new(), Some(ONE_BY_ONE_PNG.len() as u64), CompareRef::Mock { bytes: Arc::from(ONE_BY_ONE_PNG) });
        let right = CompareSide::new("r.png".into(), String::new(), Some(ONE_BY_ONE_PNG.len() as u64), CompareRef::Mock { bytes: Arc::from(ONE_BY_ONE_PNG) });
        let mut modal = CompareModal::new(3, ComparePair { kind: CompareKind::Image, left, right });
        modal.apply_images(&cache, Arc::from(ONE_BY_ONE_PNG), Arc::from(ONE_BY_ONE_PNG));
        // Images this small may be ready already, leaving nothing for the next tick to change.
        let pending = modal.loading || modal.left.dimensions.is_none() || modal.right.dimensions.is_none();

        let start = std::time::Instant::now();
        while !modal.left.image.as_ref().unwrap().is_ready() || !modal.right.image.as_ref().unwrap().is_ready() {
            let _ = modal.left.image.as_ref().unwrap().wait();
            let _ = modal.right.image.as_ref().unwrap().wait();
            assert!(start.elapsed() < std::time::Duration::from_secs(5), "image decode timed out");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(modal.tick(), pending);
        assert!(modal.settled());
        assert_eq!(modal.left.dimensions, Some([1, 1]));
        assert_eq!(modal.right.dimensions, Some([1, 1]));
        assert!(modal.left.dimensions_summary().is_some());

        // Swipe split clamping & steps
        assert_eq!(modal.swipe_split, 0.5);
        modal.set_split(-0.4);
        assert_eq!(modal.swipe_split, 0.0);
        modal.set_split(1.7);
        assert_eq!(modal.swipe_split, 1.0);
        modal.set_split(f32::NAN);
        assert_eq!(modal.swipe_split, 1.0);
        modal.step_swipe(-SWIPE_STEP);
        assert!((modal.swipe_split - 0.95).abs() < 1e-6);
        modal.step_swipe(-SWIPE_FINE_STEP);
        assert!((modal.swipe_split - 0.94).abs() < 1e-6);

        modal.toggle_mode();
        assert_eq!(modal.image_mode, ImageCompareMode::Swipe);
        modal.toggle_mode();
        assert_eq!(modal.image_mode, ImageCompareMode::SideBySide);
    }

    #[test]
    fn conflict_helper_checks_dirs_refs_and_file_types() {
        let mut src = FileInfo {
            name: "photo.png".into(),
            place: "src".into(),
            is_dir: false,
            size: Some(10),
            modified: None,
            kind: Kind::Image,
        };
        let dst = FileInfo {
            name: "photo.png".into(),
            place: "dst".into(),
            is_dir: false,
            size: Some(12),
            modified: None,
            kind: Kind::Image,
        };
        let r_l = CompareRef::Mock { bytes: Arc::from(ONE_BY_ONE_PNG) };
        let r_r = CompareRef::Mock { bytes: Arc::from(ONE_BY_ONE_PNG) };
        assert_eq!(can_compare_conflict(&src, &dst, Some(&r_l), Some(&r_r)), Some(CompareKind::Image));
        assert_eq!(can_compare_conflict(&src, &dst, None, Some(&r_r)), None);

        src.is_dir = true;
        assert_eq!(can_compare_conflict(&src, &dst, Some(&r_l), Some(&r_r)), None);

        src.is_dir = false;
        let gdoc_ref = CompareRef::Drive {
            email: "a@b.com".into(),
            file: openexplorer_gdrive::DriveFile {
                id: "1".into(),
                name: "photo.png".into(),
                is_dir: false,
                size: None,
                modified: None,
                mime: "application/vnd.google-apps.document".into(),
                target: None,
                starred: false,
                md5: None,
                drive_id: None,
                owned_by_me: None,
            },
        };
        assert_eq!(can_compare_conflict(&src, &dst, Some(&gdoc_ref), Some(&r_r)), None);
    }

    #[test]
    fn image_compare_zoom_wheel_magnify_drag_and_escape_fit() {
        let mut png_bytes = Vec::new();
        image::RgbaImage::from_pixel(1200, 800, image::Rgba([40, 120, 220, 255]))
            .write_to(&mut std::io::Cursor::new(&mut png_bytes), image::ImageFormat::Png)
            .unwrap();
        let bytes: Arc<[u8]> = Arc::from(png_bytes);
        let cache = ImageCache::new(Arc::new(|| {}));

        let left = CompareSide::new("l.png".into(), String::new(), Some(bytes.len() as u64), CompareRef::Mock { bytes: Arc::clone(&bytes) });
        let right = CompareSide::new("r.png".into(), String::new(), Some(bytes.len() as u64), CompareRef::Mock { bytes: Arc::clone(&bytes) });
        let mut modal = CompareModal::new(7, ComparePair { kind: CompareKind::Image, left, right });
        modal.apply_images(&cache, Arc::clone(&bytes), bytes);
        let _ = modal.left.image.as_ref().unwrap().wait();
        let _ = modal.right.image.as_ref().unwrap().wait();
        modal.tick();

        let mut st = crate::init();
        st.settings.animations = false;
        st.compare = Some(modal);

        let mut rt = rune::Runtime::new(st, crate::ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
        rt.frame(0.0);
        assert!(rt.presented("compare-zoom-reset").is_none(), "zoom reset pill hidden at fit");

        let stage = rt
            .elements()
            .into_iter()
            .find(|e| !e.exiting && e.key.as_deref() == Some("compare-side-before-stage"))
            .expect("left compare stage present")
            .target;
        let cx = stage[0] + stage[2] / 2.0;
        let cy = stage[1] + stage[3] / 2.0;

        // 1. Notched mouse wheel zooms in and surfaces the zoom reset pill.
        rt.wheel_event(
            rune::WheelEvent::new(0.0, 120.0)
                .at(cx, cy)
                .notch(true)
                .precise(false)
                .ticks(Some(2.0)),
        );
        rt.frame(1.0 / 60.0);
        rt.update(|s, _| {
            let cmp = s.compare.as_ref().unwrap();
            assert!(cmp.image_zoom.is_zoomed());
            assert_eq!(cmp.image_zoom.last_wheel_kind, crate::compare_zoom::WheelInputKind::MouseWheel);
        });
        assert!(rt.presented("compare-zoom-reset").is_some(), "zoom reset pill appears when zoomed");

        // 2. Precise trackpad scroll pans without resetting zoom.
        let before_pan = rt.state.compare.as_ref().unwrap().image_zoom.zoom.offset();
        let before_scale = rt.state.compare.as_ref().unwrap().image_zoom.zoom.scale();
        rt.wheel_event(
            rune::WheelEvent::new(24.0, -16.0)
                .at(cx, cy)
                .precise(true)
                .notch(false),
        );
        rt.frame(2.0 / 60.0);
        rt.update(|s, _| {
            let cmp = s.compare.as_ref().unwrap();
            assert_eq!(cmp.image_zoom.last_wheel_kind, crate::compare_zoom::WheelInputKind::Trackpad);
            assert!((cmp.image_zoom.zoom.scale() - before_scale).abs() < 1e-5);
            assert_ne!(cmp.image_zoom.zoom.offset(), before_pan);
        });

        // 3. Drag on left stage pans both sides synchronously via shared pan_live.
        let pan_before_drag = rt.state.compare.as_ref().unwrap().image_zoom.zoom.offset();
        rt.pointer_down(cx, cy);
        rt.pointer_move(cx - 30.0, cy + 20.0);
        rt.pointer_up(cx - 30.0, cy + 20.0);
        rt.frame(3.0 / 60.0);
        assert_ne!(rt.state.compare.as_ref().unwrap().image_zoom.zoom.offset(), pan_before_drag);

        // 4. First Escape fits zoom; second Escape closes the Compare modal.
        rt.update(|s, tx| {
            assert!(key(s, &KeyEvent { key: Key::Escape, mods: rune::Mods::default() }, tx));
            assert!(s.compare.is_some());
            assert!(!s.compare.as_ref().unwrap().image_zoom.is_zoomed());
            assert!(key(s, &KeyEvent { key: Key::Escape, mods: rune::Mods::default() }, tx));
            assert!(s.compare.is_none());
        });
    }
}
