//! Windows Shell `IPreviewHandler` foundation (`R2.9`).
//!
//! Resolves registered preview handlers from `HKCR` (`ShellEx\{8895b1c6-b41f-4c1c-a562-0d564250836f}`
//! and `SystemFileAssociations`), initializes and hosts them on a dedicated STA COM worker thread
//! with atomic `seq` cancellation, hosts the preview inside [`rune::NativeView`] via
//! [`El::native_view_under`] with safe chrome-clearing inset bounds `pin(44.0, 56.0, 44.0, 56.0)`,
//! hides/detaches cleanly when modals or menus open, and deterministically calls
//! `IPreviewHandler::Unload()` + `DestroyWindow()` on teardown.
//!
//! Built-in OpenExplorer viewers (`Image`, `Doc`, `Pdf`, `Media`) keep precedence over Windows
//! shell handlers via [`crate::preview_office::is_supported`] and `preview.rs` dispatch order.

#![cfg(windows)]

use std::cell::{Cell, RefCell};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use openexplorer_i18n::t;
use rune::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use rune::{El, NativeView, el};
use windows::Win32::Foundation::{E_NOINTERFACE, E_NOTIMPL, GlobalFree, HGLOBAL, HWND, RECT};
use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, CLSIDFromString, COINIT_APARTMENTTHREADED,
    CoCreateInstance, CoInitializeEx, CoUninitialize, STGM_READ,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::UI::Shell::IPreviewHandler;
use windows::Win32::UI::Shell::PropertiesSystem::{IInitializeWithFile, IInitializeWithStream};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, GetClientRect, IsWindow, MSG,
    MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, QS_ALLINPUT, SW_HIDE, SW_SHOWNA,
    SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOZORDER, SetWindowPos, ShowWindow, TranslateMessage,
    WINDOW_EX_STYLE, WINDOW_STYLE, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_VISIBLE,
};
use windows::core::{GUID, HSTRING, Interface};
use windows_sys::Win32::System::Registry::{HKEY_CLASSES_ROOT, RRF_RT_REG_SZ, RegGetValueW};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_APP};

/// Windows Shell `IPreviewHandler` ShellEx category GUID (`{8895b1c6-b41f-4c1c-a562-0d564250836f}`).
pub const PREVIEW_HANDLER_SHELLEX_GUID: &str = "{8895b1c6-b41f-4c1c-a562-0d564250836f}";

/// Safe inset margins keeping the native preview sheet clear of Space's floating header,
/// prev/next arrows, and bottom controls (`pin(left, top, right, bottom)`).
pub const PREVIEW_PIN_LEFT: f32 = 44.0;
pub const PREVIEW_PIN_TOP: f32 = 56.0;
pub const PREVIEW_PIN_RIGHT: f32 = 44.0;
pub const PREVIEW_PIN_BOTTOM: f32 = 56.0;

/// Maximum file bytes buffered into an in-memory `IStream` so file locks are never held on disk.
const MAX_STREAM_BYTES: u64 = crate::preview_office::CAP;
/// Bounded wait during synchronous `Unload()` teardown before destroying the wrapper `HWND`.
const UNLOAD_TIMEOUT: Duration = Duration::from_millis(750);
const WM_WORKER_WAKE: u32 = WM_APP + 7;

/// Lifecycle state reported by the STA worker thread.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum WinPreviewStatus {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed(String),
    Detached,
}

