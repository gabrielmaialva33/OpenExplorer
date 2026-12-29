# Open Explorer — agent guide

Every coding agent follows this file (`CLAUDE.md` and `GEMINI.md` point here). Open Explorer is
a Rust desktop file manager (local disks, Google Drive, OneDrive, Dropbox, MEGA, Backblaze B2,
Telegram, Seafile, FTP/SFTP/WebDAV) built on Rune (`anomalyco/rune`, `dev` branch pinned in `Cargo.lock`)
for Windows, Linux, and macOS.

The maintainer does not read code. Multiple agent sessions run concurrently in separate git
worktrees. Report results in plain words: what changed for the user, what was checked and how,
and what was not checked.

## Keep it simple

Do the simplest thing that fully does what was asked, fast on the normal path. Go beyond it
only to prevent lost or damaged files, acting on the wrong account or remote, leaked tokens, a
frozen UI, wrong data shown as right, or a slower normal path. A rare case only has to end
correct again by the next use. The closest shipped provider or dialog sets allowed structure.
Details and review rules: [.agents/shared/keep-it-simple.md](.agents/shared/keep-it-simple.md).

## Layout

- [crates/AGENTS.md](crates/AGENTS.md) — source atlas of all 13 workspace crates and what each owns.
- [crates/app/AGENTS.md](crates/app/AGENTS.md) — module map of `crates/app/src/` (keep new code out of the oversized files).
- `bench/` — Air Explorer comparison (`compare.ps1`, `local-copy.ps1`, `linux-copy.ps1`); `installer/` — Windows installer; `.github/workflows/release.yml` — builds and publishes the 3 platforms from a `v*` tag.
- `tools/` — `snap.ps1` (headless snapshots), `wsl-test.ps1` (Linux), `mac-check.ps1` (macOS), `bundle-linux.sh` (Linux AppImage/tarball packaging), `download-pr.ps1`, `third_party_notices.py` (app licences).
- `crates/app/src/cli.rs` (`cli/`) reaches every place the panes do; changes to paths, places, or refusals go through it too, with tests.

## Building & editing

- **Linked worktree** with `MBX_CACHE_DIR` set: run target-writing Cargo commands through `mbx`
  (`mbx build`, `mbx test`, `mbx clippy`, `mbx check`). Leave the `target` link alone when done.
  Without `MBX_CACHE_DIR`: plain `cargo`, then `cargo clean` when done.
- **Main checkout** (`.git` is a folder): plain `cargo` only. Never run `mbx`, `mbx setup`, or
  `cargo clean` there — the maintainer builds and runs from that `target`.
- Never run `cargo fmt` (rewrites unrelated files). Stop only this worktree's `openexplorer.exe`
  before building (by exact path/PID, never by name).
- **Working copy is CRLF** (`core.autocrlf=true`). Use editor tools or Python (`newline=''`,
  `\r\n`), never `sed -i` / `printf >>` / `cat >>`. New files must also be CRLF (except `*.sh`
  in `.gitattributes` and `Cargo.lock`). Verify with `git ls-files --eol <paths>` (`w/crlf`).
- Detailed runbooks:
  - Building, `Access denied (os error 5)` lock recovery, and Rune pinning: [.agents/shared/building-and-rune.md](.agents/shared/building-and-rune.md)
  - CRLF checks, Git Bash `/c/...` path rules, 8.3 short paths, and Claude hooks: [.agents/shared/windows-and-gitbash.md](.agents/shared/windows-and-gitbash.md)
  - Cache & disk cleanup (`mbx`, WSL `fstrim`, Cargo `rune-*`): [.agents/shared/disk-space.md](.agents/shared/disk-space.md)

## Platforms

- Windows-only code sits behind `#[cfg(windows)]`. Shared code asks `ops::IGNORES_CASE` for
  case folding and formats shown paths with `model::SHOWN_SEP`, never `cfg!(windows)` or `\`.
- Run `pwsh tools/wsl-test.ps1` and `pwsh tools/mac-check.ps1` only when changing local file
  ops, paths/names/case, OS integrations (keyring, tray, fonts, dialogs), `#[cfg]`/`libc`/
  `windows` code, Rune, or dependencies. Otherwise verify on Windows alone and report:
  `"Linux and macOS not checked: the change touches none of the system's parts."`
- Never run Windows `cargo`/`mbx` on `\\wsl.localhost\...`. WSL/macOS runbook: [.agents/shared/platforms-wsl-mac.md](.agents/shared/platforms-wsl-mac.md).

## UI text

- Languages live in `crates/i18n/locales/locales.json` and `crates/i18n/locales/app/<id>.json`.
- **No literal UI text**: every word is a sorted key (`<file or crate>.<words>`) in **every**
  catalog, translated (`en.json` is source/fallback). Use `t!`, `tr!`, `tn!` (CLDR plurals
  `base.one`/`base.other`, never `"item(s)"`). Placeholder mismatches fail the build; tests run
  under `test-portuguese`.
- Every language has `CHANGELOG.<id>.md` with matching `## X.Y.Z - date` headings; READMEs are
  `README.md` and `README.pt-BR.md`. Full catalog & language guide: [.agents/skills/l10n/SKILL.md](.agents/skills/l10n/SKILL.md).

## Behavior that must not change by accident

