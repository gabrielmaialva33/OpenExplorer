//! In-preview search bar (`Ctrl+F`, `F3`/`Shift+F3`, `Esc`) powered by `rune_kit::FindBar`
//! for text, code, Markdown (including large virtualised tables) and PDF previews.

use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use openexplorer_i18n::{t, tn, tr};
use regex::{Regex, RegexBuilder};
use rune::{El, Key, KeyEvent, TextEdit, Tx, row};
use rune_kit::markdown::{Case, Highlight, Rendered, TextStep};
use rune_kit::{ControlSize, FindBar, FindBarAppearance, Kit, image_zoom};

use crate::preview_pdf::{self, PdfHighlight, PdfTextIndex};
use crate::preview_text::{self, Row};
use crate::scrollbars::GUTTER;
use crate::{Msg, State, icons, ui};

use super::{Lightbox, Shown, wide};

/// Maximum matches retained per search so huge files with short queries never stall or OOM.
pub const MAX_MATCHES: usize = 10_000;
/// Inputs at or below this byte count (for literal searches) run synchronously on the UI thread.
const SYNC_SEARCH_BYTES: usize = 64 << 10;
/// Compiled regex size ceiling (`regex::RegexBuilder::size_limit`).
const REGEX_SIZE_LIMIT: usize = 2 << 20;
/// Lazy DFA cache ceiling (`regex::RegexBuilder::dfa_size_limit`).
const REGEX_DFA_LIMIT: usize = 2 << 20;

/// Element key of the floating `FindBar`.
pub const BAR_KEY: &str = "preview-find-bar";
/// Element key of the `FindBar` query input.
pub const INPUT_KEY: &str = "preview-find-input";
/// Element key placed on the active match highlight for auto-scrolling.
pub const ACTIVE_KEY: &str = "preview-find-active";

/// Search bar width at regular desktop widths (clamped inside narrow sheets/windows).
const BAR_MAX_W: f32 = 380.0;
const BAR_MIN_W: f32 = 240.0;
const BAR_TOP: f32 = 64.0;
const BAR_MARGIN: f32 = 8.0;
const SIDE: f32 = 44.0;

