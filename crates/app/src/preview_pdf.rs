//! The quick look at a PDF (see [`crate::preview`]): Space on a PDF shows its pages one under
//! the other, white on the window's scrim, a scroll bar beside them and the zoom bar under them.
//!
//! The file is read whole (at most [`crate::preview::CAP`]) wherever it is. A thread of its own
//! then opens it with hayro (in Rust, on every platform), says how many pages it has and how
//! large each is, and draws pages as the window asks: the pages in view and one either side, at
//! the window's pixels for the zoom shown. The window asks again as the view scrolls or zooms,
//! and the thread drops what an older ask still had left. A page drawn at another zoom shows
//! stretched until it's drawn again; pages far from the view let their pictures go. The thread
//! ends once the preview closes or steps to another file.
//!
//! 100% is a page's real size (a PDF point is 1/72 inch, a window point 1/96). A PDF opens with
//! its widest page [`OPEN_W`] points wide, less in a narrower window; the header's button fits
//! it to the room between the arrows instead, until − or + picks a size.

use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::ops::Range;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use fontique::{Collection, CollectionOptions, FontInfo, FontStyle, Script};
use hayro::hayro_interpret::font::{FontData, FontQuery, Glyph, GlyphRun};
use hayro::hayro_interpret::hayro_cmap::{BfString, CidFamily};
use hayro::hayro_interpret::util::TransformExt;
use hayro::hayro_interpret::{
    BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, ImageDrawProps, InterpreterCache,
    InterpreterSettings, interpret_page,
};
use hayro::hayro_syntax::{DecryptionError, LoadPdfError, Pdf};
use hayro::kurbo::{BezPath, Point, Rect};
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::vello_cpu::peniko::ImageAlphaType;
use hayro::{PixmapSettings, RenderCache, RenderSettings};
use openexplorer_i18n::{t, tr};
use read_fonts::{FontRef, TableProvider};
use rune::{Color, El, GrowthSpec, ImageCache, LiveText, Pixels, ScrollPos, col, el, row, text};
use rune_kit::{Kit, Spinner};

use crate::model::{Entry, Kind};
use crate::preview_text::LEVELS;
use crate::scrollbars::GUTTER;
use crate::{Msg, State, ui};

/// Window points to a PDF point at 100%.
const PT: f32 = 96.0 / 72.0;
/// The widest page's width as a PDF opens, in window points (the mockup's, 91% for A4).
const OPEN_W: f32 = 720.0;
/// Between pages.
const GAP: f32 = 12.0;
/// From the pages to their scroll bar.
const BAR_GAP: f32 = 4.0;
/// Room left of the pages for their shadow.
const SHADOW: f32 = 8.0;
/// From the window's sides to what shows: past the arrows' chips, as the text's sheet.
const SIDE: f32 = 44.0;
/// From the window's top to the pages (under the header), and from its bottom (over the zoom bar).
const TOP: f32 = 56.0;
/// Rune draws no picture wider or taller than this: a page is drawn at most this large, and
/// shows stretched past it.
const MAX_SIDE: f32 = 8192.0;
/// The most pixels a page is drawn with (16 Mi): past it, it's drawn smaller and shows
/// stretched, a little softer. Paging through a US Letter manual at 300% on a screen at 200%
/// (31 million pixels a page) took 1036 MB without it, 578 MB with it. 16 Mi still draws an A4
/// or Letter page sharp up to 200% on such a screen, and at every zoom on a screen at 100%.
const MAX_PIXELS: f32 = 16.0 * 1024.0 * 1024.0;

thread_local! {
    /// The window's size in points and its scale, as the preview last showed in it.
    static VIEW: Cell<([f32; 2], f32)> = const { Cell::new(([1280.0, 800.0], 1.0)) };
    /// How far down PDF number `seq` is scrolled: (seq, offset).
    static SCROLLED: Cell<(u64, f32)> = const { Cell::new((0, 0.0)) };
    /// A scene's sideways scroll, taken once the pages are laid out.
    static SIDEWAYS: Cell<Option<f32>> = const { Cell::new(None) };
}

/// For a scene: the next PDF shown scrolls `x` points sideways once its pages are laid out.
pub fn scroll_sideways_once(x: f32) {
    SIDEWAYS.with(|s| s.set(Some(x)));
}

/// Whether Space previews `e` as a PDF. Google's own documents aren't files to read.
pub fn is_pdf(e: &Entry) -> bool {
    e.kind() == Kind::Pdf && !e.mime.as_deref().is_some_and(|m| m.starts_with("application/vnd.google-apps."))
}

/// How large the pages show.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Zoom {
    /// The widest page [`OPEN_W`] points wide, or as wide as the window has room for.
    Open,
    /// The widest page as wide as the room between the arrows.
    Width,
    /// This percent of the real size.
    Percent(u32),
}

/// Exported PDF page dimensions and straight RGBA8 bytes `(width, height, rgba)`.
pub type ExportRgba = (u32, u32, Arc<[u8]>);

/// Maximum total extracted text + glyph index memory stored per PDF for in-preview search (16 MiB).
const MAX_TEXT_BYTES: usize = 16 << 20;

/// Extracted text and per-glyph page-space bounds for a single PDF page.
pub struct PdfPageText {
    pub text: String,
    pub glyphs: Vec<PdfGlyph>,
}

impl PdfPageText {
    /// Approximate retained heap footprint counting both UTF-8 text and `PdfGlyph` entries.
    pub(crate) fn mem_bytes(&self) -> usize {
        self.text
            .len()
            .saturating_add(self.glyphs.len().saturating_mul(std::mem::size_of::<PdfGlyph>()))
    }
}

/// UTF-8 byte span inside [`PdfPageText::text`] mapped to `[x, y, w, h]` in PDF render points.
#[derive(Clone, Copy, Debug)]
pub struct PdfGlyph {
    pub start: u32,
    pub end: u32,
    pub rect: [f32; 4],
}

/// Extracted text index across every page of an opened PDF.
pub struct PdfTextIndex {
    pub pages: Vec<PdfPageText>,
    pub total_bytes: usize,
    /// Number of leading pages extracted before stopping (equals `pages.len()` when complete).
    pub indexed_pages: usize,
    /// Whether extraction stopped early due to the memory cap (mid-page or before the last page).
    pub truncated: bool,
}

/// One highlight rectangle to paint over a PDF page in PDF render points.
#[derive(Clone, Copy, Debug)]
pub struct PdfHighlight {
    pub rect: [f32; 4],
    pub active: bool,
    pub key_active: bool,
}

/// What the window asks the PDF worker thread for: viewing pages at `scale` pixels a PDF point,
/// exporting one full-resolution page at `2.0 * PT` (capped via [`capped`]), or extracting text
/// incrementally for in-preview search.
pub enum Ask {
    View { scale: f32, pages: Vec<usize> },
    Export {
        page: usize,
        reply: Sender<Result<ExportRgba, String>>,
    },
    ExtractText,
}

/// What the thread brings.
pub enum Got {
    /// The PDF opened: each page's width and height in PDF points. Or why it didn't.
    Opened(Result<Vec<[f32; 2]>, String>),
    /// Page `page` drawn for an ask at `scale`: straight RGBA, `w` × `h`. None (0 × 0) when it
    /// couldn't be drawn.
    Page { page: usize, scale: f32, w: u32, h: u32, rgba: Arc<[u8]> },
    /// Extracted text index for all pages, once the incremental pass completes.
    TextIndex(Arc<PdfTextIndex>),
}

/// A page's picture and the scale of the ask it was drawn for.
struct Shot {
    pixels: Pixels,
    scale: f32,
    /// Its size in pixels, which `pixels` takes once Rune has made it ready to draw.
    size: (u32, u32),
    /// It couldn't be drawn: it stays white.
    failed: bool,
}

/// A PDF in the preview.
pub struct Doc {
    seq: u64,
    /// Raw PDF bytes retained without copying for native printing.
    raw_bytes: Arc<Vec<u8>>,
    /// To the thread; dropping it ends the thread.
    ask: Sender<Ask>,
    /// Each page's width and height in PDF points; empty until it opened.
    sizes: Vec<[f32; 2]>,
    /// The widest page's width, in PDF points.
    widest: f32,
    shots: Vec<Option<Shot>>,
    /// The pages in view, once the window laid them out.
    visible: Option<Range<usize>>,
    /// The last ask sent, while it may still be drawing.
    asked: Option<(f32, Vec<usize>)>,
    /// "Page 3 of 12", following the scroll.
    page_words: LiveText,
    /// The page most in view, as the window last laid the pages out.
    at: usize,
    /// Each page's top in the window and its height, as the window last laid it out: Rune
    /// places a page it hasn't laid out yet by a guess at its height, so only its layout says
    /// where the pages are.
    placed: Vec<Option<[f32; 2]>>,
    /// The view's top in the window and its height, as last laid out.
    view: [f32; 2],
    /// While the scroll should follow the last zoom: the zoom (as a factor) before it, the page
    /// then at the view's top, and how far down that page the view started (0 to 1).
    anchor: Option<(f32, usize, f32)>,
    /// Extracted searchable text across all pages, fetched lazily on first FindBar open.
    text_index: Option<Arc<PdfTextIndex>>,
    /// Whether `Ask::ExtractText` has already been sent for this PDF.
    text_requested: bool,
}

