//! Native printing from Quick Preview for ready images, opened PDFs, and text documents via
//! [`rune::PrintJob`].

use std::sync::atomic::{AtomicU64, Ordering};

use openexplorer_i18n::{t, tr};
use rune::{PrintJob, PrintOutcome, PrintPage};

use super::{Lightbox, Shown, active_image};
use crate::model::shown;
#[cfg(not(target_os = "macos"))]
use crate::Msg;
use crate::State;

/// Monotonic ID of the newest print job started, so a late cancellation of an older job never
/// clears the `"Opening print dialog…"` status of a newer one.
static LATEST_PRINT_ID: AtomicU64 = AtomicU64::new(0);

/// Whether the active preview item can be printed right now.
///
/// Matches `rune-shell` (`e6e2dfd5`): HTML (used for text/code/Markdown documents) is supported
/// on Windows and macOS, while Linux unconditionally returns `PrintOutcome::Unsupported` for HTML.
pub fn can_print(lb: &Lightbox) -> bool {
    match &lb.shown {
        Shown::Image(image) => image.is_ready() && image.error().is_none(),
        Shown::Pdf(doc) => doc.opened(),
        Shown::Doc(_) => cfg!(any(target_os = "windows", target_os = "macos")),
        Shown::Loading | Shown::Shell(_) | Shown::Media(_) | Shown::Office(_) | Shown::Failed(_) => false,
    }
}

