# `crates/app` Module Atlas

`crates/app/src/` holds the desktop app and CLI. Several core files are already very large:

- `main.rs` (~742 KB) — app state, event loop (`Msg`/`poll`), window/app wiring, `scenes`
- `ui.rs` (~603 KB) — main window, toolbar, pane layout, context menus, Options UI helpers
- `cli.rs` (~390 KB) — rclone-style CLI parser, commands, and `parity` tests
- `sync.rs` (~296 KB) — sync comparison and execution engine
- `preview.rs` (~259 KB) — Space-bar quick look coordinator and viewer
- `actions.rs` (~251 KB) — context menu/shortcut actions (`Act`) and dialogs
- `plugins.rs` (~241 KB) — sandboxed JavaScript community plugins (`rune-psychoscript`)
- `ops.rs` (~209 KB) — blocking local filesystem operations and parallel transfers
- `servers.rs` (~208 KB) — unified `remote::Conn` pane/transfer/search handling
- `rules_rename.rs` (~155 KB) — multi-rule batch rename engine

**Do NOT dump new features, standalone helpers, or self-contained dialogs into those oversized
files** when a focused module already owns that area or a new module can be extracted cleanly.
New UI screens/components must follow [open-explorer-design](../../.agents/skills/open-explorer-design/SKILL.md).

## Modules by Area

### App Lifecycle, Layout & Settings
- `main.rs` — `State`, `Msg` dispatch, background task spawning, `--scroll-bars always`, `scenes`
- `settings.rs` — `Settings` (`settings.json`), `Theme`, concurrency, activity log preferences
- `layout.rs` — adjustable pane tree, list column, and transfer queue dimensions (`layout.json`)
- `layouts.rs` — adaptive per-folder layout persistence (`layouts.json`) and folder-content guessing
- `window_place.rs` — main window position, size, and maximized persistence
- `power.rs` — sleep/wake/lock handling (`App::on_power`) to drop stale connections
- `updater.rs` — GitHub Releases self-updater
- `licenses.rs` — Options › General › About › Third-party licenses viewer
- `tray.rs` — system tray icon and menu (Windows and Linux)
- `tray_memory.rs` — idle GPU/memory release policy when hidden in tray or minimized
- `notify_badge.rs` — taskbar/Dock transfer badge and desktop notifications for transfers/sync/tasks
- `keystore.rs` — Linux keyring backend setup (persistent Secret Service instead of session keyutils)
- `uri_scheme.rs` — custom URI scheme (`openexplorer://`) parser and read-only dispatcher

### Panes, Navigation, Input & Visual Polish
- `ui.rs` — main dual-pane window, toolbar, file list, context menus, shared Options UI parts
- `model.rs` — pane folder listings, selection, sort state, `SHOWN_SEP`
- `tabs.rs` — per-pane tabs and `+` new-tab picker
- `tree.rs` — navigation tree (Desktop, This PC, Linux/WSL, Network, Accounts, Servers)
- `tree_bookmarks.rs` — pinned folders and recently opened files (`tree_bookmarks.json`)
- `address.rs` — editable address bar parsing/formatting (local `%VAR%`, Drive paths/URLs)
- `history.rs` — address/search up/down command history (`history.json`)
- `keyboard.rs` — typeahead and page-by-rows navigation
- `scroll_anchor.rs` — multi-anchor scroll position capture and restoration across refreshes/tab switches
- `lasso.rs` — Explorer-style rectangle marquee selection
- `anim.rs` — hover highlight, copy/cut wiggle, Ctrl+wheel/pinch zoom animations
- `autoscroll.rs` — edge auto-scrolling during drag-and-drop
- `scrollbars.rs` — custom scrollbar rendering/hit-testing helpers
- `thumbnails.rs` — off-UI-thread photo and video thumbnails for grid views
- `tips.rs` — `(i)` hover/pointer-leave info tips
- `icons.rs` — custom SVG file/place icons and Lucide UI icons

### Local Filesystem, System & Drag-and-Drop
- `ops.rs` — blocking local file ops (open, rename, mkdir, Recycle Bin delete, copy, move, `IGNORES_CASE`)
- `archive.rs` — external and OS-native local archive extraction and `.zip` creation
- `open_with.rs` — cross-platform "Open with..." helper
- `shell_new.rs` — OS-registered "New" file templates (`ShellNew` / `XDG_TEMPLATES_DIR`)
- `places.rs` — OS special folders (Desktop, Documents, Downloads, etc.) and WSL distros
- `mounts.rs` — drive/USB/network mount change detection (`WM_DEVICECHANGE`)
- `network.rs` — UNC shares (`\\server\share`) and `\\wsl.localhost\<distro>` enumeration
- `finder.rs` — local NTFS/Linux search client talking to `openexplorer-index`
- `sysicons.rs` — OS file/folder icons (`SHGetFileInfoW` / freedesktop / macOS Finder)
- `dragout.rs` (`#[cfg(windows)]`) — virtual-file OLE drag out of Drive/servers to other apps
- `dragwheel.rs` (`#[cfg(windows)]`) — wheel scrolling under pointer during OLE drag capture

