# `crates/app` Module Atlas

`crates/app/src/` holds the desktop app and CLI. The largest modules were split into focused
Rust 2018+ submodules (with thin facade roots re-exporting their crate API):

- `main.rs` (~1,195 lines) + `windows.rs`, `runtime.rs`, `pane.rs`, `pane_keys.rs`, `dnd.rs`, `scenes/`, `tests/`
- `ui.rs` (~313 lines) + `ui/` (`primitives`, `options`, `options_plugins`, `menus`, `dialogs`, `account_window`, `accounts_hub`, `chrome`, `tabs`, `pane`, `tree`, `list`, `tests`)
- `cli.rs` (~288 lines) + `cli/` (`args`, `resolve`, `list`, `sync_cmd`, `transfer`, `ops_cmd`, `speedtest`, `tests`)
- `sync.rs` (~43 lines) + `sync/` (`model`, `state`, `compare`, `execute`, `tests`)
- `preview.rs` (~1,525 lines) + `preview/` (`tiff`, `media`, `lightbox`, `tests`)
- `actions.rs` (~606 lines) + `actions/` (`bookmarks`, `file_ops`, `mutate`, `navigation`, `properties`, `search`, `transfers`, `tests`)
- `plugins.rs` (~1,984 lines) + `plugins/` (`host`, `sandbox`, `fetch`, `tests`)
- `ops.rs` (~482 lines) + `ops/` (`progress`, `shell`, `copy`, `merge`, `tests`)
- `servers.rs` (~312 lines) + `servers/` (`transfers`, `form`, `address`, `tests`, `real`)
- `rules_rename.rs` (~1,540 lines) + `rules_rename/` (`engine`, `helpers`, `tests`)
- `batch_rename.rs` (~915 lines) + `batch_rename/` (`ui`, `tests`)

**Keep new features, standalone helpers, and self-contained dialogs in focused submodules**
(and keep `tasks.rs`, `sync_ui.rs`, `tree.rs`, `media_rename.rs`, and `tasks_ui.rs` lean) rather
than growing any root file back into a monolith.
New UI screens/components must follow [open-explorer-design](../../.agents/skills/open-explorer-design/SKILL.md).

## Modules by Area

### App Lifecycle, Layout & Settings
- `main.rs` — `State`, `Msg` dispatch, crate-root re-exports, `--scroll-bars always`, entry point
- `windows.rs` — `AuxWindow`, `State::placeholder`, `init`/`setup`, secondary window lifecycles (`account`, `batch_rename`, `rule_editor`, `picker`)
- `runtime.rs` — event loop (`handle_msg`, `poll`), `background`, `catch_panic`, focus/power/memory hooks
- `scenes.rs` + `scenes/` — headless snapshot scenes (`main_scenes`, `dialogs`, `plugins`, `media`), registered in `main.rs` and `windows.rs`
- `tests.rs` + `tests/` — app integration/UI tests split by area (`dnd`, `layout_views`, `navigation_keys`, `picker_tree`, `listing_transfers`, `ui_misc`)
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
- `ui.rs` + `ui/` — main dual-pane window, toolbar, file list, context menus, shared Options UI parts
- `pane.rs` — pane directory loading (`list`), Drive bridge, tab/view/sort/scroll wrappers, navigation
- `pane_keys.rs` — pane/tab keyboard shortcut handling (`key`, `main_key_capture`, `menu_from_keys`)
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
- `local_watch.rs` — real-time native non-recursive local folder watching (`rune-fs-watch`), debounce, and self-op suppression
- `ops.rs` + `ops/` — blocking local file ops (`progress`, `shell`, `copy`, `merge`, `tests`), `IGNORES_CASE`
- `dnd.rs` — drag-and-drop planning, hit-testing, feedback, `same_disk`, `dropped_into`
- `archive.rs` — external and OS-native local archive extraction and `.zip` creation
- `open_with.rs` — cross-platform "Open with..." helper
- `opened.rs` — the copy Open makes of a server or Drive file, and the question when it was edited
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
- `servers.rs` + `servers/` — pane listing/encrypted check (`servers.rs`), `transfers.rs`, account catalog/form (`form.rs`), `address.rs`, `tests.rs`, `real.rs`
- `services.rs` — pre-filled WebDAV cloud presets (Stack, kDrive, Onlime, InfiniCLOUD, etc.)
- `b2.rs`, `box_cloud.rs`, `dropbox.rs`, `mega.rs`, `onedrive.rs`, `s3.rs`, `seafile.rs`, `telegram.rs` — per-provider account UI/tree/auth hooks
- `encrypted.rs` — encrypted folders UI, folder padlocks, password prompt, and entry tracking (`remote::crypt`)
- `sharing.rs` — Google Drive link copy and sharing permissions dialog
- `cache.rs` — Google Drive folder listing cache (`%LOCALAPPDATA%\OpenExplorer\cache`)
- `caches.rs` — Options › Cache size reporting and clearing
- `watch.rs` — Google Drive background change-log polling