/// Starts PDF `seq` from its bytes: a thread opens it and draws its pages from then on, its
/// answers coming as [`Msg::PreviewPdf`].
pub fn open(s: &State, seq: u64, bytes: Vec<u8>) -> Doc {
    let raw_bytes = Arc::new(bytes);
    let worker_bytes = Arc::clone(&raw_bytes);
    let (ask, asks) = channel();
    crate::background(s, move |emit| serve(worker_bytes, seq, asks, emit));
    Doc {
        seq,
        raw_bytes,
        ask,
        sizes: Vec::new(),
        widest: 0.0,
        shots: Vec::new(),
        visible: None,
        asked: None,
        page_words: LiveText::new(""),
        at: 0,
        placed: Vec::new(),
        view: [0.0; 2],
        anchor: None,
        text_index: None,
        text_requested: false,
    }
}

/// The thread of one PDF: opens it, then draws what the newest ask wants, one page at a time,
/// until the window lets go of its end of the channel.
fn serve(bytes: Arc<Vec<u8>>, seq: u64, asks: Receiver<Ask>, emit: &dyn Fn(Msg)) {
    let doing = t!("preview.read_the_file");
    let send = |got| emit(Msg::PreviewPdf { seq, got });
    let pdf = match crate::catch_panic(doing, || load(bytes)) {
        Ok(pdf) => pdf,
        Err(why) => return send(Got::Opened(Err(why))),
    };
    let sizes = crate::catch_panic(doing, || sizes(&pdf));
    let ok = sizes.is_ok();
    send(Got::Opened(sizes));
    if !ok {
        return;
    }
    let pages = pdf.pages();
    let settings = settings();
    let mut cache = RenderCache::new();
    let mut next_view: Option<(f32, Vec<usize>)> = None;
    let mut exports: VecDeque<(usize, Sender<Result<ExportRgba, String>>)> = VecDeque::new();
    let mut extract_state: Option<(usize, Vec<PdfPageText>, usize, bool, InterpreterCache<'_>)> = None;
    let push_ask = |ask: Ask,
                    view_slot: &mut Option<(f32, Vec<usize>)>,
                    exports: &mut VecDeque<_>,
                    extract: &mut Option<(usize, Vec<PdfPageText>, usize, bool, InterpreterCache<'_>)>| match ask {
        Ask::View { scale, pages } => *view_slot = Some((scale, pages)),
        Ask::Export { page, reply } => exports.push_back((page, reply)),
        Ask::ExtractText => {
            if extract.is_none() {
                *extract = Some((0, Vec::with_capacity(pages.len()), 0, false, InterpreterCache::new()));
            }
        }
    };
    loop {
        if exports.is_empty() && next_view.is_none() && extract_state.is_none() {
            match asks.recv() {
                Ok(ask) => push_ask(ask, &mut next_view, &mut exports, &mut extract_state),
                Err(_) => return,
            }
        }
        loop {
            match asks.try_recv() {
                Ok(newer) => push_ask(newer, &mut next_view, &mut exports, &mut extract_state),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        while let Some((page_idx, reply)) = exports.pop_front() {
            let res = match pages.get(page_idx) {
                Some(page) => {
                    let scale = capped(page.render_dimensions().into(), 2.0 * PT);
                    match crate::catch_panic(doing, || Ok(draw(page, &cache, &settings, scale))) {
                        Ok((w, h, rgba)) if w > 0 && h > 0 => Ok((w, h, rgba)),
                        Ok(_) => Err(t!("preview.couldnt_read_this_pdf").to_string()),
                        Err(why) => {
                            cache = RenderCache::new();
                            Err(why)
                        }
                    }
                }
                None => Err(t!("preview.couldnt_read_this_pdf").to_string()),
            };
            let _ = reply.send(res);
        }
        if let Some((scale, view_pages)) = next_view.take() {
            for (pos, &i) in view_pages.iter().enumerate() {
                loop {
                    match asks.try_recv() {
                        Ok(newer) => push_ask(newer, &mut next_view, &mut exports, &mut extract_state),
                        Err(TryRecvError::Disconnected) => return,
                        Err(TryRecvError::Empty) => break,
                    }
                }
                if !exports.is_empty() || next_view.is_some() {
                    if !exports.is_empty() && next_view.is_none() {
                        next_view = Some((scale, view_pages[pos..].to_vec()));
                    }
                    break;
                }
                let Some(page) = pages.get(i) else { continue };
                let (w, h, rgba) = match crate::catch_panic(doing, || Ok(draw(page, &cache, &settings, scale))) {
                    Ok(drawn) => drawn,
                    Err(_) => {
                        // A panic may have left the cache half-filled.
                        cache = RenderCache::new();
                        (0, 0, Arc::from(Vec::new()))
                    }
                };
                send(Got::Page { page: i, scale, w, h, rgba });
            }
            continue;
        }
        // Extract one page per iteration so view/export asks always stay responsive.
        if let Some((next_idx, mut extracted, mut total_bytes, mut truncated, mut text_cache)) = extract_state.take() {
            if next_idx < pages.len() && total_bytes < MAX_TEXT_BYTES && !truncated {
                let (page_text, page_truncated) = match crate::catch_panic(doing, || {
                    Ok(extract_page_text(&pages[next_idx], &text_cache, &settings, MAX_TEXT_BYTES - total_bytes))
                }) {
                    Ok(res) => res,
                    Err(_) => {
                        // A panic may have poisoned the interpreter cache mutex.
                        text_cache = InterpreterCache::new();
                        (PdfPageText { text: String::new(), glyphs: Vec::new() }, false)
                    }
                };
                total_bytes = total_bytes.saturating_add(page_text.mem_bytes());
                truncated |= page_truncated;
                extracted.push(page_text);
                extract_state = Some((next_idx + 1, extracted, total_bytes, truncated, text_cache));
            } else {
                drop(text_cache);
                let truncated = truncated || next_idx < pages.len();
                let indexed_pages = extracted.len();
                while extracted.len() < pages.len() {
                    extracted.push(PdfPageText { text: String::new(), glyphs: Vec::new() });
                }
                send(Got::TextIndex(Arc::new(PdfTextIndex { pages: extracted, total_bytes, indexed_pages, truncated })));
            }
        }
    }
}

/// Minimal `hayro_interpret::Device` that records only positioned Unicode glyphs.
struct TextCollector {
    out: PdfPageText,
    page_w: f32,
    page_h: f32,
    max_bytes: usize,
    truncated: bool,
    prev: Option<(Point, Point, f64, f64, f64)>,
}

impl Device<'_> for TextCollector {
    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'_>, _: &DrawMode) {}
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<hayro::hayro_interpret::SoftMask<'_>>, _: BlendMode) {}
    fn draw_image(&mut self, _: hayro::hayro_interpret::Image<'_, '_>, _: ImageDrawProps<'_>) {}
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}

    fn draw_glyph_run(&mut self, glyph_run: &GlyphRun<'_, '_>, props: DrawProps<'_>, _: &DrawMode) {
        if self.out.mem_bytes() >= self.max_bytes {
            self.truncated = true;
            return;
        }
        for glyph in glyph_run.glyphs() {
            if self.out.mem_bytes() >= self.max_bytes {
                self.truncated = true;
                break;
            }
            let Some(uni) = glyph.as_unicode() else { continue };
            let mut piece = String::new();
            match uni {
                BfString::Char(c) if c != '\0' => piece.push(c),
                BfString::String(s) => {
                    for c in s.chars() {
                        if c != '\0' {
                            piece.push(c);
                        }
                    }
                }
                _ => continue,
            }
            if piece.is_empty() {
                continue;
            }
            let t = props.transform * glyph.transform();
            let [a, b, c, d, _, _] = t.as_coeffs();
            let em = (c.hypot(d) * 1000.0).max(4.0);
            let adv_len = a.hypot(b).max(1e-6);
            let (dir_x, dir_y) = (a / adv_len, b / adv_len);
            let local_x = match &**glyph {
                Glyph::Outline(o) => {
                    let path = o.outline();
                    let bb = hayro::kurbo::Shape::bounding_box(&path);
                    if bb.width() > 0.0 {
                        (bb.x0, bb.x1)
                    } else {
                        (0.0, 280.0)
                    }
                }
                Glyph::Type3(t3) => (0.0, t3.advance_width().unwrap_or(500.0) as f64),
            };
            let local_rect = Rect::new(local_x.0, -220.0, local_x.1.max(local_x.0 + 1.0), 850.0);
            let r = t.transform_rect_bbox(local_rect);
            let origin = t * Point::ZERO;
            let end_pt = t * Point::new(local_x.1.max(local_x.0), 0.0);
            if !(r.x0.is_finite()
                && r.y0.is_finite()
                && r.x1.is_finite()
                && r.y1.is_finite()
                && origin.x.is_finite()
                && origin.y.is_finite()
                && end_pt.x.is_finite()
                && end_pt.y.is_finite())
                || self.page_w < 0.0
                || self.page_h < 0.0
            {
                continue;
            }

            if let Some((prev_origin, prev_end, prev_dx, prev_dy, prev_em)) = self.prev {
                let ref_em = em.min(prev_em);
                let rel_x = origin.x - prev_origin.x;
                let rel_y = origin.y - prev_origin.y;
                let perp = (-prev_dy * rel_x + prev_dx * rel_y).abs();
                if perp > ref_em * 0.55 {
                    if !self.out.text.ends_with('\n') && self.out.mem_bytes() < self.max_bytes {
                        self.out.text.push('\n');
                    }
                } else {
                    let along = prev_dx * (origin.x - prev_end.x) + prev_dy * (origin.y - prev_end.y);
                    if along > ref_em * 0.18
                        && !self.out.text.ends_with(|ch: char| ch.is_whitespace())
                        && !piece.starts_with(|ch: char| ch.is_whitespace())
                        && self.out.mem_bytes() < self.max_bytes
                    {
                        self.out.text.push(' ');
                    }
                }
            }
            if self
                .out
                .mem_bytes()
                .saturating_add(piece.len())
                .saturating_add(std::mem::size_of::<PdfGlyph>())
                > self.max_bytes
            {
                self.truncated = true;
                break;
            }
            let start = self.out.text.len();
            self.out.text.push_str(&piece);
            let end = self.out.text.len();
            if let (Ok(s), Ok(e)) = (u32::try_from(start), u32::try_from(end)) {
                let x0 = (r.x0 as f32).clamp(0.0, self.page_w);
                let y0 = (r.y0 as f32).clamp(0.0, self.page_h);
                let x1 = (r.x1 as f32).clamp(x0, self.page_w);
                let y1 = (r.y1 as f32).clamp(y0, self.page_h);
                let rect = [x0, y0, (x1 - x0).max(1.0), (y1 - y0).max(1.0)];
                self.out.glyphs.push(PdfGlyph { start: s, end: e, rect });
            }
            self.prev = Some((origin, end_pt, dir_x, dir_y, em));
        }
    }
}

/// Extracts Unicode text and per-glyph PDF-point rectangles from `page`.
/// Returns `(page_text, truncated)` where `truncated` is `true` if `max_bytes` cut glyphs short.
fn extract_page_text<'a>(
    page: &'a hayro::hayro_syntax::page::Page<'a>,
    cache: &InterpreterCache<'a>,
    settings: &InterpreterSettings,
    max_bytes: usize,
) -> (PdfPageText, bool) {
    let (w, h) = page.render_dimensions();
    let transform = page.initial_transform(true).to_kurbo();
    let target = Rect::new(0.0, 0.0, w as f64, h as f64);
    let mut ctx = Context::new(transform, target, cache, page.xref(), settings.clone());
    let mut collector = TextCollector {
        out: PdfPageText { text: String::new(), glyphs: Vec::new() },
        page_w: w,
        page_h: h,
        max_bytes,
        truncated: false,
        prev: None,
    };
    interpret_page(page, &mut ctx, &mut collector);
    collector.out.text.shrink_to_fit();
    collector.out.glyphs.shrink_to_fit();
    (collector.out, collector.truncated)
}

#[cfg(test)]
fn extract_pages_capped(pdf: &Pdf, max_bytes: usize) -> PdfTextIndex {
    let pages = pdf.pages();
    let cache = InterpreterCache::new();
    let settings = settings();
    let mut extracted = Vec::with_capacity(pages.len());
    let mut total_bytes = 0usize;
    let mut truncated = false;
    let mut next_idx = 0usize;
    while next_idx < pages.len() && total_bytes < max_bytes && !truncated {
        let (pt, page_truncated) = extract_page_text(&pages[next_idx], &cache, &settings, max_bytes - total_bytes);
        total_bytes = total_bytes.saturating_add(pt.mem_bytes());
        truncated |= page_truncated;
        extracted.push(pt);
        next_idx += 1;
    }
    let truncated = truncated || next_idx < pages.len();
    let indexed_pages = extracted.len();
    while extracted.len() < pages.len() {
        extracted.push(PdfPageText { text: String::new(), glyphs: Vec::new() });
    }
    PdfTextIndex { pages: extracted, total_bytes, indexed_pages, truncated }
}

/// Converts a UTF-8 byte `range` inside `page.text` into merged same-line highlight rectangles
/// in PDF render points, clamped to `page_size`.
pub fn match_rects(page: &PdfPageText, range: Range<usize>, page_size: [f32; 2]) -> Vec<[f32; 4]> {
    let first = page.glyphs.partition_point(|g| (g.end as usize) <= range.start);
    let mut out: Vec<[f32; 4]> = Vec::new();
    for g in &page.glyphs[first..] {
        if (g.start as usize) >= range.end {
            break;
        }
        let r = g.rect;
        if let Some(last) = out.last_mut() {
            let cy_last = last[1] + last[3] * 0.5;
            let cy_cur = r[1] + r[3] * 0.5;
            if (cy_cur - cy_last).abs() <= last[3].min(r[3]) * 0.6 {
                let x0 = last[0].min(r[0]);
                let y0 = last[1].min(r[1]);
                let x1 = (last[0] + last[2]).max(r[0] + r[2]);
                let y1 = (last[1] + last[3]).max(r[1] + r[3]);
                *last = [x0, y0, x1 - x0, y1 - y0];
                continue;
            }
        }
        out.push(r);
    }
    for r in &mut out {
        let x0 = (r[0] - 1.0).clamp(0.0, page_size[0]);
        let y0 = (r[1] - 1.0).clamp(0.0, page_size[1]);
        let x1 = (r[0] + r[2] + 1.0).clamp(x0, page_size[0]);
        let y1 = (r[1] + r[3] + 1.0).clamp(y0, page_size[1]);
        *r = [x0, y0, (x1 - x0).max(1.0), (y1 - y0).max(1.0)];
    }
    out
}

/// How pages are drawn: hayro's own settings, with fonts for Chinese, Japanese and Korean text
/// in fonts the PDF doesn't embed ([`resolve_font`]).
fn settings() -> InterpreterSettings {
    InterpreterSettings { font_resolver: Arc::new(|query| Some(resolve_font(query, system_fonts))), ..InterpreterSettings::default() }
}

/// A font's data and the face's index in it, as hayro takes them.
type Face = (FontData, u32);

/// The system's fonts, and the font each script found among them (none when it has none).
struct SystemFonts {
    collection: Collection,
    /// By locale, bold, italic.
    found: HashMap<(&'static str, bool, bool), Option<Face>>,
}

impl SystemFonts {
    fn new(system: bool) -> Self {
        SystemFonts { collection: Collection::new(CollectionOptions { shared: false, system_fonts: system }), found: HashMap::new() }
    }
}

/// The system's fonts, gathered the first time a PDF asks for a Chinese, Japanese or Korean font
/// it doesn't embed, on the thread drawing it.
fn system_fonts() -> &'static Mutex<SystemFonts> {
    static FONTS: OnceLock<Mutex<SystemFonts>> = OnceLock::new();
    FONTS.get_or_init(|| Mutex::new(SystemFonts::new(true)))
}

/// The font for one a PDF uses but doesn't embed. One of the 14 standard fonts is hayro's own,
/// built in. A CID font of Chinese, Japanese or Korean characters is a font of the system's that
/// has them (from `fonts`, asked only then); anything else, or when the system has none, the
/// standard font closest to it, as hayro does: it has no such characters, and they stay blank.
///
/// Known limits:
/// - hayro asks for a standard font in place of a CID font whose name says sans, serif, mono,
///   Arial, Times, Courier, Helvetica or dingbats, and a CID font of the Adobe-Identity
///   collection names no script: that text stays blank.
/// - With a system font, a character code that maps to no Unicode character, or a character the
///   font lacks, draws whatever glyph its CID number names in that font (hayro's last resort),
///   where it drew nothing before.
fn resolve_font<'a>(query: &FontQuery, fonts: impl FnOnce() -> &'a Mutex<SystemFonts>) -> (FontData, u32) {
    match query {
        FontQuery::Standard(font) => font.get_font_data(),
        FontQuery::Fallback(query) => query
            .character_collection
            .as_ref()
            // A thread that panicked holding the fonts left them whole (an answer is kept only
            // once found), so they're taken back rather than given up for the session.
            .and_then(|c| system_font(&mut fonts().lock().unwrap_or_else(PoisonError::into_inner), &c.family, query.is_bold || query.font_weight >= 600, query.is_italic))
            .unwrap_or_else(|| query.pick_standard_font().get_font_data()),
    }
}