### Cloud Accounts, Encrypted Folders & Remote Servers
- `accounts.rs` — unified traits/differences for non-Drive cloud accounts (`servers.rs` connections)
- `servers.rs` — pane listing, ops, and search for FTP/SFTP/WebDAV and `accounts.rs` providers
- `services.rs` — pre-filled WebDAV cloud presets (Stack, kDrive, Onlime, InfiniCLOUD, etc.)
- `b2.rs`, `dropbox.rs`, `mega.rs`, `onedrive.rs`, `seafile.rs`, `telegram.rs` — per-provider account UI/tree/auth hooks
- `encrypted.rs` — encrypted folders UI, folder padlocks, password prompt, and entry tracking (`remote::crypt`)
- `sharing.rs` — Google Drive link copy and sharing permissions dialog
- `cache.rs` — Google Drive folder listing cache (`%LOCALAPPDATA%\OpenExplorer\cache`)
- `caches.rs` — Options › Cache size reporting and clearing
- `watch.rs` — Google Drive background change-log polling

### Transfers, Sync, Scheduled Tasks & Comparison
- `actions.rs` — `Act` enum, context-menu/shortcut dispatch, delete/rename/mkdir dialogs
- `transfers.rs` — transfer queue model and bottom queue panel
- `downloads.rs` — Google Drive -> local multi-worker downloads
- `uploads.rs` — local -> Google Drive multi-worker uploads
- `relay.rs` — server/cloud-to-cloud streaming relay (no local disk roundtrip)
- `work.rs` — dynamic work queue shared across transfer workers
- `conflict.rs` — unified file conflict prompt and batch resolution
- `undo.rs` — Ctrl+Z / Ctrl+Y undo/redo step journal
- `sync.rs` — sync pair scanning, comparison, MD5 verification, and execution engine
- `sync_ui.rs` — Sync tab, Sync Options, Filter, Folder Browser, and Save Sync dialogs
- `tasks.rs` — scheduled tasks storage (`tasks.json`) and pure schedule math
- `tasks_os.rs` — OS scheduler jobs running due/login tasks while the app is closed
- `tasks_ui.rs` — Schedule tab and scheduled task editor dialog
- `compare.rs` — side-by-side/swipe image comparison and text diff viewer
- `compare_zoom.rs` — synchronized zoom and pan state for image comparisons

### Batch Rename & Quick Preview
- `batch_rename.rs` — standalone Batch Rename window (literal/regex find & replace)
- `media_rename.rs` — TMDB/TVDB media filename parser, search, and template renamer
- `rules_rename.rs` — ReNamer-style 18-rule stack engine and presets (`rename-presets.json`)
- `rules_ui.rs` — Rules (Advanced) tab, preview table, analyzer, presets UI
- `rule_editor.rs` — Add/Edit Rule modal dialog
- `rules_meta.rs` — 21-category (130+ tags) metadata extractors (EXIF, ID3, PDF, etc.)
- `rules_script.rs` — PascalScript interpreter for the script rename rule
- `pascal_editor.rs` — PascalScript editor syntax diagnostics and wavy error underlines
- `preview.rs` — Space-bar quick look coordinator (image, video, audio, text, PDF, SVG, office)
- `preview_text.rs` — text/code/Markdown preview sheet
- `preview_pdf.rs` — multi-page PDF preview worker and viewer
- `preview_svg.rs` — sandboxed SVG/SVGZ rasterization and preview rotation/fill state
- `preview_webp.rs` — WebP lossless export and multi-format clipboard helpers for Quick Preview
- `preview_office.rs` — macOS Quick Look office preview and Windows preview adapter hooks
- `win_preview.rs` — Windows Shell `IPreviewHandler` STA COM host

### Plugins
- `plugins.rs` — sandboxed JavaScript community plugins (`rune-psychoscript`)
- `plugin_catalog.rs` — remote community plugin catalog and SHA-256 on-demand installer

### CLI & Visual Showcase
- `cli.rs` — rclone-style headless CLI commands, `--json` output, and `parity` coverage tests
- `showcase.rs` — mock-account headless screenshot scenes for READMEs (`docs/screenshots`)