fn wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn reg_get_sz(subkey: &str, value_name: Option<&str>) -> Option<String> {
    if subkey.is_empty() || subkey.contains('\0') {
        return None;
    }
    let sub_w = wide_z(subkey);
    let val_w = value_name.map(wide_z);
    let val_ptr = val_w.as_ref().map_or(std::ptr::null(), |v| v.as_ptr());
    let mut size: u32 = 0;
    // SAFETY: Queries required byte size of a `REG_SZ` string under `HKEY_CLASSES_ROOT`.
    let rc = unsafe {
        RegGetValueW(
            HKEY_CLASSES_ROOT,
            sub_w.as_ptr(),
            val_ptr,
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut size,
        )
    };
    if rc != 0 || !(2..=4096).contains(&size) {
        return None;
    }
    let mut buf = vec![0u16; (size as usize).div_ceil(2)];
    let mut bytes = (buf.len() * 2) as u32;
    // SAFETY: Reads the `REG_SZ` string into the allocated UTF-16 buffer.
    let rc2 = unsafe {
        RegGetValueW(
            HKEY_CLASSES_ROOT,
            sub_w.as_ptr(),
            val_ptr,
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if rc2 != 0 {
        return None;
    }
    let units = (bytes as usize) / 2;
    let slice = &buf[..units.min(buf.len())];
    let len = slice.iter().position(|&u| u == 0).unwrap_or(slice.len());
    let text = String::from_utf16_lossy(&slice[..len]).trim().to_string();
    (!text.is_empty()).then_some(text)
}

fn normalize_clsid(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.len() != 38 || !trimmed.starts_with('{') || !trimmed.ends_with('}') {
        return None;
    }
    // SAFETY: `HSTRING::from` is valid NUL-terminated UTF-16 for `CLSIDFromString`.
    unsafe { CLSIDFromString(&HSTRING::from(trimmed)) }.ok()?;
    Some(trimmed.to_string())
}

fn sanitize_ext(ext: &str) -> Option<String> {
    let clean = ext.trim().trim_start_matches('.');
    if clean.is_empty()
        || clean.len() > 32
        || !clean.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return None;
    }
    Some(clean.to_ascii_lowercase())
}

/// Resolves the Windows Shell preview handler CLSID (`{xxxxxxxx-...}`) registered for `ext`
/// under `HKCR\.<ext>\ShellEx\{8895b1c6-b41f-4c1c-a562-0d564250836f}`, its ProgID, or
/// `HKCR\SystemFileAssociations`.
pub fn find_preview_handler_clsid(ext: &str) -> Option<String> {
    let clean = sanitize_ext(ext)?;
    let dot_ext = format!(".{clean}");

    // 1. Direct extension ShellEx registration (`HKCR\.ext\ShellEx\{8895...}`).
    let direct_key = format!("{dot_ext}\\ShellEx\\{PREVIEW_HANDLER_SHELLEX_GUID}");
    if let Some(raw) = reg_get_sz(&direct_key, None)
        && let Some(clsid) = normalize_clsid(&raw)
    {
        return Some(clsid);
    }

    // 2. ProgID ShellEx registration (`HKCR\<ProgID>\ShellEx\{8895...}`).
    if let Some(prog_id) = reg_get_sz(&dot_ext, None)
        && !prog_id.contains('\\')
    {
        let prog_key = format!("{prog_id}\\ShellEx\\{PREVIEW_HANDLER_SHELLEX_GUID}");
        if let Some(raw) = reg_get_sz(&prog_key, None)
            && let Some(clsid) = normalize_clsid(&raw)
        {
            return Some(clsid);
        }
    }

    // 3. `HKCR\SystemFileAssociations\.ext\ShellEx\{8895...}`.
    let sfa_ext_key = format!("SystemFileAssociations\\{dot_ext}\\ShellEx\\{PREVIEW_HANDLER_SHELLEX_GUID}");
    if let Some(raw) = reg_get_sz(&sfa_ext_key, None)
        && let Some(clsid) = normalize_clsid(&raw)
    {
        return Some(clsid);
    }

    // 4. `HKCR\SystemFileAssociations\<PerceivedType>\ShellEx\{8895...}`.
    if let Some(perceived) = reg_get_sz(&dot_ext, Some("PerceivedType"))
        && !perceived.contains('\\')
    {
        let sfa_perceived = format!("SystemFileAssociations\\{perceived}\\ShellEx\\{PREVIEW_HANDLER_SHELLEX_GUID}");
        if let Some(raw) = reg_get_sz(&sfa_perceived, None)
            && let Some(clsid) = normalize_clsid(&raw)
        {
            return Some(clsid);
        }
    }

    None
}

enum WorkerCmd {
    Load {
        seq: u64,
        hwnd: isize,
        rect: [i32; 4],
        path: PathBuf,
        clsid: String,
    },
    SetRect {
        seq: u64,
        rect: [i32; 4],
    },
    #[allow(dead_code)]
    Unload {
        reply: Sender<()>,
    },
    Shutdown {
        reply: Sender<()>,
    },
}

struct WorkerHandle {
    tx: Sender<WorkerCmd>,
    thread_id: u32,
    join: Option<JoinHandle<()>>,
}

impl WorkerHandle {
    fn spawn(
        seq: Arc<AtomicU64>,
        status: Arc<Mutex<WinPreviewStatus>>,
        waker: Option<rune::Waker>,
    ) -> Result<Self, String> {
        let (tx, rx) = channel();
        let (tid_tx, tid_rx) = channel();
        let join = std::thread::Builder::new()
            .name("win-preview-sta".into())
            .spawn(move || sta_worker_loop(rx, tid_tx, seq, status, waker))
            .map_err(|e| e.to_string())?;
        let thread_id = tid_rx.recv().map_err(|_| "preview STA worker exited early".to_string())?;
        Ok(Self {
            tx,
            thread_id,
            join: Some(join),
        })
    }

    fn send(&self, cmd: WorkerCmd) {
        if self.tx.send(cmd).is_ok() && self.thread_id != 0 {
            // SAFETY: Posts a wake message to our live STA worker thread queue.
            unsafe {
                let _ = PostThreadMessageW(self.thread_id, WM_WORKER_WAKE, 0, 0);
            }
        }
    }
}

fn sta_worker_loop(
    rx: Receiver<WorkerCmd>,
    tid_tx: Sender<u32>,
    seq: Arc<AtomicU64>,
    status: Arc<Mutex<WinPreviewStatus>>,
    waker: Option<rune::Waker>,
) {
    // SAFETY: Initializes a single-threaded COM apartment for the dedicated worker thread.
    let com_hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let mut msg = MSG::default();
    // Ensure Win32 message queue exists before handing out `GetCurrentThreadId()`.
    // SAFETY: `PM_NOREMOVE` peek initializes the thread message queue with no side effects.
    unsafe {
        let _ = PeekMessageW(&mut msg, None, 0, 0, windows::Win32::UI::WindowsAndMessaging::PM_NOREMOVE);
    }
    // SAFETY: `GetCurrentThreadId` has no preconditions.
    let tid = unsafe { GetCurrentThreadId() };
    let _ = tid_tx.send(tid);

    let mut active: Option<(u64, IPreviewHandler)> = None;

    'outer: loop {
        pump_sta_messages();
        loop {
            match rx.try_recv() {
                Ok(WorkerCmd::Load {
                    seq: my_seq,
                    hwnd,
                    rect,
                    path,
                    clsid,
                }) => {
                    unload_active(&mut active);
                    if seq.load(Ordering::Acquire) != my_seq {
                        continue;
                    }
                    match init_preview_handler(my_seq, hwnd, rect, &path, &clsid, &seq) {
                        Ok(Some(handler)) => {
                            active = Some((my_seq, handler));
                            set_status(&status, WinPreviewStatus::Ready, waker.as_ref());
                        }
                        Ok(None) => {
                            // Cancelled mid-initialization via `seq`.
                        }
                        Err(err) => {
                            set_status(&status, WinPreviewStatus::Failed(err), waker.as_ref());
                        }
                    }
                }
                Ok(WorkerCmd::SetRect { seq: my_seq, rect }) => {
                    if seq.load(Ordering::Acquire) == my_seq
                        && let Some((active_seq, handler)) = &active
                        && *active_seq == my_seq
                    {
                        let r = RECT {
                            left: rect[0],
                            top: rect[1],
                            right: rect[2],
                            bottom: rect[3],
                        };
                        // SAFETY: `handler` is a live `IPreviewHandler` owned by this STA thread.
                        unsafe {
                            let _ = handler.SetRect(&r);
                        }
                    }
                }
                Ok(WorkerCmd::Unload { reply }) => {
                    unload_active(&mut active);
                    set_status(&status, WinPreviewStatus::Detached, None);
                    let _ = reply.send(());
                }
                Ok(WorkerCmd::Shutdown { reply }) => {
                    unload_active(&mut active);
                    set_status(&status, WinPreviewStatus::Detached, None);
                    let _ = reply.send(());
                    break 'outer;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    unload_active(&mut active);
                    break 'outer;
                }
            }
        }
        // SAFETY: Waits briefly for either Win32/COM STA messages or a `PostThreadMessageW` wake.
        unsafe {
            let _ = MsgWaitForMultipleObjects(None, false, 20, QS_ALLINPUT);
        }
    }

    unload_active(&mut active);
    if com_hr.is_ok() {
        // SAFETY: Matches `CoInitializeEx` on this thread.
        unsafe { CoUninitialize() };
    }
}