### Transfers, Sync, Scheduled Tasks & Comparison
- `actions.rs` + `actions/` — `Act` enum, dispatch, `bookmarks`, `file_ops`, `mutate`, `navigation`, `properties`, `search`, `transfers`, `tests`
- `transfers.rs` — transfer queue model and bottom queue panel
- `downloads.rs` — Google Drive -> local multi-worker downloads
- `uploads.rs` — local -> Google Drive multi-worker uploads
- `relay.rs` — server/cloud-to-cloud streaming relay (no local disk roundtrip)
- `work.rs` — dynamic work queue shared across transfer workers
- `conflict.rs` — unified file conflict prompt and batch resolution
- `undo.rs` — Ctrl+Z / Ctrl+Y undo/redo step journal
- `sync.rs` + `sync/` — sync `model`, `state`, `compare`, `execute`, and `tests`
- `sync_ui.rs` — Sync tab, Sync Options, Filter, Folder Browser, and Save Sync dialogs
- `tasks.rs` — scheduled tasks storage (`tasks.json`) and pure schedule math
- `tasks_os.rs` — OS scheduler jobs running due/login tasks while the app is closed
- `tasks_ui.rs` — Schedule tab and scheduled task editor dialog
- `compare.rs` — side-by-side/swipe image comparison and text diff viewer
- `compare_zoom.rs` — synchronized zoom and pan state for image comparisons

### Batch Rename & Quick Preview
- `batch_rename.rs` + `batch_rename/` — standalone Batch Rename logic, window/media UI (`ui.rs`), and `tests.rs`
- `media_rename.rs` — TMDB/TVDB media filename parser, search, and template renamer
- `rules_rename.rs` + `rules_rename/` — ReNamer-style 18-rule stack (`engine.rs`, `helpers.rs`, `tests.rs`)
- `rules_ui.rs` — Rules (Advanced) tab, preview table, analyzer, presets UI
- `rule_editor.rs` — Add/Edit Rule modal dialog
- `rules_meta.rs` — 21-category (130+ tags) metadata extractors (EXIF, ID3, PDF, etc.)
- `rules_script.rs` — PascalScript interpreter for the script rename rule
- `pascal_editor.rs` — PascalScript editor syntax diagnostics and wavy error underlines
- `preview.rs` + `preview/` — Space-bar quick look coordinator + `tiff.rs`, `media.rs`, `lightbox.rs`, `tests.rs`
- `preview_text.rs` — text/code/Markdown preview sheet
- `preview_pdf.rs` — multi-page PDF preview worker and viewer
- `preview_svg.rs` — sandboxed SVG/SVGZ rasterization and preview rotation/fill state
- `preview_webp.rs` — WebP lossless export and multi-format clipboard helpers for Quick Preview
- `preview_office.rs` — macOS Quick Look office preview and Windows preview adapter hooks
- `win_preview.rs` — Windows Shell `IPreviewHandler` STA COM host

### Plugins
- `plugins.rs` + `plugins/` — sandboxed JavaScript community plugins (`host.rs`, `sandbox.rs`, `fetch.rs`, `tests.rs`)
- `plugin_catalog.rs` — remote community plugin catalog and SHA-256 on-demand installer

### CLI & Visual Showcase
- `cli.rs` + `cli/` — rclone-style headless CLI commands (`args`, `resolve`, `list`, `sync_cmd`, `transfer`, `ops_cmd`, `speedtest`, `tests`)
- `showcase.rs` — mock-account headless screenshot scenes for READMEs (`docs/screenshots`)
