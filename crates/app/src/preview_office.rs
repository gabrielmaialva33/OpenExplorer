//! Native macOS Quick Look preview for `.docx`, `.xlsx`, and `.pages` files (`Space` in a pane),
//! plus cross-platform host adapter hooks for Windows Shell `IPreviewHandler` (`win_preview.rs`).
//!
//! On macOS, [`OfficePreview`] hosts a system `QLPreviewView` (loaded at runtime from
//! `QuickLookUI.framework`) inside a [`rune::NativeView`] container, attaching once per previewed
//! item and tearing down `QLPreviewView` deterministically before any downloaded temporary file is
//! deleted. On Windows, [`win_preview::WinPreviewHost`] plugs into [`AttachedHost`] /
//! [`register_windows_backend`] (wired in M7/M3-UI once `main.rs` declares `mod win_preview;`)
//! while [`is_supported`] keeps built-in `Image`/`Doc`/`Pdf`/`Media` viewer precedence intact.
//! On Linux (or unregistered hosts), [`OfficePreview::attach_once`] returns the localized
//! unavailable error.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};

use openexplorer_i18n::{t, tr};
use rune::{NativeView, Waker};

use crate::model::Entry;

/// Maximum remote file size downloaded for Quick Look preview (matches [`crate::preview::CAP`]).
pub const CAP: u64 = crate::preview::CAP;

/// Whether native Quick Look Office preview is supported on this operating system.
pub const fn is_supported() -> bool {
    cfg!(target_os = "macos")
}

/// Whether `e` is a previewable Office document (`.docx`, `.xlsx`, or single-file `.pages`).
///
/// Package directories (such as legacy `.pages` bundle folders) and virtual Google Docs items are
/// excluded via `!e.is_dir` and the Google Apps MIME check.
pub fn is_office_entry(e: &Entry) -> bool {
    if e.is_dir || e.mime.as_deref().is_some_and(|m| m.starts_with("application/vnd.google-apps.")) {
        return false;
    }
    let mut buf = [0u8; 8];
    matches!(e.ext_ascii_lower(&mut buf), Some("docx" | "xlsx" | "pages"))
}

/// RAII temporary file for a remote (Drive or server) Office document up to [`CAP`].
///
/// Dropping this value removes the underlying file from [`std::env::temp_dir`].
#[derive(Debug)]
pub struct TempOfficeFile {
    path: PathBuf,
}

impl TempOfficeFile {
    /// Deterministic unique temporary path for process `pid` and preview request `seq`.
    pub fn temp_path(seq: u64, ext: &str) -> PathBuf {
        let clean: String = ext.trim_start_matches('.').chars().filter(char::is_ascii_alphanumeric).collect();
        let suffix = if clean.is_empty() { "tmp" } else { clean.as_str() };
        std::env::temp_dir().join(format!("openexplorer-office-{}-{}.{}", std::process::id(), seq, suffix))
    }

    /// Writes `bytes` (at most [`CAP`]) to a unique temporary file for preview `seq`.
    pub fn write(seq: u64, ext: &str, bytes: &[u8]) -> Result<Self, String> {
        Self::write_with_cap(seq, ext, bytes, CAP)
    }

    fn write_with_cap(seq: u64, ext: &str, bytes: &[u8], cap: u64) -> Result<Self, String> {
        if bytes.len() as u64 > cap {
            return Err(crate::preview::too_large(cap));
        }
        let path = Self::temp_path(seq, ext);
        std::fs::write(&path, bytes).map_err(|e| tr!("common.couldnt_write_the_file_error", error = e))?;
        Ok(Self { path })
    }