fn pump_sta_messages() {
    let mut msg = MSG::default();
    // SAFETY: Standard Win32 STA message pump for COM marshaling and child HWND messages.
    unsafe {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            let _ = DispatchMessageW(&msg);
        }
    }
}

fn unload_active(active: &mut Option<(u64, IPreviewHandler)>) {
    if let Some((_, handler)) = active.take() {
        // SAFETY: `handler` is a live `IPreviewHandler` initialized on this STA thread.
        unsafe {
            let _ = handler.Unload();
        }
    }
}

fn set_status(slot: &Mutex<WinPreviewStatus>, next: WinPreviewStatus, waker: Option<&rune::Waker>) {
    if let Ok(mut guard) = slot.lock() {
        *guard = next;
    }
    if let Some(w) = waker {
        w();
    }
}

fn init_preview_handler(
    my_seq: u64,
    hwnd_raw: isize,
    rect: [i32; 4],
    path: &Path,
    clsid_str: &str,
    seq: &AtomicU64,
) -> Result<Option<IPreviewHandler>, String> {
    if seq.load(Ordering::Acquire) != my_seq {
        return Ok(None);
    }
    let hwnd = HWND(hwnd_raw as *mut std::ffi::c_void);
    // SAFETY: Verifies the host wrapper `HWND` is still valid before creating COM objects.
    if hwnd.0.is_null() || unsafe { !IsWindow(Some(hwnd)).as_bool() } {
        return Err(t!("preview.office_unavailable").into());
    }
    // SAFETY: `HSTRING` is NUL-terminated UTF-16.
    let clsid: GUID = unsafe { CLSIDFromString(&HSTRING::from(clsid_str)) }.map_err(|e| e.to_string())?;
    // SAFETY: Runs inside STA COM apartment initialized on this worker thread.
    let handler: IPreviewHandler = unsafe { CoCreateInstance(&clsid, None, CLSCTX_LOCAL_SERVER | CLSCTX_INPROC_SERVER) }
        .map_err(|e| e.to_string())?;

    if seq.load(Ordering::Acquire) != my_seq {
        return Ok(None);
    }

    initialize_handler_source(&handler, path)?;

    if seq.load(Ordering::Acquire) != my_seq {
        // SAFETY: Handler was initialized above; unload before dropping on cancellation.
        unsafe {
            let _ = handler.Unload();
        }
        return Ok(None);
    }

    let rc = RECT {
        left: rect[0],
        top: rect[1],
        right: rect[2],
        bottom: rect[3],
    };
    // SAFETY: `hwnd` is a live child window and `rc` is valid client-area bounds.
    let res = unsafe {
        handler
            .SetWindow(hwnd, &rc)
            .and_then(|()| handler.SetRect(&rc))
            .and_then(|()| handler.DoPreview())
    };
    if let Err(err) = res {
        // SAFETY: Clean up partially started preview handler on failure.
        unsafe {
            let _ = handler.Unload();
        }
        return Err(err.to_string());
    }

    if seq.load(Ordering::Acquire) != my_seq {
        // SAFETY: Cancelled concurrently while `DoPreview` ran; unload immediately.
        unsafe {
            let _ = handler.Unload();
        }
        return Ok(None);
    }

    Ok(Some(handler))
}