/// For a CID collection of Chinese, Japanese or Korean characters: the script and language to ask
/// the system's fallback for, and characters a font must have to be taken for it.
fn script_of(collection: &CidFamily) -> Option<([u8; 4], &'static str, &'static [char])> {
    match collection {
        CidFamily::AdobeJapan1 => Some((*b"Hani", "ja", &['一', 'あ', 'ア'])),
        CidFamily::AdobeGB1 => Some((*b"Hani", "zh-Hans", &['一', '国'])),
        CidFamily::AdobeCNS1 => Some((*b"Hani", "zh-Hant", &['一', '國'])),
        CidFamily::AdobeKorea1 => Some((*b"Hang", "ko", &['가', '한'])),
        CidFamily::AdobeIdentity | CidFamily::Custom { .. } => None,
    }
}

/// The system's font for the characters of `collection`, bold or italic when asked if there's
/// such a face: its file, shared rather than copied, and its index in it. Only a font that has
/// the script's characters ([`covers`]): a system's fallback can be a font without them, and
/// hayro would draw unrelated glyphs. Looked for once a script and style.
fn system_font(fonts: &mut SystemFonts, collection: &CidFamily, bold: bool, italic: bool) -> Option<(FontData, u32)> {
    let (script, locale, samples) = script_of(collection)?;
    if let Some(found) = fonts.found.get(&(locale, bold, italic)) {
        return found.clone();
    }
    let all = &mut fonts.collection;
    let families: Vec<_> = all.fallback_families((Script::from_bytes(script), locale)).collect();
    let weight = if bold { 700.0 } else { 400.0 };
    let found = families.into_iter().find_map(|id| {
        let offered = all.family(id)?;
        // The family without " UI" first, when the system has one.
        let plain = document_family(offered.name()).and_then(|name| all.family_by_name(name));
        plain.into_iter().chain([offered]).find_map(|family| {
            let off = |f: &&FontInfo| (f.style() == FontStyle::Normal) == italic;
            let face = family.fonts().iter().min_by(|a, b| (off(a), (a.weight().value() - weight).abs()).partial_cmp(&(off(b), (b.weight().value() - weight).abs())).unwrap_or(std::cmp::Ordering::Equal))?;
            let blob = face.load(None)?;
            covers(blob.as_ref(), face.index(), samples).then(|| (Arc::new(blob) as FontData, face.index()))
        })
    });
    fonts.found.insert((locale, bold, italic), found.clone());
    found
}

