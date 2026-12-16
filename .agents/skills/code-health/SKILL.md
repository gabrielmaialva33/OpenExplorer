---
name: code-health
description: Stateless Rust code-health checks and tree scans for Open Explorer (10+ line normalized clones, >150 KB file growth, >140-line functions, i18n catalog parity/unused keys, and CRLF line-ending verification). Use before concluding Mechanical or code changes, or to find clone/split candidates.
---

# Code Health (Rust & i18n)

Stateless, pure Python 3 stdlib check and scan for Open Explorer (`crates/**/*.rs` and
`crates/i18n/locales/`). Finishes in seconds with no external dependencies or persistent ledger.

## Commands

Run from the repository or worktree root:

```bash
python .agents/skills/code-health/scripts/code_health.py check [--base origin/main] [--strict]
python .agents/skills/code-health/scripts/code_health.py scan [--top 15]
```

## What It Checks

1. **Normalized Rust clones (`>= 10` lines)** across `crates/**/*.rs` (strips comments, collapses
   whitespace, normalizes string/numeric literals).
   - `check` flags clone families touching any changed `.rs` file.
   - `scan` ranks the top clone families across the workspace.
2. **Oversized files (`> 150 KB`) & huge functions (`> 140` lines)**:
   - `check` errors on new `.rs` files `> 150 KB`, warns when an already-oversized file
     (`main.rs`, `ui.rs`, `cli.rs`, `sync.rs`, `servers.rs`, etc.) grows, and flags `> 140`-line
     functions in changed files. Follow [crates/app/AGENTS.md](../../../crates/app/AGENTS.md) and
     extract a focused module instead of growing hotspots.
3. **i18n catalog parity & unused/missing keys**:
   - Checks `crates/i18n/locales/locales.json` and every `app/<id>.json` for valid UTF-8
     without BOM, sorted keys, CLDR plural base parity against `en.json`, `{{placeholder}}`
     matching, `t!`/`tr!`/`tn!`/`key!` macro references present in `en.json`, and unused keys.
4. **Bare-LF line endings**:
   - Verifies CRLF (`\r\n`) on changed/tracked text files while respecting `.gitattributes` LF
     exceptions (`tools/*.sh`, `bench/*.sh`, `.github/mac-check/*.sh`) and `Cargo.lock`.

## How Findings Route

- Pure module splits, dead-code/unused-key deletions, and identical clone deduplication run the
  **Mechanical lane** in [.agents/shared/phase-effort.md](../../shared/phase-effort.md).
- Behavior changes or bug fixes found while scanning stay separate from mechanical cleanups.