fn initialize_handler_source(handler: &IPreviewHandler, path: &Path) -> Result<(), String> {
    if let Ok(init_stream) = handler.cast::<IInitializeWithStream>() {
        let mut bytes = Vec::new();
        let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
        if file.metadata().is_ok_and(|m| m.len() > MAX_STREAM_BYTES) {
            return Err(crate::preview::too_large(MAX_STREAM_BYTES));
        }
        file.take(MAX_STREAM_BYTES.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        if bytes.len() as u64 > MAX_STREAM_BYTES {
            return Err(crate::preview::too_large(MAX_STREAM_BYTES));
        }
        let stream = stream_from_bytes(&bytes)?;
        // SAFETY: `stream` is a live read-only COM `IStream` owning its `HGLOBAL`.
        match unsafe { init_stream.Initialize(&stream, STGM_READ.0) } {
            Ok(()) => return Ok(()),
            Err(e) if e.code() == E_NOINTERFACE || e.code() == E_NOTIMPL => {}
            Err(e) => return Err(e.to_string()),
        }
    }

    if let Ok(init_file) = handler.cast::<IInitializeWithFile>() {
        // SAFETY: `HSTRING` is valid NUL-terminated UTF-16 path for read-only initialization.
        unsafe { init_file.Initialize(&HSTRING::from(path), STGM_READ.0) }.map_err(|e| e.to_string())?;
        return Ok(());
    }

    Err(t!("preview.office_unavailable").into())
}

fn stream_from_bytes(bytes: &[u8]) -> Result<windows::Win32::System::Com::IStream, String> {
    let alloc_len = bytes.len().max(1);
    // SAFETY: Allocates movable global memory for `CreateStreamOnHGlobal` (`fDeleteOnRelease = true`).
    let hglobal: HGLOBAL = unsafe { GlobalAlloc(GMEM_MOVEABLE, alloc_len) }.map_err(|e| e.to_string())?;
    if !bytes.is_empty() {
        // SAFETY: `hglobal` was just allocated with `alloc_len >= bytes.len()`.
        let ptr = unsafe { GlobalLock(hglobal) };
        if ptr.is_null() {
            // SAFETY: Frees unowned `hglobal` on lock failure.
            unsafe {
                let _ = GlobalFree(Some(hglobal));
            }
            return Err("GlobalLock failed".into());
        }
        // SAFETY: `ptr` points to writable `bytes.len()` bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len());
            let _ = GlobalUnlock(hglobal);
        }
    }
    // SAFETY: Transfers `hglobal` ownership to the returned `IStream` (`fDeleteOnRelease = true`).
    unsafe { CreateStreamOnHGlobal(hglobal, true) }.map_err(|e| {
        // SAFETY: `CreateStreamOnHGlobal` failed, so `hglobal` is still owned locally and must be freed.
        unsafe {
            let _ = GlobalFree(Some(hglobal));
        }
        e.to_string()
    })
}

