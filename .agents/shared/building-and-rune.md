# Building, mbx, Build-Lock Recovery & Rune Pins

## Worktrees vs. Main Checkout

- **Linked worktree** (`.git` is a file whose first line is `gitdir: .../.git/worktrees/<name>`)
  with `MBX_CACHE_DIR` set: run every target-writing Cargo command through `mbx` (`mbx build`,
  `mbx test`, `mbx clippy`, `mbx check`). `mbx` moves an existing `target` folder into its
  cache on the first build; leave the `target` link alone at the end and don't clean it.
- **Linked worktree without `MBX_CACHE_DIR`**: use plain `cargo`, and run `cargo clean` in the
  worktree when the task that built is done.
- **Main checkout** (`.git` is a folder): plain `cargo` only. Never run `mbx`, `mbx setup`, or
  `cargo clean` there — the maintainer builds and runs the app from that `target`.
- Never run `cargo fmt`: it rewrites dozens of unrelated files.

## Bounded `Access denied (os error 5)` Build-Lock Recovery

A link step or target write fails with `Access denied (os error 5)` for one of two reasons:

1. **Evicted `mbx` cache**: plain `cargo` ran in an `mbx`-linked worktree whose cache evicted
   `target`. Fix: run `mbx build`; **never** delete the `target` link.
2. **Running binary or example from this worktree**: a previous run of `openexplorer.exe` (or a
   background bench example) is still holding the executable or PDB.
   - Inspect only processes running from **this exact worktree path**:
     `Get-Process openexplorer -ErrorAction SilentlyContinue | Where-Object Path -eq "<worktree>\target\debug\openexplorer.exe"`
   - **Never** kill by process name (`taskkill /IM`, `Stop-Process -Name`, `pkill`): another
     `openexplorer.exe` may be the maintainer's own app or another worktree's session.
   - Stop only the PID(s) matching this worktree's exact exe path (or a helper PID you spawned),
     then retry the build **at most twice** (waiting a few seconds between tries).
   - If the lock belongs to another process or persists after 2 bounded retries, stop and report
     the locking path/PID rather than forcing or deleting `target`.

## Pinning and Moving Rune (`anomalyco/rune`)

- The toolchain in `rust-toolchain.toml` matches Rune's; bump it only when Rune does. Keep
  Rune's `[patch.crates-io]` table mirrored in the root `Cargo.toml`.
- Adding another crate from the Rune repository can move part of the Rune source to the newest
  `dev`. Verify `grep -o 'rune?branch=dev#[0-9a-f]*' Cargo.lock | sort | uniq -c` shows **one**
  commit, and repin any drifted crate with `cargo update -p <crate> --precise <locked rev>`.
- **Moving Rune** (`cargo update -p rune --precise <commit>`), before committing:
  1. Check the one-commit grep above.
  2. Sync `[patch.crates-io]` against Rune's root `Cargo.toml` at that commit.
  3. Run `pwsh tools/mac-check.ps1` (Rune's `dev` breaks macOS between commits: e.g. `7f5c0a18`
     failed to compile there).
  4. Search `gh api repos/anomalyco/rune/compare/<new>...dev` for later `fix(` commits naming a
     PR inside the range you bring in.
