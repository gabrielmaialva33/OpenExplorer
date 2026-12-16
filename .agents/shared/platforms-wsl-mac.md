# Platforms: Windows, Linux (WSL) & macOS

Windows, Linux (Wayland and X11), and macOS all ship. Windows-only code sits behind
`#[cfg(windows)]`; weigh Linux and macOS when changing shared code or bumping Rune.

## When to Test on Linux and macOS

Not every change needs Linux/macOS checks. Run `tools/wsl-test.ps1` and `tools/mac-check.ps1`
when the change touches:

- files and folders on the computer: copy, move, rename, delete, cancel, dates, permissions,
  links, part files (`ops`, `sync`, a transfer's local side, `undo`);
- paths and names: joining or splitting paths, separators, letter case (`ops::IGNORES_CASE`,
  `model::SHOWN_SEP`), drives and mounts, a test that builds a path;
- what the system provides: the keyring, the scheduler, the tray, icons, fonts, file dialogs;
- any `#[cfg(...)]` code, `std::os`, `libc`, or the `windows` crate;
- Rune's commit, a dependency added or its features changed, or the toolchain.

Anything else is checked on Windows alone: screens, text and catalogs, a cloud's or server's
protocol, or a CLI command that only calls existing code. State in one line:
`"Linux and macOS not checked: the change touches none of the system's parts."`

Shared code asks `ops::IGNORES_CASE` whether names differ only by case (true on Windows and
macOS) and writes paths shown to people with `model::SHOWN_SEP`, never `cfg!(windows)` or a
literal `\`; tests that check a shown path use them too.

## Linux (WSL `archlinux`)

- Run `pwsh tools/wsl-test.ps1 [cargo args]` (default: `test -p openexplorer --bin openexplorer`).
  `-Ref origin/main` runs main for comparison (tests pass on main; if one fails, check main
  before blaming the branch).
- **Guard**: Never run Windows `cargo` or `mbx` on `\\wsl.localhost\...`, and never run Linux
  git/cargo directly inside a Windows linked worktree (its `.git` points to a `C:/` path).
  Always invoke `pwsh tools/wsl-test.ps1` from the Windows worktree.
- How it works: it archives the worktree as on disk (uncommitted and new files included) through a
  private index (so the real index and shared stash are untouched) and unpacks it in
  `~/oe-wsl/<worktree>/src`; the target dir is `~/oe-wsl/<worktree>/target` (the first run builds
  cold, about 4 minutes). Run one command at a time per worktree.
- There is no desktop session, so GUI paths stay untested (`"built and tested in WSL, never run
  on a desktop"`). `wsl-test.ps1` unsets `DISPLAY` and `WAYLAND_DISPLAY`
  (`env -u DISPLAY -u WAYLAND_DISPLAY`) so keyring prompts or GTK dialogs never appear on the
  maintainer's screen via WSLg.
- The distro's package DB is old: never `pacman -Syu` (it moves Arch's `rustc`). Install the exact
  version `pacman` asks for from `https://archive.archlinux.org/packages/` with `pacman -U`, and
  name what you installed in your report.

## macOS (Type-Check & Real Mac Workflow)

- **Type-check on Windows**: `pwsh tools/mac-check.ps1 [-Package <crate>]` runs `clippy` for
  `aarch64-apple-darwin` using `zig cc`/`zig ar` (`tools/mac/`) as `ring`'s C compiler. Nothing
  links or runs — report it as `"macOS: type-checked only"`, never `"works on macOS"`.
- **Real Mac**: `.github/workflows/mac-check.yml` builds debug on GitHub's Apple Silicon runner,
  runs `cargo test --workspace`, takes headless and window pictures, and renames, uploads, and
  downloads for real. Use it for macOS-only code, a Rune bump, and before each release. Trigger
  from Actions on `main` or push a branch to `mac-check` (pushing requires the maintainer's yes
  first), then read the `mac-check` artifact (`steps.txt`, `tests.txt`, the PNGs).