- **Drag and drop moves only within one place and copies between places.** One place is one
  local disk, one cloud/server account, or Google Drive folders visible to the same account.
  Ctrl copies. A drag from another app always copies (Rune's Windows drop target reports MOVE
  before our move runs, and some sources delete on that alone — never delete originals when the
  app carries the bytes).
- Scroll bars are always visible (`--scroll-bars always` in `main.rs`); don't switch to the
  Windows setting.

## Command line

`crates/app/src/cli.rs` (`cli/`) gives the app's actions rclone's commands through the app's own code. Any
plan adding or changing a user file/folder/account action must state whether the CLI gets it (same
PR, named follow-up, or screen-only with reason). Guide: [.agents/skills/command-line/SKILL.md](.agents/skills/command-line/SKILL.md).

## Tests & evidence

- **Default verdict is "not approved".** Done requires observed evidence: passing tests, checked
  snapshots, measured numbers. "It compiles" or another agent's word is not evidence.
- Run crate tests (`-p openexplorer --bin openexplorer -- <filter>`, since `app` is a binary) and
  `clippy` with no new warnings. On `Cargo.toml`/`Cargo.lock` changes, run
  `python tools/third_party_notices.py`, update `crates/app/THIRD-PARTY-NOTICES.txt`, and run
  the **whole** crate's tests (unfiltered, so the licences test runs).
- **Drop unaffected checks.** A bug fix's test must fail without the fix — verify once in a
  scratch copy (`git archive` or restoring bytes), never via `git stash`/`checkout`. Test
  assertions must reject any broken result (`is_some_and` not `<=`, UI elements by path + key,
  moves by delta).
- **Main is green** (`mbx test --workspace` and `mbx clippy --workspace --all-targets -- -D warnings`);
  tests must not touch saved user accounts/settings. Known timing flakes on main:
  `openexplorer-gdrive`'s 2 download-segment tests, and in WSL
  `tests::listing_transfers::a_drive_move_shows_as_google_answers_each_item` and
  `batch_rename::tests::a_server_batch_rename_shows_each_name_as_the_server_answers`. Rerun
  alone before blaming a branch; never edit a test just to make it pass.
- **Ignored tests by full module path only** (`cargo test -- --ignored --list <filter>` first;
  loose filters hit `servers::real` / real accounts). On Telegram, never send batches of small
  files per round.
- **Never drive the app on the maintainer's screen.** Capture UI headless via
  `pwsh tools/snap.ps1 -Theme Light [--window add-account|batch-rename|rule-editor] --scene NAME --snap out.png --size 1280x800 --scale 1 --settle`
  (build `-p openexplorer` first; add scenes in `scenes.rs` / `scenes/`, registered in `main.rs` and `windows.rs`; mock/crop local panes for PR shots).
  Report screen-only steps with code-backed expectations, and state exact unverified scope
  (`"built and tested in WSL, never run on a desktop"`, `"type-checked only"`).
- Benchmarks vs Air Explorer & alternating-pair protocol: [.agents/shared/benchmarks.md](.agents/shared/benchmarks.md).

## Git, commits and pull requests

- Commit titles/bodies and PR text are English (using English UI labels: "Accounts", `C:\Photos`),
  plain user-facing summary, and **no attribution lines** (`Co-Authored-By`, etc.).
- **Never pass Markdown inline via PowerShell (`gh pr create/edit/comment --body "..."`):**
  PowerShell treats backticks (`` ` ``) inside `"..."` as escape characters (`` `a ``, `` `r ``,
  `` `e `` turn into control characters and strip Markdown code/bold spans). Always write
  UTF-8 Markdown to a file (or pipe via stdin) and pass `--body-file <path>` (same for
  `git commit -F` when messages include backticks), then verify with `gh pr view <N> --json body`.
- PR merges use `Merge <what it brings> (#N)` (`gh pr merge --subject`).
- Never push, force-push, merge, tag (`v*` publishes a release), or open a PR without explicit
  maintainer approval for that action.
- Never use bare `git stash` (shared across worktrees); use a temporary commit instead.

## Parallel sessions

- Verify claims about other branches on **this** branch first (`git log`, `git grep`).
- Compare with `origin/main` after `git fetch origin` (local `main` may be stale). Rebase/squash
  onto your recorded `git merge-base origin/main HEAD` so another session's fetch doesn't shift
  your base unexpectedly.
- **Stop processes only by exact path or PID, never by name** (`Get-Process openexplorer | Where-Object Path -eq <worktree exe>`).
- **Files on disk are the proof; a subagent's reply is not.** Inspect the file, diff, or test
  output yourself before reporting done.

## Skills, rules and team

Canonical workflows live under `.agents/` (`.claude/` contains thin adapters pointing here):

- **Skills** (`.agents/skills/`): `cloud-provider`, `command-line`, `open-explorer-design`,
  `rebase`, `review-loop`, `release`, `l10n`, `code-health`.
- **Execution policy & lanes**: [.agents/shared/phase-effort.md](.agents/shared/phase-effort.md), [.agents/rules/workflow.md](.agents/rules/workflow.md).
- **Team** (`.agents/agents/`): `conductor` (lead), `plan-checker` (read-only plan audit),
  `developer` (code in brief's files, no git), `open-explorer-designer` (UI previews/code/snaps),
  `qa` (independent read-only verification), `docs-keeper` (docs/changelogs/skills).
