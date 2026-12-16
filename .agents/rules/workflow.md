---
trigger: always_on
---

# Open Explorer — Antigravity Subagents, Triage Lanes & End-of-Feature Checks

## Available custom subagents (`.agents/agents/`)
- `conductor`: leads the task, splits briefs, checks results, commits and opens PRs.
- `plan-checker`: checks a plan against the real code before writing code (read-only).
- `developer`: implements a brief in its worktree without running git.
- `open-explorer-designer`: designs/reviews/implements visible UI screens following `open-explorer-design`.
- `qa`: independent QA verification (tests, clippy, `git ls-files --eol` CRLF, i18n catalogs, diff, snapshots). Read-only.
- `docs-keeper`: keeps docs/READMEs/changelogs/skills/comments aligned with code.

## Triage lanes (`.agents/shared/phase-effort.md`)
Classify every change before delegating or reviewing:
- **Standard feature / bugfix**: `plan-checker` (when choosing a plan) -> `developer` or `open-explorer-designer` -> `qa` -> `review-loop` (all 3 reviewers in round 1).
- **Mechanical lane** (pure file splits out of `main.rs`/`ui.rs`, dead-code/unused-i18n removal, clone dedup with zero behavior change): `mbx test` + `mbx clippy` + `python .agents/skills/code-health/scripts/code_health.py check` + 1 fresh general reviewer.
- **Improve lane** (`bench/` performance tasks): baseline, hypothesis, alternating-pair measurements, `improve-log.md`, stop at target or 3 flat attempts, then `qa` + `review-loop`.

## Mandatory check at the end of every implemented feature
Before concluding any implemented feature or significant code change:
1. Invoke the `qa` subagent (`invoke_subagent`) to independently verify tests, CRLF line endings, i18n catalogs, and the diff.
2. Run a code review using the `review-loop` skill (`review only` for small changes, or full fix loop until clean for features; Mechanical lane uses 1 general reviewer).
3. Fix any blocking issues raised by `qa` or `review-loop` and re-verify before delivering the final summary.