    /// Path to the temporary file on disk.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempOfficeFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Backing file for [`OfficePreview`]: either an existing local file or an owned [`TempOfficeFile`].
#[derive(Debug)]
pub enum OfficeSource {
    Local(PathBuf),
    Temp(TempOfficeFile),
}

impl OfficeSource {
    /// Filesystem path passed to Quick Look.
    pub fn path(&self) -> &Path {
        match self {
            Self::Local(path) => path,
            Self::Temp(temp) => temp.path(),
        }
    }
}

/// Platform-hosted native preview attachment (`QLPreviewView` on macOS, `WinPreviewHost` on Windows).
pub(crate) trait AttachedHost {
    fn detach(&mut self);

    fn set_visible(&self, _visible: bool) {}

    fn sync_rect(&self) {}

    fn status_error(&self) -> Option<String> {
        None
    }

    fn is_pending(&self) -> bool {
        false
    }
}

/// Platform backend creating an [`AttachedHost`] inside `view` for local or temporary `path`.
pub(crate) trait HostBackend {
    fn attach(&self, view: &NativeView, path: &Path) -> Result<Box<dyn AttachedHost>, String>;

    fn attach_with_waker(
        &self,
        view: &NativeView,
        path: &Path,
        _waker: Option<Waker>,
    ) -> Result<Box<dyn AttachedHost>, String> {
        self.attach(view, path)
    }
}

#[cfg(windows)]
type WindowsAttachFn = fn(&NativeView, &Path, Option<Waker>) -> Result<Box<dyn AttachedHost>, String>;

#[cfg(windows)]
static WINDOWS_BACKEND: std::sync::OnceLock<WindowsAttachFn> = std::sync::OnceLock::new();

/// Registers the Windows Shell preview handler adapter (e.g. `win_preview::WinPreviewHost`) so
/// [`OfficePreview::new`] dispatches to it without coupling `preview_office.rs` before `main.rs`
/// wires `mod win_preview;`.
#[cfg(windows)]
#[allow(dead_code)]
pub(crate) fn register_windows_backend(attach: WindowsAttachFn) {
    let _ = WINDOWS_BACKEND.set(attach);
}

#[cfg(windows)]
struct WindowsHookBackend;

#[cfg(windows)]
impl HostBackend for WindowsHookBackend {
    fn attach(&self, view: &NativeView, path: &Path) -> Result<Box<dyn AttachedHost>, String> {
        self.attach_with_waker(view, path, None)
    }