/// Escapes HTML special characters so untrusted filenames and text content render literally.
pub(crate) fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// Wraps plain text, code, or Markdown source in a clean printable UTF-8 HTML document.
pub(crate) fn build_text_print_html(title: &str, content: &str) -> String {
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{}</title>\
         <style>body{{margin:0;padding:0;color:#111;background:#fff;}}\
         pre{{margin:0;white-space:pre-wrap;word-break:break-word;\
         font-family:ui-monospace,Consolas,Menlo,monospace;font-size:10pt;line-height:1.45;}}</style>\
         </head><body><pre>{}</pre></body></html>",
        escape_html(title),
        escape_html(content),
    )
}

/// Builds a validated [`PrintJob`] for the currently displayed preview item.
pub(crate) fn build_print_job(lb: &Lightbox) -> Result<PrintJob, String> {
    let job_name = shown(&lb.items[lb.at].name);
    match &lb.shown {
        Shown::Image(image) if image.is_ready() && image.error().is_none() => {
            let active = active_image(lb, image);
            let page = PrintPage::from_pixels(active.pixels()).map_err(|e| e.to_string())?;
            Ok(PrintJob::raster_pages(vec![page]).job_name(job_name))
        }
        Shown::Pdf(doc) if doc.opened() => Ok(PrintJob::pdf(doc.raw_bytes().to_vec()).job_name(job_name)),
        Shown::Doc(doc) => Ok(PrintJob::html(build_text_print_html(&job_name, doc.raw_text())).job_name(job_name)),
        _ => Err(t!("preview.print_unsupported").into()),
    }
}

/// Prints the active Quick Preview item through the native OS print dialog.
///
/// On macOS, AppKit's `NSPrintOperation` must run on the main thread. On Windows and Linux,
/// printing blocks on the native dialog / spooler and runs on a background thread.
pub fn print_current(s: &mut State) {
    let Some(lb) = s.preview.as_ref() else { return };
    if !can_print(lb) {
        return;
    }
    let print_id = LATEST_PRINT_ID.fetch_add(1, Ordering::Relaxed) + 1;
    let job = match build_print_job(lb) {
        Ok(job) => job,
        Err(why) => {
            crate::fail(s, why);
            return;
        }
    };
    if cfg!(test) || rune::is_headless() || crate::in_scene() {
        let result = job.prepare().map(|_| PrintOutcome::Unsupported).map_err(|e| e.to_string());
        printed(s, print_id, result);
        return;
    }
    #[cfg(target_os = "macos")]
    {
        let result = job.print().map_err(|e| e.to_string());
        printed(s, print_id, result);
    }
    #[cfg(not(target_os = "macos"))]
    {
        s.status = t!("preview.printing").into();
        let doing = t!("preview.print");
        crate::background(s, move |emit| {
            let result = crate::catch_panic(doing, || job.print().map_err(|e| e.to_string()));
            emit(Msg::PreviewPrinted { seq: print_id, result });
        });
    }
}

/// Applies the outcome of a Quick Preview print job ([`Msg::PreviewPrinted`]).
pub fn printed(s: &mut State, seq: u64, result: Result<PrintOutcome, String>) {
    let is_latest = seq == LATEST_PRINT_ID.load(Ordering::Relaxed);
    match result {
        Ok(PrintOutcome::Submitted) => {
            s.status = t!("preview.print_sent").into();
        }
        Ok(PrintOutcome::Cancelled) => {
            if is_latest && s.status == t!("preview.printing") {
                s.status.clear();
            }
        }
        Ok(PrintOutcome::Unsupported) => {
            if is_latest {
                crate::fail(s, t!("preview.print_unsupported").into());
            }
        }
        Err(error) => {
            crate::fail(s, tr!("preview.print_error", error));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rune::{ImageCache, Key, KeyEvent, Mods, Tx};

    use super::*;
    use crate::model::{Entry, Location, Pane, Space};
    use crate::{State, init, preview, preview_pdf, preview_text, ui};

    fn entry(name: &str) -> Entry {
        let is_dir = !name.contains('.');
        Entry {
            id: name.to_string(),
            name: name.to_string(),
            is_dir,
            size: Some(1),
            modified: None,
            target: None,
            mime: None,
            md5: None,
            starred: false,
            drive_origin: None,
        }
    }

    fn state_on(list: &[&str], cursor: &str) -> State {
        let mut s = init();
        s.panes[0] = Pane::new(Location::Mock(Vec::new()));
        s.panes[0].set_entries(Ok(list.iter().map(|n| entry(n)).collect()));
        s.panes[0].cursor = Some(cursor.into());
        s.panes[0].selected = [cursor.to_string()].into();
        s
    }

    #[test]
    fn preview_print_visibility_html_escape_and_jobs() {
        assert_eq!(escape_html("<a&b\"'c>"), "&lt;a&amp;b&quot;&#39;c&gt;");
        let html = build_text_print_html("a<b.txt", "<script>alert('x')</script>");
        assert!(html.contains("&lt;script&gt;alert(&#39;x&#39;)&lt;/script&gt;"));
        assert!(html.contains("<title>a&lt;b.txt</title>"));

        let mut s = state_on(&["photo.png", "notes.txt", "doc.pdf", "song.mp3"], "photo.png");
        s.previews.start(ImageCache::new(Arc::new(|| {})));
        assert!(preview::open(&mut s, 0));

        // Loading state is not printable.
        s.preview.as_mut().unwrap().shown = Shown::Loading;
        assert!(!can_print(s.preview.as_ref().unwrap()));

        // Failed state is not printable.
        s.preview.as_mut().unwrap().shown = Shown::Failed("err".into());
        assert!(!can_print(s.preview.as_ref().unwrap()));

        // Ready image (local or cloud) is printable and builds a valid raster print job.
        let img = s.previews.images.as_ref().unwrap().rgba(2, 2, vec![255; 16]);
        for loc in [Location::Local(crate::test_path("tmp")), Location::drive("ana@example.com", Space::MyDrive)] {
            let lb = s.preview.as_mut().unwrap();
            lb.loc = loc;
            lb.shown = Shown::Image(img.clone());
            assert!(can_print(lb));
            let job = build_print_job(lb).expect("image print job");
            assert!(job.prepare().is_ok());
        }

        // Text doc is printable on Windows and macOS only (Linux rune-shell lacks HTML printing).
        let doc = preview_text::prepare(b"hello <world>".to_vec(), preview_text::Form::Plain, None).unwrap();
        let lb = s.preview.as_mut().unwrap();
        lb.at = 1;
        lb.shown = Shown::Doc(doc);
        let expect_doc_print = cfg!(any(target_os = "windows", target_os = "macos"));
        assert_eq!(can_print(lb), expect_doc_print);
        if expect_doc_print {
            let job = build_print_job(lb).expect("text print job");
            assert!(job.prepare().is_ok());

            // Ctrl+P / Cmd+P triggers printing synchronously in tests and sets print_unsupported status.
            let ev = KeyEvent { key: Key::Command('p'), mods: Mods { cmd: true, ..Mods::default() } };
            assert!(preview::key(&mut s, &ev, &mut Tx::default()));
            assert_eq!(s.status, t!("preview.print_unsupported"));
        }

        // PDF: unopened is not printable; opened is printable and builds a valid PDF print job.
        let seq = s.preview.as_ref().unwrap().seq;
        let pdf_doc = preview_pdf::open(&s, seq, b"%PDF-1.4\n%%EOF\n".to_vec());
        let lb = s.preview.as_mut().unwrap();
        lb.at = 2;
        lb.shown = Shown::Pdf(Box::new(pdf_doc));
        assert!(!can_print(lb));
        if let Shown::Pdf(d) = &mut lb.shown {
            let _ = d.arrived(preview_pdf::Got::Opened(Ok(vec![[612.0, 792.0]])), s.previews.images.as_ref().unwrap());
        }
        assert!(can_print(lb));
        let job = build_print_job(lb).expect("pdf print job");
        assert!(job.prepare().is_ok());

        // Outcome handling (including stale cancel not clearing a newer job's status).
        let latest = LATEST_PRINT_ID.fetch_add(1, Ordering::Relaxed) + 1;
        s.status = t!("preview.printing").into();
        printed(&mut s, latest - 1, Ok(PrintOutcome::Cancelled));
        assert_eq!(s.status, t!("preview.printing"));
        printed(&mut s, latest, Ok(PrintOutcome::Cancelled));
        assert!(s.status.is_empty());
        printed(&mut s, latest, Ok(PrintOutcome::Submitted));
        assert_eq!(s.status, t!("preview.print_sent"));
        printed(&mut s, latest, Err("offline".into()));
        assert_eq!(s.status, tr!("preview.print_error", error = "offline"));
    }

    #[test]
    fn preview_header_shows_print_button_only_when_printable() {
        let mut s = state_on(&["notes.txt"], "notes.txt");
        s.previews.start(ImageCache::new(Arc::new(|| {})));
        assert!(preview::open(&mut s, 0));
        s.preview.as_mut().unwrap().shown = Shown::Loading;

        let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
        rt.frame(1.0 / 60.0);
        assert!(rt.find("image-preview-print").is_none(), "loading preview must omit print button");

        let doc = preview_text::prepare(b"hello".to_vec(), preview_text::Form::Plain, None).unwrap();
        rt.state.preview.as_mut().unwrap().shown = Shown::Doc(doc);
        rt.frame(1.0 / 60.0);
        let expect_doc_print = cfg!(any(target_os = "windows", target_os = "macos"));
        assert_eq!(rt.find("image-preview-print").is_some(), expect_doc_print, "text preview print button must match platform HTML support");

        rt.state.preview.as_mut().unwrap().shown = Shown::Failed("err".into());
        rt.frame(1.0 / 60.0);
        assert!(rt.find("image-preview-print").is_none(), "failed preview must omit print button");
    }
}