/// Whether font `index` in `data` has a glyph for each of `chars`.
fn covers(data: &[u8], index: u32, chars: &[char]) -> bool {
    let cmap = FontRef::from_index(data, index).ok().and_then(|font| font.cmap().ok());
    cmap.is_some_and(|cmap| chars.iter().all(|&c| cmap.map_codepoint(c).is_some_and(|glyph| glyph.to_u32() != 0)))
}

/// The family to look for in place of the system's fallback `family` when it's a UI one ("Yu
/// Gothic UI" → "Yu Gothic"): a UI family draws kana and punctuation narrower than the full
/// width a PDF gives each of them, which leaves gaps between them.
fn document_family(family: &str) -> Option<&str> {
    family.strip_suffix(" UI")
}

/// The PDF in `bytes`, or why it can't be read.
fn load(bytes: Arc<Vec<u8>>) -> Result<Pdf, String> {
    Pdf::new(bytes).map_err(|e| match e {
        LoadPdfError::Decryption(DecryptionError::PasswordProtected) => t!("preview.this_pdf_needs_a_password").to_string(),
        _ => t!("preview.couldnt_read_this_pdf").to_string(),
    })
}

/// Each page's width and height in PDF points, turned as it shows; why not when it has none.
fn sizes(pdf: &Pdf) -> Result<Vec<[f32; 2]>, String> {
    let sizes: Vec<[f32; 2]> = pdf.pages().iter().map(|p| p.render_dimensions().into()).collect();
    if sizes.is_empty() { Err(t!("preview.couldnt_read_this_pdf").to_string()) } else { Ok(sizes) }
}

/// The scale a page of `size` PDF points is drawn at when `scale` is asked: no side over
/// [`MAX_SIDE`] pixels, nor under one, and no more than [`MAX_PIXELS`] in all.
fn capped(size: [f32; 2], scale: f32) -> f32 {
    let (small, large) = (size[0].min(size[1]).max(1.0), size[0].max(size[1]).max(1.0));
    scale.min((MAX_PIXELS / (small * large)).sqrt()).max(1.0 / small).min(MAX_SIDE / large)
}

/// Page `page` drawn on white at `scale` pixels a PDF point (see [`capped`]): its width, height
/// and straight RGBA.
fn draw<'a>(page: &'a hayro::hayro_syntax::page::Page<'a>, cache: &RenderCache<'a>, settings: &InterpreterSettings, scale: f32) -> (u32, u32, Arc<[u8]>) {
    let (w, h) = page.render_dimensions();
    let scale = capped([w, h], scale);
    let pixmap = hayro::render(page, cache, settings, &RenderSettings::default(), &PixmapSettings { x_scale: scale, y_scale: scale, bg_color: WHITE });
    let (w, h) = (u32::from(pixmap.width()), u32::from(pixmap.height()));
    (w, h, Arc::from(pixmap.take_rgba8(ImageAlphaType::Alpha)))
}

impl Doc {
    /// Raw PDF bytes retained for native printing.
    pub fn raw_bytes(&self) -> &[u8] {
        &self.raw_bytes
    }

    /// Whether it opened: its pages are known.
    pub fn opened(&self) -> bool {
        !self.sizes.is_empty()
    }

    /// How many pages it has (0 until it opened).
    pub fn pages(&self) -> usize {
        self.sizes.len()
    }

    /// The 0-based index of the page currently most in view.
    pub fn current_page(&self) -> usize {
        self.at
    }

    /// Requests an off-thread `2.0 * PT` (capped) RGBA render of 0-based `page` for WebP export/copy.
    pub fn export_page(&self, page: usize) -> Receiver<Result<ExportRgba, String>> {
        let (reply, rx) = channel();
        let _ = self.ask.send(Ask::Export { page, reply });
        rx
    }

    /// Requests lazy off-thread text extraction across all pages for FindBar search.
    pub fn request_text(&mut self) {
        if self.opened() && !self.text_requested {
            self.text_requested = true;
            let _ = self.ask.send(Ask::ExtractText);
        }
    }

    /// The extracted text index once ready.
    pub fn text_index(&self) -> Option<&Arc<PdfTextIndex>> {
        self.text_index.as_ref()
    }

    /// Each page's dimensions in PDF points.
    pub fn sizes(&self) -> &[[f32; 2]] {
        &self.sizes
    }

    /// The widest page's width in PDF points.
    pub fn widest(&self) -> f32 {
        self.widest
    }

    /// Vertical scroll offset that roughly centres `y_pdf` on 0-based `page` at `zoom`.
    pub fn scroll_y_for(&self, page: usize, y_pdf: f32, zoom: Zoom) -> f32 {
        let (window, _) = VIEW.with(Cell::get);
        let z = self.factor(zoom, window[0]);
        let before: f32 = self.sizes.iter().take(page).map(|s| s[1] * PT * z + GAP).sum();
        let view_h = (window[1] - 2.0 * TOP).max(1.0);
        (before + y_pdf * PT * z - view_h * 0.5).max(0.0)
    }

    /// Horizontal scroll offset to reveal `x_pdf` on 0-based `page` at `zoom` when zoomed wider
    /// than the view room; `None` when pages fit horizontally.
    pub fn scroll_x_for(&self, page: usize, x_pdf: f32, zoom: Zoom) -> Option<f32> {
        let (window, _) = VIEW.with(Cell::get);
        let z = self.factor(zoom, window[0]);
        let widest = self.widest * PT * z;
        let room = room(window[0]);
        if widest <= room + 0.5 {
            return None;
        }
        let pw = self.sizes.get(page).map_or(self.widest, |s| s[0]) * PT * z;
        let left_offset = ((widest - pw) * 0.5).max(0.0);
        Some((left_offset + x_pdf * PT * z - room * 0.5).max(0.0))
    }

    /// What the thread brought: the pages' sizes, a page drawn, or extracted text. Why it can't
    /// be shown, when it didn't open.
    pub fn arrived(&mut self, got: Got, images: &ImageCache) -> Result<(), String> {
        match got {
            Got::Opened(sizes) => {
                self.sizes = sizes?;
                self.widest = self.sizes.iter().map(|s| s[0]).fold(1.0, f32::max);
                self.shots = (0..self.sizes.len()).map(|_| None).collect();
                self.placed = vec![None; self.sizes.len()];
                self.page_words = LiveText::new(tr!("preview.page_of", at = 1, total = self.sizes.len()));
            }
            Got::Page { page, scale, w, h, rgba } => {
                let Some(slot) = self.shots.get_mut(page) else { return Ok(()) };
                let pixels = slot.take().map(|shot| shot.pixels).unwrap_or_default();
                let failed = w == 0 || h == 0;
                if !failed {
                    images.rgba_into(&pixels, w, h, rgba);
                }
                *slot = Some(Shot { pixels, scale, size: (w, h), failed });
            }
            Got::TextIndex(idx) => {
                self.text_index = Some(idx);
            }
        }
        Ok(())
    }

    /// The zoom as a factor of the real size, in a window `window_w` points wide.
    fn factor(&self, zoom: Zoom, window_w: f32) -> f32 {
        let room = room(window_w);
        let widest = self.widest.max(1.0) * PT;
        match zoom {
            Zoom::Open => room.min(OPEN_W) / widest,
            Zoom::Width => room / widest,
            Zoom::Percent(p) => p as f32 / 100.0,
        }
        .max(0.01)
    }

    /// The zoom in percent, as the window last showed it.
    pub fn percent(&self, zoom: Zoom) -> f32 {
        self.factor(zoom, VIEW.with(Cell::get).0[0]) * 100.0
    }