/// Hosts a Windows Shell `IPreviewHandler` inside [`rune::NativeView`] (`El::native_view_under`)
/// on a dedicated STA COM worker thread with deterministic teardown.
pub struct WinPreviewHost {
    view: NativeView,
    path: Option<PathBuf>,
    clsid: Option<String>,
    waker: Option<rune::Waker>,
    seq: Arc<AtomicU64>,
    status: Arc<Mutex<WinPreviewStatus>>,
    worker: RefCell<Option<WorkerHandle>>,
    host_hwnd: Cell<isize>,
    attached: Cell<bool>,
    visible: Cell<bool>,
    last_rect: Cell<[i32; 4]>,
}

#[allow(dead_code)]
impl WinPreviewHost {
    /// Creates a new unattached Windows preview host for `path`.
    pub fn new(path: PathBuf) -> Self {
        Self::with_view(NativeView::new(), path)
    }

    /// Creates a Windows preview host bound to an existing [`NativeView`] slot.
    pub fn with_view(view: NativeView, path: PathBuf) -> Self {
        let clsid = path
            .extension()
            .and_then(|e| e.to_str())
            .and_then(find_preview_handler_clsid);
        Self {
            view,
            path: Some(path),
            clsid,
            waker: None,
            seq: Arc::new(AtomicU64::new(0)),
            status: Arc::new(Mutex::new(WinPreviewStatus::Idle)),
            worker: RefCell::new(None),
            host_hwnd: Cell::new(0),
            attached: Cell::new(false),
            visible: Cell::new(true),
            last_rect: Cell::new([0; 4]),
        }
    }

    /// Attaches a UI [`rune::Waker`] triggered when the STA COM worker finishes loading or fails.
    pub fn with_waker(mut self, waker: Option<rune::Waker>) -> Self {
        self.waker = waker;
        self
    }

    /// Error message when asynchronous Shell preview handler loading failed.
    pub fn status_error(&self) -> Option<String> {
        match self.status() {
            WinPreviewStatus::Failed(err) => Some(err),
            _ => None,
        }
    }

    /// Whether the STA COM worker is still initializing `IPreviewHandler`.
    pub fn is_pending(&self) -> bool {
        matches!(self.status(), WinPreviewStatus::Loading)
    }

    /// Whether a Windows Shell preview handler CLSID exists for `ext`.
    pub fn supports_extension(ext: &str) -> bool {
        find_preview_handler_clsid(ext).is_some()
    }

    /// Underlying [`rune::NativeView`] slot (use with [`El::native_view_under`]).
    pub fn view(&self) -> &NativeView {
        &self.view
    }

    /// Backing path while alive.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Resolved preview handler CLSID if found in the Windows registry.
    pub fn clsid(&self) -> Option<&str> {
        self.clsid.as_deref()
    }

    /// Current worker status.
    pub fn status(&self) -> WinPreviewStatus {
        self.status
            .lock()
            .map(|s| s.clone())
            .unwrap_or(WinPreviewStatus::Idle)
    }

    /// Whether a preview handler attachment has been started.
    pub fn is_attached(&self) -> bool {
        self.attached.get()
    }