#[derive(Clone, Debug, PartialEq)]
pub struct LineMatch {
    pub start: usize,
    pub end: usize,
    pub row: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MdMatch {
    pub ranges: Vec<Range<usize>>,
    pub table_row_key: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PdfMatch {
    pub page: usize,
    pub rects: Vec<[f32; 4]>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum FindMatches {
    #[default]
    None,
    Lines(Vec<LineMatch>),
    Markdown(Vec<MdMatch>),
    Pdf(Vec<PdfMatch>),
}

impl FindMatches {
    pub fn len(&self) -> usize {
        match self {
            FindMatches::None => 0,
            FindMatches::Lines(v) => v.len(),
            FindMatches::Markdown(v) => v.len(),
            FindMatches::Pdf(v) => v.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Completed search result sent from a worker thread or produced synchronously.
#[derive(Clone, Debug, Default)]
pub struct FindResult {
    pub matches: FindMatches,
    pub capped: bool,
    pub invalid_regex: bool,
    /// When searching a truncated PDF text index, how many leading pages were indexed.
    pub pdf_truncated_pages: Option<usize>,
}

/// In-preview FindBar state stored on [`Lightbox`].
pub struct FindState {
    pub open: bool,
    pub query: TextEdit,
    pub case_sensitive: bool,
    pub regex: bool,
    pub matches: FindMatches,
    pub active: Option<usize>,
    pub capped: bool,
    pub invalid_regex: bool,
    pub pdf_truncated_pages: Option<usize>,
    pub searching: bool,
    pub version: u64,
    pub search_id: u64,
    pub pending_scroll: bool,
    latest_search: Arc<AtomicU64>,
}

impl Default for FindState {
    fn default() -> Self {
        Self {
            open: false,
            query: TextEdit::new(""),
            case_sensitive: false,
            regex: false,
            matches: FindMatches::None,
            active: None,
            capped: false,
            invalid_regex: false,
            pdf_truncated_pages: None,
            searching: false,
            version: 0,
            search_id: 0,
            pending_scroll: false,
            latest_search: Arc::new(AtomicU64::new(0)),
        }
    }
}

impl FindState {
    /// Cancels any in-flight search and drops current match results while keeping the query text
    /// and toggle flags (used when stepping between files or closing the bar).
    pub fn reset_results(&mut self) {
        let next = self.latest_search.fetch_add(1, Ordering::Relaxed) + 1;
        self.search_id = next;
        self.matches = FindMatches::None;
        self.active = None;
        self.capped = false;
        self.invalid_regex = false;
        self.pdf_truncated_pages = None;
        self.searching = false;
        self.pending_scroll = false;
        self.version = self.version.wrapping_add(1);
    }

    /// Builds `Markdown::highlights` entries for the current Markdown match list.
    pub fn markdown_highlights(&self) -> Vec<(Vec<Range<usize>>, Highlight)> {
        let FindMatches::Markdown(ms) = &self.matches else {
            return Vec::new();
        };
        ms.iter()
            .enumerate()
            .map(|(i, m)| {
                let hl = if self.active == Some(i) {
                    Highlight::current().key(ACTIVE_KEY)
                } else {
                    Highlight::new()
                };
                (m.ranges.clone(), hl)
            })
            .collect()
    }

    pub(super) fn apply_result(&mut self, result: FindResult) {
        self.searching = false;
        self.capped = result.capped;
        self.invalid_regex = result.invalid_regex;
        self.pdf_truncated_pages = result.pdf_truncated_pages;
        self.active = (!result.matches.is_empty()).then_some(0);
        self.matches = result.matches;
        self.pending_scroll = self.active.is_some();
        self.version = self.version.wrapping_add(1);
    }
}

/// Whether the currently previewed file supports `FindBar`.
pub fn can_find(lb: &Lightbox) -> bool {
    matches!(&lb.shown, Shown::Doc(_)) || matches!(&lb.shown, Shown::Pdf(doc) if doc.opened())
}

/// Opens (or re-focuses) the `FindBar`, selects its current query, and starts searching if needed.
pub fn open(s: &mut State, tx: &mut Tx) {
    let Some(lb) = &mut s.preview else { return };
    if !can_find(lb) {
        return;
    }
    let was_open = lb.find.open;
    lb.find.open = true;
    lb.find.query.anchor = 0;
    lb.find.query.focus = lb.find.query.text.len();
    tx.focus(INPUT_KEY, true);
    if !was_open {
        if let Shown::Pdf(doc) = &mut lb.shown {
            doc.request_text();
        }
        if !lb.find.query.text.is_empty() {
            run_search(s, Some(tx));
        }
    }
}

/// Closes the `FindBar`, cancels any running search, clears highlights, and returns focus to the
/// preview root.
pub fn close(s: &mut State, tx: &mut Tx) {
    let Some(lb) = &mut s.preview else { return };
    if !lb.find.open {
        return;
    }
    lb.find.open = false;
    lb.find.reset_results();
    tx.focus(image_zoom::KEY, false);
}

/// Called when the query text in `FindBar` changes.
pub fn changed(s: &mut State, tx: &mut Tx) {
    run_search(s, Some(tx));
}

/// Toggles case sensitivity and re-runs the search.
pub fn toggle_case(s: &mut State, tx: &mut Tx) {
    let Some(lb) = &mut s.preview else { return };
    lb.find.case_sensitive = !lb.find.case_sensitive;
    run_search(s, Some(tx));
}

/// Toggles regular expression mode and re-runs the search.
pub fn toggle_regex(s: &mut State, tx: &mut Tx) {
    let Some(lb) = &mut s.preview else { return };
    lb.find.regex = !lb.find.regex;
    run_search(s, Some(tx));
}

/// Steps to the next (`forward == true`) or previous (`forward == false`) match, wrapping around.
pub fn step(s: &mut State, forward: bool, tx: &mut Tx) {
    let Some(lb) = &mut s.preview else { return };
    let total = lb.find.matches.len();
    if total == 0 {
        return;
    }
    let next = match lb.find.active {
        Some(i) if forward => (i + 1) % total,
        Some(i) => (i + total - 1) % total,
        None if forward => 0,
        None => total - 1,
    };
    lb.find.active = Some(next);
    lb.find.version = lb.find.version.wrapping_add(1);
    lb.find.pending_scroll = true;
    scroll_to_active(s, tx);
}

/// Key interceptor inside `FindBar`'s query input: handles `Ctrl+F` (select all), `F3` (next),
/// and `Shift+F3` (previous).
pub fn input_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let m = ev.mods;
    if ev.is_command('f') && !m.alt {
        if let Some(lb) = &mut s.preview {
            lb.find.query.anchor = 0;
            lb.find.query.focus = lb.find.query.text.len();
        }
        tx.focus(INPUT_KEY, true);
        return true;
    }
    if ev.key == Key::Function(3) && !m.ctrl && !m.cmd && !m.alt && !m.logo {
        step(s, !m.shift, tx);
        return true;
    }
    false
}

/// Applies a background search result when it still belongs to the active preview and search id.
pub fn arrived(s: &mut State, seq: u64, search_id: u64, result: FindResult, tx: &mut Tx) {
    let Some(lb) = &mut s.preview else { return };
    if lb.seq != seq || !lb.find.open || lb.find.search_id != search_id {
        return;
    }
    lb.find.apply_result(result);
    if lb.find.pending_scroll {
        scroll_to_active(s, tx);
    }
}

/// Scrolls the preview viewport so the active match is centred (and horizontally visible for
/// zoomed PDFs).
pub fn scroll_to_active(s: &mut State, tx: &mut Tx) {
    let Some(lb) = &mut s.preview else { return };
    let Some(active) = lb.find.active else {
        lb.find.pending_scroll = false;
        return;
    };
    let seq = lb.seq;
    let level = lb.level;
    let pdf_zoom = lb.pdf_zoom;
    lb.find.pending_scroll = false;
    match (&lb.shown, &lb.find.matches) {
        (Shown::Doc(doc), FindMatches::Lines(ms)) => {
            if let Some(m) = ms.get(active) && !doc.is_markdown() && !doc.is_markdown_table() {
                tx.scroll_center_highlight_in(
                    preview_text::scroll_key(seq),
                    format!("{level}:{}", m.row),
                    ACTIVE_KEY,
                );
            }
        }
        (Shown::Doc(doc), FindMatches::Markdown(ms)) => {
            if let Some(m) = ms.get(active) {
                let scope = preview_text::scroll_key(seq);
                if doc.is_markdown_table()
                    && let Some(row_key) = &m.table_row_key
                {
                    tx.scroll_center_highlight_in(scope, row_key.clone(), ACTIVE_KEY);
                } else {
                    tx.scroll_center_in(scope, ACTIVE_KEY);
                }
            }
        }
        (Shown::Pdf(doc), FindMatches::Pdf(ms)) => {
            if let Some(m) = ms.get(active) {
                let (x_pdf, y_pdf) = m
                    .rects
                    .first()
                    .map_or((0.0, 0.0), |r| (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5));
                let key = preview_pdf::scroll_key(seq);
                tx.scroll_to_y(key.clone(), doc.scroll_y_for(m.page, y_pdf, pdf_zoom));
                if let Some(x) = doc.scroll_x_for(m.page, x_pdf, pdf_zoom) {
                    tx.scroll_to_x(key, x);
                }
            }
        }
        _ => {}
    }
}

/// Starts a search for the current query in the active preview (sync for small literal searches,
/// background thread with cooperative cancellation for large or regex searches).
pub fn run_search(s: &mut State, tx: Option<&mut Tx>) {
    let (seq, search_id, latest, query, case_sensitive, regex, job) = {
        let Some(lb) = &mut s.preview else { return };
        if !lb.find.open {
            return;
        }
        lb.find.reset_results();
        let query = lb.find.query.text.clone();
        if query.is_empty() {
            return;
        }
        let seq = lb.seq;
        let search_id = lb.find.search_id;
        let latest = lb.find.latest_search.clone();
        let case_sensitive = lb.find.case_sensitive;
        let regex = lb.find.regex;
        let job = match &mut lb.shown {
            Shown::Doc(doc) => {
                if doc.is_markdown() {
                    SearchJob::Markdown { text: doc.text().clone(), table: false }
                } else if doc.is_markdown_table() {
                    SearchJob::Markdown { text: doc.text().clone(), table: true }
                } else if let Some(rows) = doc.lines_rows() {
                    SearchJob::Lines { text: doc.text().clone(), rows: rows.clone() }
                } else {
                    return;
                }
            }
            Shown::Pdf(doc) => {
                if !doc.opened() {
                    return;
                }
                let Some(index) = doc.text_index().cloned() else {
                    doc.request_text();
                    lb.find.searching = true;
                    return;
                };
                SearchJob::Pdf { index, sizes: doc.sizes().to_vec() }
            }
            _ => return,
        };
        (seq, search_id, latest, query, case_sensitive, regex, job)
    };

    let run_sync = match &job {
        SearchJob::Lines { text, .. } => text.len() <= SYNC_SEARCH_BYTES && !regex,
        SearchJob::Markdown { text, .. } => text.len() <= SYNC_SEARCH_BYTES && !regex,
        SearchJob::Pdf { index, .. } => index.total_bytes <= SYNC_SEARCH_BYTES && !regex,
    };

    if run_sync {
        let result = execute_job(job, &query, case_sensitive, regex, &latest, search_id);
        let Some(lb) = &mut s.preview else { return };
        if lb.seq != seq || lb.find.search_id != search_id {
            return;
        }
        if let Some(res) = result {
            lb.find.apply_result(res);
            if let Some(tx) = tx
                && lb.find.pending_scroll
            {
                scroll_to_active(s, tx);
            }
        }
    } else {
        if let Some(lb) = &mut s.preview {
            lb.find.searching = true;
        }
        let doing = t!("preview.find_in_file");
        crate::background(s, move |emit| {
            let result = match crate::catch_panic(doing, || Ok(execute_job(job, &query, case_sensitive, regex, &latest, search_id))) {
                Ok(Some(res)) => res,
                Ok(None) => return,
                Err(_) => FindResult::default(),
            };
            emit(Msg::PreviewFind { seq, search_id, result });
        });
    }
}

pub(super) enum SearchJob {
    Lines { text: Arc<str>, rows: Arc<[Row]> },
    Markdown { text: Arc<str>, table: bool },
    Pdf { index: Arc<PdfTextIndex>, sizes: Vec<[f32; 2]> },
}

enum Matcher<'a> {
    Literal(&'a str),
    Regex(Regex),
}

fn compile_matcher(query: &str, case_sensitive: bool, regex: bool) -> Result<Matcher<'_>, ()> {
    if regex {
        RegexBuilder::new(query)
            .case_insensitive(!case_sensitive)
            .multi_line(true)
            .size_limit(REGEX_SIZE_LIMIT)
            .dfa_size_limit(REGEX_DFA_LIMIT)
            .build()
            .map(Matcher::Regex)
            .map_err(|_| ())
    } else if case_sensitive {
        Ok(Matcher::Literal(query))
    } else {
        RegexBuilder::new(&regex::escape(query))
            .case_insensitive(true)
            .size_limit(REGEX_SIZE_LIMIT)
            .dfa_size_limit(REGEX_DFA_LIMIT)
            .build()
            .map(Matcher::Regex)
            .map_err(|_| ())
    }
}

fn for_each_match(
    haystack: &str,
    matcher: &Matcher<'_>,
    mut emit: impl FnMut(Range<usize>) -> bool,
) {
    match matcher {
        Matcher::Literal(needle) => {
            for (at, _) in haystack.match_indices(needle) {
                if !emit(at..at + needle.len()) {
                    return;
                }
            }
        }
        Matcher::Regex(re) => {
            for m in re.find_iter(haystack) {
                if m.start() == m.end() {
                    continue;
                }
                if !emit(m.start()..m.end()) {
                    return;
                }
            }
        }
    }
}

fn cancelled(latest: &AtomicU64, search_id: u64) -> bool {
    latest.load(Ordering::Relaxed) != search_id
}

pub(super) fn execute_job(
    job: SearchJob,
    query: &str,
    case_sensitive: bool,
    regex: bool,
    latest: &AtomicU64,
    search_id: u64,
) -> Option<FindResult> {
    if cancelled(latest, search_id) {
        return None;
    }
    if let SearchJob::Markdown { text, table: false } = &job
        && !regex
    {
        return search_markdown(text, query, case_sensitive, false, false, &Matcher::Literal(query), latest, search_id);
    }
    let matcher = match compile_matcher(query, case_sensitive, regex) {
        Ok(m) => m,
        Err(()) => {
            return Some(FindResult {
                matches: FindMatches::None,
                capped: false,
                invalid_regex: regex,
                pdf_truncated_pages: None,
            });
        }
    };
    match job {
        SearchJob::Lines { text, rows } => search_lines(&text, &rows, &matcher, latest, search_id),
        SearchJob::Markdown { text, table } => {
            search_markdown(&text, query, case_sensitive, regex, table, &matcher, latest, search_id)
        }
        SearchJob::Pdf { index, sizes } => search_pdf(&index, &sizes, &matcher, latest, search_id),
    }
}

fn search_lines(
    text: &str,
    rows: &[Row],
    matcher: &Matcher<'_>,
    latest: &AtomicU64,
    search_id: u64,
) -> Option<FindResult> {
    let mut matches = Vec::new();
    let mut capped = false;
    let mut row_idx = 0usize;
    let mut aborted = false;
    let mut seen = 0usize;
    for_each_match(text, matcher, |r| {
        seen += 1;
        if seen.is_multiple_of(256) && cancelled(latest, search_id) {
            aborted = true;
            return false;
        }
        if matches.len() >= MAX_MATCHES {
            capped = true;
            return false;
        }
        while row_idx + 1 < rows.len() && (rows[row_idx].end as usize) <= r.start {
            row_idx += 1;
        }
        let target_row = if let Some(row) = rows.get(row_idx)
            && (row.start as usize) < r.end
            && (row.end as usize) > r.start
        {
            row_idx
        } else {
            let found = rows.partition_point(|row| (row.end as usize) <= r.start);
            found.min(rows.len().saturating_sub(1))
        };
        row_idx = target_row;
        matches.push(LineMatch { start: r.start, end: r.end, row: target_row });
        true
    });
    if aborted {
        return None;
    }
    Some(FindResult { matches: FindMatches::Lines(matches), capped, invalid_regex: false, pdf_truncated_pages: None })
}

fn table_row_key_for_steps(steps: &[TextStep]) -> Option<String> {
    match steps {
        [TextStep::Block(b), TextStep::Head, ..] => Some(format!("b{b}/th")),
        [TextStep::Block(b), TextStep::Row(r), ..] => Some(format!("b{b}/r{r}")),
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn search_markdown(
    text: &str,
    query: &str,
    case_sensitive: bool,
    regex: bool,
    table: bool,
    matcher: &Matcher<'_>,
    latest: &AtomicU64,
    search_id: u64,
) -> Option<FindResult> {
    if !regex && !table {
        let case = if case_sensitive { Case::Sensitive } else { Case::Insensitive };
        let mut raw = rune_kit::markdown::find(text, query, case);
        let capped = raw.len() > MAX_MATCHES;
        if capped {
            raw.truncate(MAX_MATCHES);
        }
        let matches = raw.into_iter().map(|ranges| MdMatch { ranges, table_row_key: None }).collect();
        return Some(FindResult { matches: FindMatches::Markdown(matches), capped, invalid_regex: false, pdf_truncated_pages: None });
    }
    let rendered = Rendered::new(text);
    let mut matches = Vec::new();
    let mut capped = false;
    let mut aborted = false;
    for (block_idx, vis) in rendered.texts().enumerate() {
        if block_idx.is_multiple_of(256) && cancelled(latest, search_id) {
            aborted = true;
            break;
        }
        let row_key = table.then(|| table_row_key_for_steps(rendered.place(block_idx))).flatten();
        for_each_match(vis, matcher, |r| {
            if matches.len() >= MAX_MATCHES {
                capped = true;
                return false;
            }
            let ranges = rendered.source_ranges(text, block_idx, r);
            if !ranges.is_empty() {
                matches.push(MdMatch { ranges, table_row_key: row_key.clone() });
            }
            true
        });
        if capped {
            break;
        }
    }
    if aborted {
        return None;
    }
    Some(FindResult { matches: FindMatches::Markdown(matches), capped, invalid_regex: false, pdf_truncated_pages: None })
}

fn search_pdf(
    index: &PdfTextIndex,
    sizes: &[[f32; 2]],
    matcher: &Matcher<'_>,
    latest: &AtomicU64,
    search_id: u64,
) -> Option<FindResult> {
    let mut matches = Vec::new();
    let mut capped = false;
    let mut aborted = false;
    for (page_idx, page) in index.pages.iter().enumerate() {
        if cancelled(latest, search_id) {
            aborted = true;
            break;
        }
        let Some(&page_size) = sizes.get(page_idx) else { continue };
        for_each_match(&page.text, matcher, |r| {
            if matches.len() >= MAX_MATCHES {
                capped = true;
                return false;
            }
            let rects = preview_pdf::match_rects(page, r, page_size);
            if !rects.is_empty() {
                matches.push(PdfMatch { page: page_idx, rects });
            }
            true
        });
        if capped {
            break;
        }
    }
    if aborted {
        return None;
    }
    Some(FindResult {
        matches: FindMatches::Pdf(matches),
        capped,
        invalid_regex: false,
        pdf_truncated_pages: index.truncated.then_some(index.indexed_pages),
    })
}

/// Returns `TextHighlight` ranges for a single line row (`start..end` in document text).
pub fn line_highlights(s: &State, start: usize, end: usize, k: &Kit) -> Vec<rune::TextHighlight> {
    let Some(lb) = &s.preview else { return Vec::new() };
    let FindMatches::Lines(ms) = &lb.find.matches else {
        return Vec::new();
    };
    if ms.is_empty() {
        return Vec::new();
    }
    let first = ms.partition_point(|m| m.end <= start);
    let mut out = Vec::new();
    for (offset, m) in ms[first..].iter().enumerate() {
        if m.start >= end {
            break;
        }
        let idx = first + offset;
        let rel_start = m.start.max(start) - start;
        let rel_end = m.end.min(end) - start;
        if rel_start < rel_end {
            let active = lb.find.active == Some(idx);
            let mut hl = k.find_highlight(rel_start..rel_end, active);
            if active && m.start >= start && m.start < end {
                hl = hl.key(ACTIVE_KEY);
            }
            out.push(hl);
        }
    }
    out
}

/// Returns highlight overlay rectangles for PDF `page_idx`.
pub fn pdf_highlights(s: &State, page_idx: usize) -> Vec<PdfHighlight> {
    let Some(lb) = &s.preview else { return Vec::new() };
    let FindMatches::Pdf(ms) = &lb.find.matches else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (i, m) in ms.iter().enumerate() {
        if m.page != page_idx {
            continue;
        }
        let active = lb.find.active == Some(i);
        for (ri, &rect) in m.rects.iter().enumerate() {
            out.push(PdfHighlight { rect, active, key_active: active && ri == 0 });
        }
    }
    out
}

/// Compact 24×24 toggle button inside `FindBar` (matching `transform_controls` styling).
fn toggle_btn(
    k: &Kit,
    key: &'static str,
    glyph: &'static rune::Icon,
    label: &'static str,
    on: bool,
    press: fn(&mut State, &mut Tx),
) -> El {
    super::lightbox::icon_toggle_btn(k, key, glyph, label, 6.0, 14.0, on, true, press)
}

/// Floating `FindBar` overlay positioned inside the top-right corner of the active text/PDF view.
pub fn bar(k: &Kit, lb: &Lightbox, window: [f32; 2]) -> El {
    let (area_x, area_w) = match &lb.shown {
        Shown::Doc(doc) => {
            let (sx, sw) = doc.sheet_bounds(wide(lb), window);
            (sx, (sw - GUTTER).max(BAR_MIN_W))
        }
        Shown::Pdf(doc) => {
            let (px, pw) = preview_pdf::area_bounds(window, doc.widest(), lb.pdf_zoom);
            (px, pw.max(BAR_MIN_W))
        }
        _ => (SIDE, (window[0] - 2.0 * SIDE).max(BAR_MIN_W)),
    };
    let max_w = if lb.find.pdf_truncated_pages.is_some() { 430.0 } else { BAR_MAX_W };
    let bar_w = max_w.min((area_w - 2.0 * BAR_MARGIN).max(BAR_MIN_W)).min((window[0] - 2.0 * SIDE).max(BAR_MIN_W));
    let x = (area_x + area_w - BAR_MARGIN - bar_w).clamp(SIDE, (window[0] - SIDE - bar_w).max(SIDE));

    let total = lb.find.matches.len();
    let mut fk = k.clone();
    fk.c.surface_raised = ui::popup_fill(k);

    let mut fb = FindBar::new(&lb.find.query)
        .appearance(FindBarAppearance::Floating)
        .control_size(ControlSize::Small)
        .width(Some(bar_w))
        .key(BAR_KEY)
        .input_key(INPUT_KEY)
        .label(t!("preview.find_in_file"))
        .placeholder(t!("preview.find_placeholder"))
        .previous_label(t!("rune.previous_match"))
        .previous_shortcut("shift+f3")
        .next_label(t!("rune.next_match"))
        .next_shortcut("f3")
        .close_label(t!("rune.close"))
        .close_shortcut("escape")
        .option(toggle_btn(
            k,
            "preview-find-case",
            &icons::CASE_SENSITIVE,
            t!("preview.find_match_case"),
            lb.find.case_sensitive,
            toggle_case,
        ))
        .option(toggle_btn(
            k,
            "preview-find-regex",
            &icons::REGEX,
            t!("preview.find_regex"),
            lb.find.regex,
            toggle_regex,
        ))
        .on_edit_opt(|s: &mut State| s.preview.as_mut().map(|lb| &mut lb.find.query))
        .on_change(changed)
        .on_step(step)
        .on_close(close)
        .on_key(input_key);

    if lb.find.invalid_regex {
        fk.c.text_muted = k.c.danger.fg;
        fb = fb.matches(None, 0).status_text(t!("preview.find_invalid_regex"));
    } else if lb.find.searching {
        fb = fb.matches(None, 0).status_text(t!("preview.find_searching"));
    } else if let Some(pages) = lb.find.pdf_truncated_pages
        && !lb.find.query.text.is_empty()
    {
        if total == 0 {
            fb = fb.matches(None, 0).status_text(tn!("preview.find_pdf_truncated_none", pages));
        } else if lb.find.capped {
            let at = lb.find.active.map_or(0, |i| i + 1);
            fb = fb
                .matches(lb.find.active, total)
                .status_text(tn!("preview.find_pdf_truncated_capped", pages, at, total = MAX_MATCHES));
        } else {
            let at = lb.find.active.map_or(0, |i| i + 1);
            fb = fb
                .matches(lb.find.active, total)
                .status_text(tn!("preview.find_pdf_truncated_count", pages, at, total));
        }
    } else if lb.find.capped && total > 0 {
        let at = lb.find.active.map_or(0, |i| i + 1);
        fb = fb
            .matches(lb.find.active, total)
            .status_text(tr!("preview.find_count_capped", at, total = MAX_MATCHES));
    } else {
        fb = fb.matches(lb.find.active, total);
    }

    row()
        .key("preview-find-wrap")
        .absolute(x, BAR_TOP)
        .on_background_press(|_: &mut State| {})
        .child(fb.build(&fk))
}

/// Helper for headless snapshot scenes: opens FindBar with `query`.
pub fn scene_open(s: &mut State, query: &str, case_sensitive: bool, regex: bool) {
    let Some(lb) = &mut s.preview else { return };
    lb.find.open = true;
    lb.find.query = TextEdit::new(query);
    lb.find.case_sensitive = case_sensitive;
    lb.find.regex = regex;
}