    /// The pixels a PDF point is drawn at for `zoom`, in the window last shown.
    fn scale(&self, zoom: Zoom) -> f32 {
        let (window, scale) = VIEW.with(Cell::get);
        self.factor(zoom, window[0]) * PT * scale
    }

    /// The pages in view changed: ask for what they lack, and say the page most in view.
    pub fn visible(&mut self, pages: Range<usize>, zoom: Zoom) {
        self.visible = Some(pages);
        self.want(zoom);
        self.say();
    }

    /// The window laid page `i` out with its top `top` points down the window, `height` tall.
    pub fn placed(&mut self, i: usize, top: f32, height: f32) {
        if let Some(at) = self.placed.get_mut(i) {
            *at = Some([top, height]);
            self.say();
        }
    }

    /// The window laid the pages' view out `top` points down the window, `height` tall.
    pub fn viewed(&mut self, top: f32, height: f32) {
        self.view = [top, height];
        self.say();
    }

    /// The pages in view as the window laid them out: each one's index, top and height.
    fn laid_out(&self) -> Vec<(usize, f32, f32)> {
        let Some(visible) = self.visible.clone() else { return Vec::new() };
        visible.filter_map(|i| self.placed.get(i).copied().flatten().map(|[top, h]| (i, top, h))).collect()
    }

    /// The chip names the page most in view.
    fn say(&mut self) {
        let pages = self.laid_out();
        if pages.is_empty() {
            return;
        }
        let tops: Vec<f32> = pages.iter().map(|p| p.1).collect();
        let heights: Vec<f32> = pages.iter().map(|p| p.2).collect();
        let page = pages[most_in_view(&tops, &heights, self.view[0], self.view[1])].0;
        if self.at != page {
            self.at = page;
            self.page_words.set(tr!("preview.page_of", at = page + 1, total = self.sizes.len()));
        }
    }

    /// Asks the thread for the pages in view and one either side that aren't drawn at `zoom`
    /// yet, unless it's already drawing them; lets go of pictures more than two pages away.
    pub fn want(&mut self, zoom: Zoom) {
        let Some(visible) = self.visible.clone() else { return };
        let n = self.shots.len();
        if n == 0 {
            return;
        }
        let scale = self.scale(zoom);
        let near = visible.start.saturating_sub(1)..(visible.end + 1).min(n);
        let keep = visible.start.saturating_sub(2)..(visible.end + 2).min(n);
        for (i, shot) in self.shots.iter_mut().enumerate() {
            if !keep.contains(&i) {
                *shot = None;
            }
        }
        // The pages in view first, then the one after them, then the one before.
        let order = visible.clone().chain(visible.end..near.end).chain(near.start..visible.start);
        let pages: Vec<usize> = order.filter(|&i| !self.shots[i].as_ref().is_some_and(|s| s.scale == scale)).collect();
        if pages.is_empty() {
            self.asked = None;
            return;
        }
        if self.asked.as_ref().is_some_and(|(at, asked)| *at == scale && pages.iter().all(|p| asked.contains(p))) {
            return;
        }
        let _ = self.ask.send(Ask::View { scale, pages: pages.clone() });
        self.asked = Some((scale, pages));
    }

    /// Whether the pages in view are drawn at `zoom` and their pictures ready to show.
    pub fn settled(&self, zoom: Zoom) -> bool {
        let Some(visible) = self.visible.clone() else { return false };
        let scale = self.scale(zoom);
        visible.into_iter().all(|i| self.shots.get(i).is_some_and(|s| s.as_ref().is_some_and(|s| s.scale == scale && (s.failed || s.pixels.size() == s.size))))
    }

    /// The zoom is about to change from `zoom`: the scroll keeps the same place in view. Unless
    /// the view is at its top, notes the page at the top as the window laid it out, and how far
    /// down it.
    pub fn zooming(&mut self, zoom: Zoom) {
        if self.anchor.is_some() || !self.opened() || scrolled(self.seq) <= 0.0 {
            return;
        }
        let top = self.view[0];
        let pages = self.laid_out();
        let Some(&(i, at, height)) = pages.iter().rev().find(|p| p.1 <= top + 0.5).or(pages.first()) else { return };
        self.anchor = Some((self.factor(zoom, VIEW.with(Cell::get).0[0]), i, (top - at).max(0.0) / height.max(1.0)));
    }

    /// The scroll after a zoom: the same place on the same page at the top of the view. Rune
    /// places the page there from its own layout, even one it hasn't laid out yet.
    pub fn follow_zoom(&mut self, zoom: Zoom, tx: &mut rune::Tx) {
        let Some((before, i, into)) = self.anchor.take() else { return };
        let now = self.factor(zoom, VIEW.with(Cell::get).0[0]);
        if before != now {
            tx.scroll_key_to(row_key(now, i), -into * self.sizes[i][1] * PT * now);
        }
    }

    /// A scene's sideways scroll ([`scroll_sideways_once`]), once the pages are laid out.
    pub fn scroll_sideways(&self, tx: &mut rune::Tx) {
        if self.visible.is_some()
            && let Some(x) = SIDEWAYS.with(Cell::take)
        {
            tx.scroll_to_x(scroll_key(self.seq), x);
        }
    }

    /// The page most in view, from 0.
    #[cfg(test)]
    pub fn at(&self) -> usize {
        self.at
    }

    /// The pages' height one under the other at `zoom`, gaps included, in the window last shown.
    #[cfg(test)]
    pub fn total_height(&self, zoom: Zoom) -> f32 {
        let z = self.factor(zoom, VIEW.with(Cell::get).0[0]);
        self.sizes.iter().map(|s| s[1] * PT * z).sum::<f32>() + GAP * self.sizes.len().saturating_sub(1) as f32
    }

    /// What the page chip says.
    #[cfg(test)]
    pub fn page_said(&self) -> String {
        self.page_words.get().to_string()
    }

    /// Page `i`'s picture's size in pixels, once there's one.
    #[cfg(test)]
    pub fn drawn(&self, i: usize) -> Option<(u32, u32)> {
        self.shots.get(i)?.as_ref().map(|s| s.pixels.size()).filter(|&size| size != (0, 0))
    }
}

/// The room between the arrows for the pages: the window less its sides, and the scroll bar.
fn room(window_w: f32) -> f32 {
    (window_w - 2.0 * SIDE - BAR_GAP - GUTTER).max(1.0)
}

/// The key of PDF `seq`'s scroll view: a new file scrolls from its top.
pub fn scroll_key(seq: u64) -> String {
    format!("preview-pdf-{seq}")
}

/// The key of page `i`'s row at zoom factor `z`: a new zoom lays every page out afresh.
fn row_key(z: f32, i: usize) -> String {
    format!("{}:{i}", (z * 10_000.0).round() as u32)
}

/// How far down PDF `seq` is scrolled: from its top until it has scrolled.
pub fn scrolled(seq: u64) -> f32 {
    match SCROLLED.with(Cell::get) {
        (at, y) if at == seq => y,
        _ => 0.0,
    }
}

/// The zoom a step up (`by` 1) or down (-1) from `percent`: the next of the text's levels, or
/// none past the last.
pub fn step(percent: f32, by: i32) -> Option<u32> {
    if by > 0 { LEVELS.iter().copied().find(|&l| l as f32 > percent + 0.5) } else { LEVELS.iter().rev().copied().find(|&l| (l as f32) < percent - 0.5) }
}

/// The page most in view of pages starting at `tops`, `heights` tall, in a view from `y` down
/// `h` points.
fn most_in_view(tops: &[f32], heights: &[f32], y: f32, h: f32) -> usize {
    let first = tops.partition_point(|&top| top <= y).saturating_sub(1);
    let mut best = (first, f32::MIN);
    for i in first..tops.len() {
        if tops[i] >= y + h {
            break;
        }
        let shown = (tops[i] + heights[i]).min(y + h) - tops[i].max(y);
        if shown > best.1 + 0.5 {
            best = (i, shown);
        }
    }
    best.0
}

/// The window the preview shows in: `window` points, drawn at `scale` pixels a point. Said before
/// anything reads the zoom (its percent on the zoom bar, the pages' scale).
pub fn shown_in(window: [f32; 2], scale: f32) {
    VIEW.with(|v| v.set((window, scale)));
}