    /// Whether the hosted native window is currently visible (not hidden for modals/menus).
    pub fn is_visible(&self) -> bool {
        self.visible.get()
    }

    /// Builds the pinned `El::native_view_under` host element clearing `Space`'s floating chrome
    /// (`pin(44.0, 56.0, 44.0, 56.0)`). When `overlay_open` is `true`, hides the child `HWND`
    /// so classic `HWND`s using Rune's `Above` auto-fallback never occlude menus or modals.
    pub fn host_element(&self, key: impl Into<String> + rune::IntoMemoKey, overlay_open: bool) -> El {
        self.set_visible(!overlay_open);
        let mut slot = el().key(key).w_full().h_full();
        if !overlay_open {
            slot = slot.native_view_under(&self.view);
        }
        slot.pin(
            Some(PREVIEW_PIN_LEFT),
            Some(PREVIEW_PIN_TOP),
            Some(PREVIEW_PIN_RIGHT),
            Some(PREVIEW_PIN_BOTTOM),
        )
    }

    /// Attaches the Windows Shell preview handler into [`Self::view`] at most once per host.
    pub fn attach_once(&self) -> Result<(), String> {
        if self.attached.get() {
            self.sync_rect();
            return Ok(());
        }
        let unavailable = || t!("preview.office_unavailable").to_string();
        let Some(path) = self.path.as_ref() else {
            return Err(unavailable());
        };
        let Some(clsid) = self.clsid.as_ref() else {
            return Err(unavailable());
        };

        let container_hwnd = {
            let handle = self.view.window_handle().map_err(|_| unavailable())?;
            match handle.as_raw() {
                RawWindowHandle::Win32(h) => HWND(h.hwnd.get() as *mut std::ffi::c_void),
                _ => return Err(unavailable()),
            }
        };

        // SAFETY: Queries client bounds of the live Win32 `NativeView` container on the UI thread.
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(container_hwnd, &mut rc);
        }
        let w = (rc.right - rc.left).max(1);
        let h = (rc.bottom - rc.top).max(1);