    fn attach_with_waker(
        &self,
        view: &NativeView,
        path: &Path,
        waker: Option<Waker>,
    ) -> Result<Box<dyn AttachedHost>, String> {
        if let Some(attach_fn) = WINDOWS_BACKEND.get() {
            attach_fn(view, path, waker)
        } else {
            Err(t!("preview.office_unavailable").into())
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
struct UnavailableBackend;

#[cfg(not(any(target_os = "macos", windows)))]
impl HostBackend for UnavailableBackend {
    fn attach(&self, _view: &NativeView, _path: &Path) -> Result<Box<dyn AttachedHost>, String> {
        Err(t!("preview.office_unavailable").into())
    }
}

fn default_backend() -> Box<dyn HostBackend> {
    #[cfg(target_os = "macos")]
    {
        Box::new(mac::MacQuickLook)
    }
    #[cfg(windows)]
    {
        // M7 / M3-UI wires `win_preview::attach_office_host` via `register_windows_backend(...)`
        // once `main.rs` declares `mod win_preview;`.
        Box::new(WindowsHookBackend)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        Box::new(UnavailableBackend)
    }
}

/// Hosted native Quick Look preview for a `.docx`, `.xlsx`, or `.pages` file.
pub struct OfficePreview {
    view: NativeView,
    source: Option<OfficeSource>,
    waker: Option<Waker>,
    attached: Cell<bool>,
    attached_host: RefCell<Option<Box<dyn AttachedHost>>>,
    backend: Box<dyn HostBackend>,
}

impl OfficePreview {
    /// Creates a new unattached [`OfficePreview`] backed by `source`.
    pub fn new(source: OfficeSource) -> Self {
        Self::with_backend(source, default_backend())
    }

    /// Attaches an optional UI [`Waker`] notified when async host readiness/error status updates.
    #[allow(dead_code)]
    pub fn with_waker(mut self, waker: Option<Waker>) -> Self {
        self.waker = waker;
        self
    }

    /// Creates a new unattached [`OfficePreview`] backed by `source` and an explicit backend.
    #[allow(dead_code)]
    pub(crate) fn with_host_backend(source: OfficeSource, backend: Box<dyn HostBackend>) -> Self {
        Self::with_backend(source, backend)
    }

    fn with_backend(source: OfficeSource, backend: Box<dyn HostBackend>) -> Self {
        Self {
            view: NativeView::new(),
            source: Some(source),
            waker: None,
            attached: Cell::new(false),
            attached_host: RefCell::new(None),
            backend,
        }
    }

    /// Rune native-view slot rendered by `preview::layer`.
    pub fn view(&self) -> &NativeView {
        &self.view
    }

    /// Path of the backing file, if still alive.
    pub fn path(&self) -> Option<&Path> {
        self.source.as_ref().map(OfficeSource::path)
    }

    /// Whether the native Quick Look subview has already been attached to [`Self::view`].
    #[cfg(test)]
    pub fn is_attached(&self) -> bool {
        self.attached.get()
    }

    /// Attaches the native `QLPreviewView` to [`Self::view`] at most once.
    ///
    /// Subsequent calls while attached return `Ok(())` immediately without allocating or sending
    /// Objective-C messages.
    pub fn attach_once(&self) -> Result<(), String> {
        if self.attached.get() {
            return Ok(());
        }
        let Some(path) = self.path() else {
            return Err(t!("preview.office_unavailable").into());
        };
        let host = self.backend.attach_with_waker(&self.view, path, self.waker.clone())?;
        *self.attached_host.borrow_mut() = Some(host);
        self.attached.set(true);
        Ok(())
    }

    /// Shows or hides an attached native host without unloading it (used when overlays open).
    #[allow(dead_code)]
    pub fn set_visible(&self, visible: bool) {
        if let Some(host) = self.attached_host.borrow().as_ref() {
            host.set_visible(visible);
        }
    }

    /// Syncs attached host geometry with its [`NativeView`] container bounds.
    #[allow(dead_code)]
    pub fn sync_rect(&self) {
        if let Some(host) = self.attached_host.borrow().as_ref() {
            host.sync_rect();
        }
    }

    /// Returns an asynchronous host failure message if loading failed.
    #[allow(dead_code)]
    pub fn status_error(&self) -> Option<String> {
        self.attached_host
            .borrow()
            .as_ref()
            .and_then(|host| host.status_error())
    }

    /// Whether an asynchronous native preview handler is still loading.
    #[allow(dead_code)]
    pub fn is_pending(&self) -> bool {
        self.attached_host
            .borrow()
            .as_ref()
            .is_some_and(|host| host.is_pending())
    }

    /// Deterministically tears down the hosted Quick Look view before dropping [`TempOfficeFile`].
    pub fn cleanup(&mut self) {
        let host = self.attached_host.borrow_mut().take();
        if let Some(mut host) = host {
            host.detach();
        }
        self.attached.set(false);
        let _ = self.source.take();
    }
}

impl Drop for OfficePreview {
    fn drop(&mut self) {
        self.cleanup();
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::path::Path;
    use std::sync::OnceLock;

    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_app_kit::{NSAutoresizingMaskOptions, NSView};
    use objc2_foundation::{NSString, NSURL};
    use openexplorer_i18n::t;
    use rune::NativeView;
    use rune::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    use super::{AttachedHost, HostBackend};

    pub(super) struct MacQuickLook;

    struct MacAttached(Option<Retained<NSView>>);

    impl AttachedHost for MacAttached {
        fn detach(&mut self) {
            if let Some(ql_view) = self.0.take() {
                // SAFETY: `ql_view` is a live retained `QLPreviewView` (`NSView` subclass) on
                // the AppKit main thread. Clear `previewItem` and close before removing from its
                // superview and dropping the retained view so Quick Look stops reading before any
                // temporary file is removed.
                unsafe {
                    let nil: *const AnyObject = std::ptr::null();
                    let _: () = msg_send![&*ql_view, setPreviewItem: nil];
                    let _: () = msg_send![&*ql_view, close];
                }
                ql_view.removeFromSuperview();
                drop(ql_view);
            }
        }
    }

    fn quicklook_view_class() -> Option<&'static AnyClass> {
        static LOADED: OnceLock<()> = OnceLock::new();
        LOADED.get_or_init(|| {
            // SAFETY: Static NUL-terminated path to the system QuickLookUI framework; keeping
            // the loaded framework handle open for the process lifetime is intentional.
            unsafe {
                let _ = libc::dlopen(
                    c"/System/Library/Frameworks/QuickLookUI.framework/QuickLookUI".as_ptr(),
                    libc::RTLD_LAZY | libc::RTLD_LOCAL,
                );
            }
        });
        AnyClass::get(c"QLPreviewView")
    }

    impl HostBackend for MacQuickLook {
        fn attach(&self, view: &NativeView, path: &Path) -> Result<Box<dyn AttachedHost>, String> {
            let unavailable = || t!("preview.office_unavailable").to_string();
            let container: Retained<NSView> = {
                let handle = view.window_handle().map_err(|_| unavailable())?;
                let ns_view_ptr = match handle.as_raw() {
                    RawWindowHandle::AppKit(h) => h.ns_view.as_ptr().cast::<NSView>(),
                    _ => return Err(unavailable()),
                };
                // SAFETY: `handle` borrows `view`, which holds a live `NSView` container on the
                // AppKit main thread while `window_handle()` succeeded.
                unsafe { Retained::retain(ns_view_ptr) }.ok_or_else(unavailable)?
            };

            let cls = quicklook_view_class().ok_or_else(unavailable)?;
            let bounds = container.bounds();

            // SAFETY: `cls` is `QLPreviewView` (an `NSView` subclass) resolved from
            // `QuickLookUI.framework` on the main thread; `alloc` + `initWithFrame:` returns an
            // owning `+1` reference or `NULL`.
            let ql_view: Retained<NSView> = unsafe {
                let alloc: *mut AnyObject = msg_send![cls, alloc];
                if alloc.is_null() {
                    return Err(unavailable());
                }
                let raw: *mut AnyObject = msg_send![alloc, initWithFrame: bounds];
                Retained::from_raw(raw.cast::<NSView>()).ok_or_else(unavailable)?
            };

            ql_view.setAutoresizingMask(
                NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
            );
            container.addSubview(&ql_view);

            let path_str = path.to_string_lossy();
            let ns_path = NSString::from_str(&path_str);
            let url = NSURL::fileURLWithPath(&ns_path);
            // SAFETY: `ql_view` is a live `QLPreviewView` on the main thread and `url` is a valid
            // `NSURL` conforming to `QLPreviewItem`.
            unsafe {
                let _: () = msg_send![&*ql_view, setPreviewItem: &*url];
            }

            Ok(Box::new(MacAttached(Some(ql_view))))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::*;

    fn entry(name: &str, is_dir: bool) -> Entry {
        Entry {
            id: name.to_string(),
            name: name.to_string(),
            is_dir,
            size: Some(1024),
            modified: None,
            target: None,
            mime: None,
            md5: None,
            starred: false,
            drive_origin: None,
        }
    }

    #[derive(Default)]
    struct LifecycleLog {
        events: RefCell<Vec<&'static str>>,
        attach_calls: Cell<usize>,
        temp_existed_at_detach: Cell<Option<bool>>,
    }

    struct MockBackend {
        log: Rc<LifecycleLog>,
        watch_path: PathBuf,
    }

    struct MockAttached {
        log: Rc<LifecycleLog>,
        watch_path: PathBuf,
    }

    impl HostBackend for MockBackend {
        fn attach(&self, _view: &NativeView, _path: &Path) -> Result<Box<dyn AttachedHost>, String> {
            self.log.attach_calls.set(self.log.attach_calls.get() + 1);
            self.log.events.borrow_mut().push("attach");
            Ok(Box::new(MockAttached {
                log: Rc::clone(&self.log),
                watch_path: self.watch_path.clone(),
            }))
        }
    }

    impl AttachedHost for MockAttached {
        fn detach(&mut self) {
            // The backing temp file MUST still exist while Quick Look detaches.
            self.log.temp_existed_at_detach.set(Some(self.watch_path.exists()));
            let mut events = self.log.events.borrow_mut();
            events.push("set_preview_item_nil");
            events.push("close");
            events.push("remove_from_superview");
            events.push("drop_view");
        }
    }

    #[test]
    fn is_supported_matches_macos_target() {
        assert_eq!(is_supported(), cfg!(target_os = "macos"));
        assert_eq!(CAP, 64 << 20);
    }

    #[test]
    fn office_entries_match_only_non_dir_docx_xlsx_pages() {
        for ok in ["report.docx", "REPORT.DOCX", "sheet.xlsx", "Budget.XlSx", "deck.pages", "Deck.PAGES"] {
            assert!(is_office_entry(&entry(ok, false)), "{ok} should match");
        }
        // Legacy `.pages` bundle directories and folders named like Office files must be excluded.
        for dir in ["legacy.pages", "folder.docx", "folder.xlsx"] {
            assert!(!is_office_entry(&entry(dir, true)), "{dir} directory must be rejected");
        }
        for other in ["old.doc", "old.xls", "slides.pptx", "doc.pdf", "notes.txt", "photo.png", ".docx", "pages"] {
            assert!(!is_office_entry(&entry(other, false)), "{other} should not match");
        }
        let gdoc = Entry {
            mime: Some("application/vnd.google-apps.document".into()),
            ..entry("Cloud.docx", false)
        };
        assert!(!is_office_entry(&gdoc), "virtual Google Docs must not match");
    }

    #[test]
    fn temp_office_file_respects_cap_and_removes_file_on_drop() {
        let Err(why) = TempOfficeFile::write_with_cap(1, "docx", &[1, 2, 3], 2) else {
            panic!("oversized payload must fail");
        };
        assert_eq!(why, crate::preview::too_large(2));

        let temp = TempOfficeFile::write(99_001, "docx", b"office-bytes").unwrap();
        let path = temp.path().to_path_buf();
        assert!(path.starts_with(std::env::temp_dir()));
        assert_eq!(
            path.file_name().and_then(|n| n.to_str()),
            Some(format!("openexplorer-office-{}-99001.docx", std::process::id()).as_str())
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"office-bytes");
        drop(temp);
        assert!(!path.exists(), "Drop must remove temporary office file");
    }

    #[test]
    fn attach_once_allocates_once_and_cleanup_precedes_temp_file_drop() {
        let temp = TempOfficeFile::write(99_002, "xlsx", b"xlsx-bytes").unwrap();
        let path = temp.path().to_path_buf();
        let log = Rc::new(LifecycleLog::default());
        let backend = Box::new(MockBackend {
            log: Rc::clone(&log),
            watch_path: path.clone(),
        });
        let mut preview = OfficePreview::with_backend(OfficeSource::Temp(temp), backend);

        assert!(!preview.is_attached());
        assert_eq!(preview.path(), Some(path.as_path()));
        preview.attach_once().unwrap();
        assert!(preview.is_attached());
        // Second call (next frame) must be an immediate no-op.
        preview.attach_once().unwrap();
        assert_eq!(log.attach_calls.get(), 1);
        assert!(path.exists());

        preview.cleanup();
        assert!(!preview.is_attached());
        assert!(preview.path().is_none());
        assert_eq!(log.temp_existed_at_detach.get(), Some(true), "QLPreviewView teardown must happen before TempOfficeFile drop");
        assert!(!path.exists(), "TempOfficeFile must be deleted after view cleanup");
        assert_eq!(
            log.events.borrow().as_slice(),
            ["attach", "set_preview_item_nil", "close", "remove_from_superview", "drop_view"]
        );

        // Idempotent Drop after cleanup does not run detach twice.
        drop(preview);
        assert_eq!(
            log.events.borrow().as_slice(),
            ["attach", "set_preview_item_nil", "close", "remove_from_superview", "drop_view"]
        );
    }

    #[test]
    fn drop_runs_deterministic_cleanup_before_temp_drop() {
        let temp = TempOfficeFile::write(99_003, "pages", b"pages-bytes").unwrap();
        let path = temp.path().to_path_buf();
        let log = Rc::new(LifecycleLog::default());
        let backend = Box::new(MockBackend {
            log: Rc::clone(&log),
            watch_path: path.clone(),
        });
        let preview = OfficePreview::with_backend(OfficeSource::Temp(temp), backend);
        preview.attach_once().unwrap();
        drop(preview);

        assert_eq!(log.temp_existed_at_detach.get(), Some(true));
        assert!(!path.exists());
        assert_eq!(
            log.events.borrow().as_slice(),
            ["attach", "set_preview_item_nil", "close", "remove_from_superview", "drop_view"]
        );
    }

    #[test]
    fn unavailable_fallback_off_macos_or_off_main_thread() {
        #[cfg(target_os = "macos")]
        {
            let err = std::thread::spawn(|| {
                let preview = OfficePreview::new(OfficeSource::Local(PathBuf::from("/tmp/missing.docx")));
                let err = preview.attach_once().unwrap_err();
                assert!(!preview.is_attached());
                err
            })
            .join()
            .unwrap();
            assert_eq!(err, t!("preview.office_unavailable"));
        }
        #[cfg(not(target_os = "macos"))]
        {
            let temp = TempOfficeFile::write(99_004, "docx", b"doc-bytes").unwrap();
            let path = temp.path().to_path_buf();
            let preview = OfficePreview::new(OfficeSource::Temp(temp));
            let err = preview.attach_once().unwrap_err();
            assert_eq!(err, t!("preview.office_unavailable"));
            assert!(!preview.is_attached());
            drop(preview);
            assert!(!path.exists());
        }
    }

    #[test]
    fn host_backend_forwards_visibility_and_rect_sync() {
        struct VisMock {
            log: Rc<LifecycleLog>,
            visible: Cell<bool>,
            syncs: Cell<usize>,
        }
        struct VisBackend(Rc<VisMock>);
        struct VisAttached(Rc<VisMock>);
        impl HostBackend for VisBackend {
            fn attach(&self, _view: &NativeView, _path: &Path) -> Result<Box<dyn AttachedHost>, String> {
                self.0.log.events.borrow_mut().push("attach");
                Ok(Box::new(VisAttached(Rc::clone(&self.0))))
            }
        }
        impl AttachedHost for VisAttached {
            fn detach(&mut self) {
                self.0.log.events.borrow_mut().push("detach");
            }
            fn set_visible(&self, visible: bool) {
                self.0.visible.set(visible);
            }
            fn sync_rect(&self) {
                self.0.syncs.set(self.0.syncs.get() + 1);
            }
        }

        let mock = Rc::new(VisMock {
            log: Rc::new(LifecycleLog::default()),
            visible: Cell::new(true),
            syncs: Cell::new(0),
        });
        let mut preview = OfficePreview::with_host_backend(
            OfficeSource::Local(PathBuf::from("test.docx")),
            Box::new(VisBackend(Rc::clone(&mock))),
        );
        preview.attach_once().unwrap();
        preview.set_visible(false);
        assert!(!mock.visible.get());
        preview.sync_rect();
        assert_eq!(mock.syncs.get(), 1);
        preview.cleanup();
        assert_eq!(mock.log.events.borrow().as_slice(), ["attach", "detach"]);
    }
}