/// PDF `doc`'s pages at `zoom` in a window of `window` points drawn at `scale` pixels a point:
/// the pages one under the other, centred, with their scroll bar on a strip beside them.
pub fn pages(k: &Kit, doc: &Doc, zoom: Zoom, window: [f32; 2], scale: f32, waker: Option<rune::Waker>, find_ver: u64) -> El {
    shown_in(window, scale);
    let z = doc.factor(zoom, window[0]);
    let (seq, n) = (doc.seq, doc.sizes.len());
    let widest = doc.widest * PT * z;
    let room = room(window[0]);
    let shown = widest.min(room);
    // Centred, unless the bar would pass the room's right end.
    let x = ((window[0] - shown) / 2.0).min(window[0] - SIDE - GUTTER - BAR_GAP - shown).max(SIDE);
    let h = (window[1] - 2.0 * TOP).max(0.0);
    let key = scroll_key(seq);
    // Wider than the room, the pages scroll sideways from the view's edge, their bars 4 points
    // off it; else the view keeps room for the pages' shadow left of them and the gap right.
    let sideways = widest > room + 0.5;
    let (left, right, gap) = if sideways { (0.0, 0.0, BAR_GAP) } else { (SHADOW, BAR_GAP, 0.0) };
    // The view's height, over the bottom bar when there's one.
    let view_h = if sideways { h - GUTTER - BAR_GAP } else { h };

    let heights: Vec<f32> = doc.sizes.iter().map(|s| s[1] * PT * z).collect();
    let total = heights.iter().sum::<f32>() + GAP * n.saturating_sub(1) as f32;
    let follow = move |pos: ScrollPos| SCROLLED.with(|s| s.set((seq, pos.offset[1])));
    let zkey = (z * 10_000.0).round() as u32;
    let last = n.saturating_sub(1);
    let shade = k.dark_a(0.22);
    let hl_colors = k.find_highlight_colors();
    let kit = k.clone();
    let build = move |s: &State, i: usize| {
        let Some(doc) = crate::preview::pdf(s) else { return el() };
        let Some(size) = doc.sizes.get(i) else { return el() };
        let (pw, ph) = (size[0] * PT * z, size[1] * PT * z);
        let mut page = col().key(format!("pdf-page-{i}")).size(pw, ph).fill(Color::WHITE).box_shadow(rune::Shadow { y: 2.0, blur: 10.0, color: shade, ..Default::default() });
        match doc.shots.get(i) {
            Some(Some(shot)) if !shot.failed => page = page.pixels(&shot.pixels),
            // Not drawn yet: a spinner amid the part of it the view can show.
            Some(None) => page = page.child(col().w_full().h(ph.min(view_h)).center().child(Spinner::new().size(16.0).color(kit.c.icon_muted).build(&kit))),
            _ => {}
        }
        let factor = PT * z;
        for hl in crate::preview::pdf_highlights(s, i) {
            let mut mark = el()
                .absolute(hl.rect[0] * factor, hl.rect[1] * factor)
                .size(hl.rect[2] * factor, hl.rect[3] * factor)
                .radius(2.0)
                .fill(if hl.active { hl_colors.current_bg } else { hl_colors.bg })
                .a11y_hidden();
            if hl.active
                && let Some((rc, rw)) = hl_colors.current_ring
            {
                mark = mark.border(rw, rc);
            }
            if hl.key_active {
                mark = mark.key(crate::preview::FIND_ACTIVE_KEY);
            }
            page = page.child(mark);
        }
        let gap = if i < last { GAP } else { 0.0 };
        // Where the window lays each page out says the page in view, and keeps it through a zoom.
        row().w_full().h(ph + gap).justify_center().items_start().child(page).on_layout_tx(move |s: &mut State, r: [f32; 4], tx: &mut rune::Tx| {
            if let Some(doc) = crate::preview::pdf_mut(s, seq) {
                doc.placed(i, r[1], ph);
            }
            tx.live_only();
        })
    };
    let rows = col()
        .key("preview-pdf-pages")
        .w_full()
        .min_w(left + widest + right)
        .pl(left)
        .pr(right)
        .growth(GrowthSpec::default())
        .virtual_rows(n, heights.first().copied().unwrap_or(0.0) + GAP, move |_: &State, i| row_key(z, i).into(), build)
        .virtual_rows_version((seq, zkey, find_ver))
        // Each page's own height, so the scroll bar, End and a jump know where every page is
        // before the window lays it out, in a PDF of mixed page sizes too.
        .virtual_row_heights(move |_: &State, i| heights[i] + if i < last { GAP } else { 0.0 })
        .virtual_row_heights_version((seq, zkey))
        .on_visible_rows(move |s: &mut State, pages| {
            crate::preview::pdf_visible(s, seq, pages);
            false
        });
    // Pages sized by the window's width (fitted to it, or opened in a window too narrow for
    // their opening width) keep the same place in view as it's made wider or narrower; at a set
    // zoom the pages stay where they are.
    let follows = match zoom {
        Zoom::Width => true,
        Zoom::Open => room < OPEN_W,
        Zoom::Percent(_) => false,
    };
    let viewport = col().key(key.clone()).w_full().h_full().scroll_xy().scroll_resize_proportion(follows).on_scroll_offset(follow).child(rows).on_layout_tx(move |s: &mut State, r: [f32; 4], tx: &mut rune::Tx| {
        if let Some(doc) = crate::preview::pdf_mut(s, seq) {
            doc.viewed(r[1], r[3]);
        }
        tx.live_only();
    });
    let bars = crate::scrollbars::xy_bars_clear(k, &key, viewport, gap, waker).w_full().h_full();
    // The bars' own strips sit on the scrim: a surface under each, as the header's.
    let strip = |w: f32, h: f32| ui::popup_surface(k, el()).radius(8.0).size(w, h);
    // A press on the pages or their bar keeps the preview open, as one on the header does.
    let wide = left + shown + right;
    let mut area = el().key("preview-pdf").absolute(x - left, TOP).size(wide + gap + GUTTER, h).on_background_press(|_: &mut State| {});
    if total > view_h + 0.5 {
        // Over the bottom bar's strip, it ends with the pages' view, the corner left empty.
        area = area.child(strip(GUTTER, view_h).absolute(wide + gap, 0.0));
    }
    if sideways {
        area = area.child(strip(wide, GUTTER).absolute(0.0, h - GUTTER));
    }
    area.child(bars)
}

/// The window's page area `(x, w)` (excluding the scroll strip) for positioning FindBar.
pub fn area_bounds(window: [f32; 2], widest_pt: f32, zoom: Zoom) -> (f32, f32) {
    let room = room(window[0]);
    let z = match zoom {
        Zoom::Open => room.min(OPEN_W) / (widest_pt.max(1.0) * PT),
        Zoom::Width => room / (widest_pt.max(1.0) * PT),
        Zoom::Percent(p) => p as f32 / 100.0,
    }
    .max(0.01);
    let widest = widest_pt * PT * z;
    let shown = widest.min(room);
    let x = ((window[0] - shown) / 2.0).min(window[0] - SIDE - GUTTER - BAR_GAP - shown).max(SIDE);
    let left = if widest > room + 0.5 { 0.0 } else { SHADOW };
    (x - left, left + shown)
}

/// "Page 3 of 12", following the scroll, on a chip as the file counter's.
pub fn page_chip(k: &Kit, doc: &Doc) -> El {
    // The widest it can say, so the chip holds still as the page's number grows.
    let n = doc.sizes.len();
    let widest = tr!("preview.page_of", at = n, total = n);
    let words = text(widest).font(k.ty.text_small.features("'tnum' 1")).color(k.c.text_muted).align(rune::Align::Center).live_text(&doc.page_words);
    let chip = row().key("preview-pdf-page").h(28.0).px(12.0).center_y().on_background_press(|_: &mut State| {}).child(words);
    ui::popup_surface(k, chip)
}

#[cfg(test)]
mod tests {
    use super::*;

    const THREE: &[u8] = include_bytes!("../tests/data/3-pages.pdf");

    /// Opens `bytes` and draws `page` at `scale`, as the thread does.
    fn drawn(bytes: &[u8], page: usize, scale: f32) -> (u32, u32, Arc<[u8]>) {
        let pdf = load(Arc::new(bytes.to_vec())).expect("opens");
        let pages = pdf.pages();
        draw(&pages[page], &RenderCache::new(), &settings(), scale)
    }

    /// The test file opens with its three pages at their sizes: A4, US Letter, and A4 turned a
    /// quarter (its width and height swapped).
    #[test]
    fn three_pages_open_with_their_sizes() {
        let pdf = load(Arc::new(THREE.to_vec())).expect("opens");
        let sizes: Vec<(f32, f32)> = pdf.pages().iter().map(|p| p.render_dimensions()).collect();
        assert_eq!(sizes, [(595.0, 842.0), (612.0, 792.0), (842.0, 595.0)]);
    }

    /// A page draws on white: its black square is black, its corner white, at its size.
    #[test]
    fn a_page_draws() {
        let (w, h, rgba) = drawn(THREE, 0, 1.0);
        assert_eq!((w, h), (595, 842));
        let at = |x: u32, y: u32| &rgba[((y * w + x) * 4) as usize..][..4];
        assert_eq!(at(150, 150), [0, 0, 0, 255], "the square, 100 pt in from the top left");
        assert_eq!(at(20, 20), [255, 255, 255, 255], "white around it");
        let (w2, h2, _) = drawn(THREE, 0, 2.0);
        assert_eq!((w2, h2), (1190, 1684), "twice as large at twice the scale");
    }

    /// A damaged file says it couldn't be read (one cut short still shows the pages it has);
    /// one that needs a password says so.
    #[test]
    fn damaged_and_locked_files_say_why() {
        let opened = |bytes: &[u8]| load(Arc::new(bytes.to_vec())).and_then(|pdf| sizes(&pdf)).map(|s| s.len());
        let unreadable = Err(t!("preview.couldnt_read_this_pdf").to_string());
        assert_eq!(opened(&THREE[..300]), unreadable, "no page left");
        assert_eq!(opened(b"not a pdf"), unreadable);
        assert_eq!(opened(b""), unreadable);
        assert_eq!(opened(THREE), Ok(3));
        let locked = include_bytes!("../tests/data/3-pages-password.pdf");
        assert_eq!(load(Arc::new(locked.to_vec())).err(), Some(t!("preview.this_pdf_needs_a_password").to_string()));
        assert!(Pdf::new_with_password(locked.to_vec(), "secret").is_ok(), "the file's own password opens it");
    }