        let class_w = wide_z("STATIC");
        let style = WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS | if self.visible.get() { WS_VISIBLE } else { WINDOW_STYLE(0) };
        // SAFETY: Creates a UI-thread child wrapper `HWND` inside Rune's live `container_hwnd`.
        let child = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                windows::core::PCWSTR(class_w.as_ptr()),
                windows::core::PCWSTR::null(),
                style,
                0,
                0,
                w,
                h,
                Some(container_hwnd),
                None,
                None,
                None,
            )
        }
        .map_err(|_| unavailable())?;

        self.host_hwnd.set(child.0 as isize);
        self.last_rect.set([0, 0, w, h]);
        self.view.set_occupied(self.visible.get());

        if self.worker.borrow().is_none() {
            let worker = WorkerHandle::spawn(
                Arc::clone(&self.seq),
                Arc::clone(&self.status),
                self.waker.clone(),
            )?;
            *self.worker.borrow_mut() = Some(worker);
        }

        let next_seq = self.seq.fetch_add(1, Ordering::AcqRel) + 1;
        set_status(&self.status, WinPreviewStatus::Loading, None);
        if let Some(worker) = self.worker.borrow().as_ref() {
            worker.send(WorkerCmd::Load {
                seq: next_seq,
                hwnd: child.0 as isize,
                rect: [0, 0, w, h],
                path: path.clone(),
                clsid: clsid.clone(),
            });
        }
        self.attached.set(true);
        Ok(())
    }

    /// Updates the child wrapper `HWND` and preview handler rect if `container_hwnd` resized.
    pub fn sync_rect(&self) {
        let hwnd_raw = self.host_hwnd.get();
        if hwnd_raw == 0 {
            return;
        }
        let Ok(handle) = self.view.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(h) = handle.as_raw() else {
            return;
        };
        let container = HWND(h.hwnd.get() as *mut std::ffi::c_void);
        let child = HWND(hwnd_raw as *mut std::ffi::c_void);
        // SAFETY: Both `container` and `child` are UI-thread `HWND`s validated via `IsWindow`.
        unsafe {
            if !IsWindow(Some(container)).as_bool() || !IsWindow(Some(child)).as_bool() {
                return;
            }
            let mut rc = RECT::default();
            if GetClientRect(container, &mut rc).is_err() {
                return;
            }
            let w = (rc.right - rc.left).max(1);
            let h = (rc.bottom - rc.top).max(1);
            let next = [0, 0, w, h];
            let prev = self.last_rect.get();
            if next == prev {
                return;
            }
            self.last_rect.set(next);
            let _ = SetWindowPos(
                child,
                None,
                0,
                0,
                w,
                h,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
            );
            if let Some(worker) = self.worker.borrow().as_ref() {
                worker.send(WorkerCmd::SetRect {
                    seq: self.seq.load(Ordering::Acquire),
                    rect: next,
                });
            }
            // If `attach_once` captured an initial `[0, 0, 1, 1]` placeholder before frame layout,
            // wake the UI loop once the real container dimensions settle.
            if (prev[2] <= 1 || prev[3] <= 1) && w > 1 && h > 1 && let Some(wake) = &self.waker {
                wake();
            }
        }
    }

    /// Shows or hides the hosted native preview without destroying its COM session (e.g. when a
    /// modal dialog or context menu opens above `Space`).
    pub fn set_visible(&self, visible: bool) {
        if self.visible.replace(visible) == visible {
            return;
        }
        self.view.set_occupied(visible && self.attached.get());
        let hwnd_raw = self.host_hwnd.get();
        if hwnd_raw != 0 {
            let child = HWND(hwnd_raw as *mut std::ffi::c_void);
            // SAFETY: `child` is a UI-thread child window created by `attach_once`.
            unsafe {
                if IsWindow(Some(child)).as_bool() {
                    let _ = ShowWindow(child, if visible { SW_SHOWNA } else { SW_HIDE });
                }
            }
        }
    }

    /// Cancels any pending COM load, destroys the child `HWND`, and awaits bounded `Unload` on
    /// the STA worker without pumping re-entrant UI messages.
    pub fn detach(&self) {
        self.seq.fetch_add(1, Ordering::AcqRel);
        self.view.set_occupied(false);
        self.destroy_host_hwnd();
        if let Some(worker) = self.worker.borrow().as_ref() {
            let (reply_tx, reply_rx) = channel();
            worker.send(WorkerCmd::Unload { reply: reply_tx });
            let _ = reply_rx.recv_timeout(UNLOAD_TIMEOUT);
        }
        self.attached.set(false);
    }

    /// Deterministically destroys the UI-thread child `HWND`, requests bounded COM teardown on the
    /// STA worker without pumping `DispatchMessageW` or joining an unacknowledged hung worker, and
    /// releases the backing path reference.
    pub fn cleanup(&mut self) {
        self.seq.fetch_add(1, Ordering::AcqRel);
        self.view.set_occupied(false);
        self.destroy_host_hwnd();
        if let Some(mut worker) = self.worker.borrow_mut().take() {
            let (reply_tx, reply_rx) = channel();
            worker.send(WorkerCmd::Shutdown { reply: reply_tx });
            let acked = reply_rx.recv_timeout(UNLOAD_TIMEOUT).is_ok();
            if acked && let Some(join) = worker.join.take() {
                let _ = join.join();
            }
        }
        self.attached.set(false);
        let _ = self.path.take();
    }

    fn destroy_host_hwnd(&self) {
        let hwnd_raw = self.host_hwnd.replace(0);
        if hwnd_raw != 0 {
            let child = HWND(hwnd_raw as *mut std::ffi::c_void);
            // SAFETY: `child` was created on this UI thread in `attach_once`.
            unsafe {
                if IsWindow(Some(child)).as_bool() {
                    let _ = DestroyWindow(child);
                }
            }
        }
    }
}

impl Drop for WinPreviewHost {
    fn drop(&mut self) {
        self.cleanup();
    }
}

struct WinOfficeAttached(WinPreviewHost);

impl crate::preview_office::AttachedHost for WinOfficeAttached {
    fn detach(&mut self) {
        self.0.cleanup();
    }

    fn set_visible(&self, visible: bool) {
        self.0.set_visible(visible);
    }

    fn sync_rect(&self) {
        self.0.sync_rect();
    }

    fn status_error(&self) -> Option<String> {
        self.0.status_error()
    }

    fn is_pending(&self) -> bool {
        self.0.is_pending()
    }
}

/// Adapter for [`crate::preview_office::register_windows_backend`] attaching a Windows Shell
/// `IPreviewHandler` into `view` for `path`.
pub(crate) fn attach_office_host(
    view: &NativeView,
    path: &Path,
    waker: Option<rune::Waker>,
) -> Result<Box<dyn crate::preview_office::AttachedHost>, String> {
    let host = WinPreviewHost::with_view(view.clone(), path.to_path_buf()).with_waker(waker);
    host.attach_once()?;
    Ok(Box::new(WinOfficeAttached(host)))
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    #[test]
    fn registry_clsid_lookup_handles_nonexistent_and_valid_extensions() {
        assert_eq!(find_preview_handler_clsid(""), None);
        assert_eq!(find_preview_handler_clsid("oe_nonexistent_ext_xyz_9988"), None);
        assert_eq!(find_preview_handler_clsid("../bad"), None);

        // On Windows, if `.txt` has a registered preview handler, it must be a valid braced GUID.
        if let Some(clsid) = find_preview_handler_clsid(".txt") {
            assert_eq!(clsid.len(), 38);
            assert!(clsid.starts_with('{') && clsid.ends_with('}'));
            assert_eq!(find_preview_handler_clsid("txt").as_deref(), Some(clsid.as_str()));
        }
    }

    #[test]
    fn native_view_under_supported_and_deterministic_teardown() {
        assert!(NativeView::under_supported(), "Windows must report NativeView::under_supported()");
        assert_eq!(
            (PREVIEW_PIN_LEFT, PREVIEW_PIN_TOP, PREVIEW_PIN_RIGHT, PREVIEW_PIN_BOTTOM),
            (44.0, 56.0, 44.0, 56.0)
        );

        let dir = std::env::temp_dir().join(format!("oe-win-preview-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("sample.oe_nonexistent_ext_xyz_9988");
        std::fs::write(&file, b"hello").unwrap();

        let mut host = WinPreviewHost::new(file.clone());
        assert_eq!(host.clsid(), None);
        assert!(!host.is_attached());
        assert!(host.is_visible());
        assert_eq!(host.status(), WinPreviewStatus::Idle);
        let _ = host.view();

        // Host element hides when overlay_open is true and sets visible false.
        let _hidden_el = host.host_element("test-win-preview", true);
        assert!(!host.is_visible());
        let _shown_el = host.host_element("test-win-preview", false);
        assert!(host.is_visible());

        // Unregistered extension returns localized unavailable error cleanly without panicking.
        assert_eq!(host.attach_once().unwrap_err(), t!("preview.office_unavailable"));

        // Spawning & tearing down STA worker thread releases all resources and file can be deleted.
        let worker = WorkerHandle::spawn(Arc::clone(&host.seq), Arc::clone(&host.status), None).unwrap();
        *host.worker.borrow_mut() = Some(worker);
        host.detach();
        host.cleanup();
        assert!(host.path().is_none());
        assert!(!host.is_attached());
        drop(host);

        std::fs::remove_file(&file).expect("no file lock may remain after WinPreviewHost teardown");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cleanup_detaches_hung_worker_within_bounded_timeout_without_freezing() {
        let dir = std::env::temp_dir().join(format!("oe-win-preview-hung-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("hung.oe_nonexistent_ext_xyz_9988");
        std::fs::write(&file, b"hung").unwrap();

        let (tx, rx) = channel::<WorkerCmd>();
        let (gate_tx, gate_rx) = channel::<()>();
        let join = std::thread::spawn(move || {
            // Drain channel without replying to `Shutdown` until test releases `gate_tx`.
            while let Ok(cmd) = rx.recv() {
                if matches!(cmd, WorkerCmd::Shutdown { .. }) {
                    let _ = gate_rx.recv_timeout(Duration::from_secs(5));
                    break;
                }
            }
        });

        let mut host = WinPreviewHost::new(file.clone());
        host.attached.set(true);
        host.view.set_occupied(true);
        *host.worker.borrow_mut() = Some(WorkerHandle {
            tx,
            thread_id: 0,
            join: Some(join),
        });

        let started = Instant::now();
        host.cleanup();
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(1600),
            "cleanup must never block UI thread beyond UNLOAD_TIMEOUT when COM worker hangs (took {elapsed:?})"
        );
        assert!(!host.is_attached());
        assert!(host.path().is_none());

        drop(gate_tx);
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn overlay_open_hides_attached_host_and_clears_occupied() {
        let host = WinPreviewHost::new(PathBuf::from("sample.txt"));
        host.attached.set(true);
        host.view.set_occupied(true);
        assert!(host.is_visible());

        let _overlay = host.host_element("win-preview-overlay-test", true);
        assert!(!host.is_visible());

        let _restored = host.host_element("win-preview-overlay-test", false);
        assert!(host.is_visible());
    }
}