    /// No page is drawn over Rune's 8192 pixels a side nor over [`MAX_PIXELS`], however far
    /// it's zoomed: it's drawn at most that large.
    #[test]
    fn a_page_is_drawn_at_most_8192_pixels_a_side_and_16_mi_in_all() {
        assert_eq!(capped([595.0, 842.0], 2.0), 2.0);
        assert_eq!(capped([595.0, 842.0], 5.33), 5.33, "A4 at 200% on a screen at 200%: as asked");
        let (w, h, rgba) = drawn(THREE, 0, 40.0);
        assert!(w as f32 * h as f32 <= MAX_PIXELS && w < 8192 && h < 8192, "{w}×{h}");
        assert!(w as f32 * h as f32 > MAX_PIXELS * 0.99, "as large as allowed: {w}×{h}");
        assert_eq!(rgba.len(), (w * h * 4) as usize);
        // A banner: its long side is what stops it.
        assert!(20_000.0 * capped([20_000.0, 300.0], 2.0) <= MAX_SIDE);
        // A sliver of a page (hayro makes none under a point) still has a pixel.
        assert!(capped([1.0, 600.0], 0.1) >= 1.0);
    }

    /// The zoom steps through the text's levels from wherever it is, and stops at either end.
    #[test]
    fn the_zoom_steps_from_where_it_is() {
        assert_eq!(step(90.7, 1), Some(100));
        assert_eq!(step(90.7, -1), Some(90));
        assert_eq!(step(100.0, 1), Some(110));
        assert_eq!(step(100.0, -1), Some(90));
        assert_eq!(step(300.0, 1), None);
        assert_eq!(step(50.0, -1), None);
        assert_eq!(step(420.0, -1), Some(300));
    }

    /// The page most in view: the one taking most of the view, the first on a tie.
    #[test]
    fn the_page_most_in_view() {
        let tops = [0.0, 1012.0, 2024.0];
        let heights = [1000.0; 3];
        assert_eq!(most_in_view(&tops, &heights, 0.0, 700.0), 0);
        assert_eq!(most_in_view(&tops, &heights, 600.0, 700.0), 0, "400 of page 1, 288 of page 2");
        assert_eq!(most_in_view(&tops, &heights, 700.0, 700.0), 1);
        assert_eq!(most_in_view(&tops, &heights, 2500.0, 700.0), 2);
    }

    /// At 1280 points wide, a PDF of A4 pages opens at 91% (720 points) and fits the room
    /// between the arrows at 148%.
    #[test]
    fn an_a4_pdf_opens_at_91_percent() {
        let doc = Doc { sizes: vec![[595.28, 841.89]], widest: 595.28, ..open_doc() };
        assert_eq!((doc.factor(Zoom::Open, 1280.0) * 100.0).round(), 91.0);
        assert_eq!((doc.factor(Zoom::Width, 1280.0) * 100.0).round(), 148.0);
        assert_eq!(doc.factor(Zoom::Percent(125), 1280.0), 1.25);
        // A narrow window: as wide as there's room for.
        assert!(doc.factor(Zoom::Open, 600.0) < doc.factor(Zoom::Open, 1280.0));
    }

    /// How many pixels of `rgba` (`w` wide) are dark in the box `[x0, y0, x1, y1]`.
    fn dark_in(rgba: &[u8], w: u32, [x0, y0, x1, y1]: [u32; 4]) -> usize {
        (y0..y1).flat_map(|y| (x0..x1).map(move |x| ((y * w + x) * 4) as usize)).filter(|&at| rgba[at] < 128 && rgba[at + 1] < 128 && rgba[at + 2] < 128).count()
    }

    /// A PDF whose Japanese text (kanji, hiragana, katakana) and one whose Chinese text are in
    /// CID fonts it doesn't embed draws that text in a font of the system's that has those very
    /// characters: dark ink where the two lines are, not a blank page. Skipped where the system
    /// has no font for them (its page then stays blank, see the test after this one).
    #[test]
    fn cjk_text_in_fonts_not_embedded_draws() {
        let files = [("cjk-japanese.pdf", &include_bytes!("../tests/data/cjk-japanese.pdf")[..], "日本語ひらがなカタカナ", CidFamily::AdobeJapan1), ("cjk-chinese.pdf", &include_bytes!("../tests/data/cjk-chinese.pdf")[..], "中文简体字体", CidFamily::AdobeGB1)];
        for (name, bytes, words, collection) in files {
            let Some((data, index)) = system_font(&mut system_fonts().lock().unwrap(), &collection, false, false) else {
                eprintln!("{name}: skipped, the system has no font for {collection:?}");
                continue;
            };
            let chars: Vec<char> = words.chars().collect();
            assert!(covers((*data).as_ref(), index, &chars), "{name}: the font picked lacks some of {words}");
            let (w, h, rgba) = drawn(bytes, 0, 1.0);
            assert_eq!((w, h), (595, 842));
            // Two lines of 48-point characters from 36 points in, their baselines 142 and 214
            // points down the page.
            let n = chars.len() as u32;
            let line = |base: u32| dark_in(&rgba, w, [36, base - 46, 36 + 48 * n, base + 8]);
            let (first, second) = (line(142), line(214));
            // Blank, there are none; drawn, about 380 a character.
            assert!(first > 150 * n as usize && second > 150 * n as usize, "{name}: {first} and {second} dark pixels");
        }
    }

    /// A font is taken for a script only with its characters: one with a cmap of Latin letters
    /// alone, and a font with no cmap at all (hayro's standard Helvetica, a bare CFF), aren't.
    #[test]
    fn a_font_without_the_characters_isnt_taken() {
        // An OpenType font holding only a cmap table that maps "A" to glyph 1.
        let be16 = |v: u16| v.to_be_bytes();
        let mut sub = Vec::new();
        for v in [4u16, 32, 0, 4, 4, 1, 0, 0x41, 0xFFFF, 0, 0x41, 0xFFFF, 0xFFC0, 1, 0, 0] {
            sub.extend(be16(v));
        }
        let mut cmap = Vec::new();
        for v in [0u16, 1, 3, 1] {
            cmap.extend(be16(v));
        }
        cmap.extend(12u32.to_be_bytes());
        cmap.extend(sub);
        let mut font = Vec::new();
        font.extend(0x0001_0000u32.to_be_bytes());
        for v in [1u16, 16, 0, 0] {
            font.extend(be16(v));
        }
        font.extend(b"cmap");
        font.extend(0u32.to_be_bytes());
        font.extend(28u32.to_be_bytes());
        font.extend((cmap.len() as u32).to_be_bytes());
        font.extend(cmap);
        assert!(covers(&font, 0, &['A']), "the test font maps A");
        assert!(!covers(&font, 0, &['A', '一']));
        assert!(!covers(&font, 0, &['あ']));
        let (helvetica, index) = hayro::hayro_interpret::font::StandardFont::Helvetica.get_font_data();
        assert!(!covers((*helvetica).as_ref(), index, &['一']));
    }

    /// A CJK font hayro asks for is the standard font it would have picked when the system's
    /// fonts have none for the script; after a thread panicked holding them they're still
    /// asked. A font of other characters is that standard font without asking for the system's
    /// fonts.
    #[test]
    fn without_a_system_font_a_cjk_font_is_the_standard_one() {
        use hayro::hayro_interpret::font::FallbackFontQuery;
        use hayro::hayro_interpret::hayro_cmap::CharacterCollection;
        let query = FallbackFontQuery { character_collection: Some(CharacterCollection { family: CidFamily::AdobeJapan1, supplement: 2 }), ..Default::default() };
        let standard = query.pick_standard_font().get_font_data();
        let is_standard = |(data, index): (FontData, u32)| index == standard.1 && (*data).as_ref().as_ptr() == (*standard.0).as_ref().as_ptr();
        let poisoned = Mutex::new(SystemFonts::new(false));
        let _ = std::thread::scope(|s| {
            s.spawn(|| {
                let _held = poisoned.lock();
                panic!("a thread dies holding the fonts");
            })
            .join()
        });
        assert!(poisoned.is_poisoned());
        assert!(is_standard(resolve_font(&FontQuery::Fallback(query.clone()), || &poisoned)), "none for the script");
        let found = poisoned.lock().unwrap_or_else(PoisonError::into_inner).found.get(&("ja", false, false)).cloned();
        assert!(found.is_some_and(|f| f.is_none()), "the fonts asked after a panic");
        let none = Mutex::new(SystemFonts::new(false));
        assert!(is_standard(resolve_font(&FontQuery::Fallback(query.clone()), || &none)), "none for the script");
        assert!(none.lock().unwrap().found.get(&("ja", false, false)).is_some_and(Option::is_none), "the answer kept");
        let identity = FallbackFontQuery { character_collection: Some(CharacterCollection { family: CidFamily::AdobeIdentity, supplement: 0 }), ..query };
        assert!(is_standard(resolve_font(&FontQuery::Fallback(identity), || &none)), "Adobe-Identity names no script");
        let latin = FallbackFontQuery::default();
        let standard = latin.pick_standard_font().get_font_data();
        let (data, _) = resolve_font(&FontQuery::Fallback(latin), || -> &Mutex<SystemFonts> { unreachable!("asked for the system's fonts") });
        assert_eq!((*data).as_ref().as_ptr(), (*standard.0).as_ref().as_ptr());
        // A UI family the system offers is looked for without its " UI".
        assert_eq!(document_family("Yu Gothic UI"), Some("Yu Gothic"));
        assert_eq!(document_family("Microsoft YaHei UI"), Some("Microsoft YaHei"));
        assert_eq!(document_family("Malgun Gothic"), None);
        assert_eq!(document_family("UI"), None);
    }

    /// For a look at how a PDF draws: its first pages (at most 4), each saved as a PNG at 150%,
    /// with the time each took, drawn once and again. The PDF in `OPENEXPLORER_PDF`, the PNGs named from
    /// `OPENEXPLORER_PNG` (`<it>-<page>.png`):
    /// `cargo test --release -p openexplorer -- --ignored --exact preview_pdf::tests::pdf_pages_to_png --nocapture`
    #[test]
    #[ignore]
    fn pdf_pages_to_png() {
        let (Ok(pdf), Ok(png)) = (std::env::var("OPENEXPLORER_PDF"), std::env::var("OPENEXPLORER_PNG")) else { panic!("OPENEXPLORER_PDF and OPENEXPLORER_PNG name no files") };
        let started = std::time::Instant::now();
        let pdf = load(Arc::new(std::fs::read(pdf).unwrap())).expect("opens");
        let (pages, cache, settings) = (pdf.pages(), RenderCache::new(), settings());
        for (i, page) in pages.iter().take(4).enumerate() {
            let at = std::time::Instant::now();
            let (w, h, rgba) = draw(page, &cache, &settings, 1.5 * PT);
            let first = at.elapsed();
            let at = std::time::Instant::now();
            draw(page, &cache, &settings, 1.5 * PT);
            eprintln!("page {}: {w}×{h} in {:.0} ms, again {:.0} ms ({:.0} ms since the file was read)", i + 1, first.as_secs_f64() * 1e3, at.elapsed().as_secs_f64() * 1e3, started.elapsed().as_secs_f64() * 1e3);
            image::RgbaImage::from_raw(w, h, rgba.to_vec()).unwrap().save(format!("{png}-{}.png", i + 1)).unwrap();
        }
    }

    #[test]
    fn extracts_text_and_rects_from_manual_pdf() {
        const MANUAL: &[u8] = include_bytes!("../tests/data/manual.pdf");
        let pdf = load(Arc::new(MANUAL.to_vec())).expect("opens");
        let cache = InterpreterCache::new();
        let settings = settings();
        let pages = pdf.pages();
        let (p0, p0_trunc) = extract_page_text(&pages[0], &cache, &settings, MAX_TEXT_BYTES);
        assert!(!p0_trunc);
        assert!(p0.text.contains("Orçamento de obra"), "page 0 text: {:?}", p0.text);
        let pos = p0.text.find("Orçamento").expect("found Orçamento");
        let size: [f32; 2] = pages[0].render_dimensions().into();
        let rects = match_rects(&p0, pos..pos + "Orçamento".len(), size);
        assert_eq!(rects.len(), 1, "single line highlight: {rects:?}");
        let r = rects[0];
        assert!(r[0] >= 0.0 && r[1] >= 0.0 && r[0] + r[2] <= size[0] && r[1] + r[3] <= size[1], "{r:?} in {size:?}");
        assert!(r[2] > 20.0 && r[3] > 5.0, "{r:?}");

        let (p1, p1_trunc) = extract_page_text(&pages[1], &cache, &settings, MAX_TEXT_BYTES);
        assert!(!p1_trunc);
        assert!(p1.text.contains("Instalação"), "page 1 text: {:?}", p1.text);

        // Budget includes PdfGlyph entries, preventing memory amplification.
        let tiny_cap = 200;
        let (capped, capped_trunc) = extract_page_text(&pages[0], &cache, &settings, tiny_cap);
        assert!(capped_trunc, "tiny cap must mark page extraction truncated");
        assert!(capped.mem_bytes() <= tiny_cap, "mem_bytes {} > {tiny_cap}", capped.mem_bytes());
        assert!(!capped.glyphs.is_empty());
        assert!(capped.text.len() < p0.text.len());

        // Document-level index records truncation and number of indexed pages.
        let full_idx = extract_pages_capped(&pdf, MAX_TEXT_BYTES);
        assert!(!full_idx.truncated);
        assert_eq!(full_idx.indexed_pages, full_idx.pages.len());

        let trunc_idx = extract_pages_capped(&pdf, 250);
        assert!(trunc_idx.truncated);
        assert!(trunc_idx.indexed_pages >= 1);
        assert!(trunc_idx.indexed_pages < trunc_idx.pages.len());
        assert_eq!(trunc_idx.pages.len(), pages.len());
        assert!(trunc_idx.pages[trunc_idx.indexed_pages..].iter().all(|p| p.text.is_empty()));
    }

    #[test]
    fn current_page_and_export_render_at_two_x_without_dropping_on_view_asks() {
        let (ask_tx, ask_rx) = channel();
        let (msg_tx, _msg_rx) = channel();
        let handle = std::thread::spawn(move || {
            serve(Arc::new(THREE.to_vec()), 42, ask_rx, &|m| {
                let _ = msg_tx.send(m);
            });
        });
        let doc = Doc { seq: 42, raw_bytes: Arc::new(THREE.to_vec()), ask: ask_tx, sizes: vec![[595.0, 842.0]; 3], widest: 595.0, shots: Vec::new(), visible: None, asked: None, page_words: LiveText::new(""), at: 1, placed: Vec::new(), view: [0.0; 2], anchor: None, text_index: None, text_requested: false };
        assert_eq!(doc.current_page(), 1);
        let rx = doc.export_page(2);
        // Send a View ask immediately after Export; Export must still be answered.
        let _ = doc.ask.send(Ask::View { scale: 1.0, pages: vec![0] });
        let (w, h, rgba) = rx.recv().unwrap().unwrap();
        let (expected_w, expected_h, _) = drawn(THREE, 2, 2.0 * PT);
        assert_eq!((w, h), (expected_w, expected_h));
        assert!(w > 842 && h > 595, "must render at 2x PT, not 1.0 View scale");
        assert_eq!(rgba.len(), (w * h * 4) as usize);
        drop(doc);
        handle.join().unwrap();
    }

    #[test]
    fn view_batch_preempted_by_export_resumes_all_remaining_pages() {
        const MANUAL: &[u8] = include_bytes!("../tests/data/manual.pdf");
        let (ask_tx, ask_rx) = channel();
        let (msg_tx, msg_rx) = channel();
        let (export_rx_tx, export_rx_rx) = channel();

        let ask_slot = Arc::new(Mutex::new(Some(ask_tx.clone())));
        let ask_for_emit = Arc::clone(&ask_slot);
        let handle = std::thread::spawn(move || {
            serve(Arc::new(MANUAL.to_vec()), 77, ask_rx, &|m| {
                if let crate::Msg::PreviewPdf { got: Got::Page { page: 0, .. }, .. } = &m
                    && let Some(tx) = ask_for_emit.lock().unwrap().take()
                {
                    let (reply, rx) = channel();
                    let _ = tx.send(Ask::Export { page: 8, reply });
                    let _ = export_rx_tx.send(rx);
                }
                let _ = msg_tx.send(m);
            });
        });

        let requested: Vec<usize> = (0..8).collect();
        ask_tx.send(Ask::View { scale: 1.0, pages: requested.clone() }).unwrap();

        let export_rx = export_rx_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("export triggered on page 0");
        let (ew, eh, ergba) = export_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("export reply received")
            .expect("export rendered cleanly");
        assert!(ew > 0 && eh > 0 && ergba.len() == (ew * eh * 4) as usize);

        let mut rendered_pages = Vec::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while rendered_pages.len() < requested.len() {
            let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) else {
                break;
            };
            match msg_rx.recv_timeout(left) {
                Ok(crate::Msg::PreviewPdf { seq: 77, got: Got::Page { page, .. } }) => {
                    rendered_pages.push(page);
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        let _ = ask_slot.lock().unwrap().take();
        drop(ask_tx);
        handle.join().unwrap();

        rendered_pages.sort_unstable();
        assert_eq!(
            rendered_pages, requested,
            "preempting an 8-page Ask::View with Ask::Export must resume and finish all remaining view pages"
        );
    }

    fn open_doc() -> Doc {
        let (ask, _) = channel();
        Doc { seq: 1, raw_bytes: Arc::new(Vec::new()), ask, sizes: Vec::new(), widest: 0.0, shots: Vec::new(), visible: None, asked: None, page_words: LiveText::new(""), at: 0, placed: Vec::new(), view: [0.0; 2], anchor: None, text_index: None, text_requested: false }
    }
}
