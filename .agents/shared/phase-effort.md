# Phase Effort & Triage Lanes

Choose the lane and effort before spawning subagents. Keep `AGENTS.md` and
[keep-it-simple.md](keep-it-simple.md) binding in every lane.

## 1. Effort Routing

- **Default (full model / high rigor)**: planning, plan-checking, bug diagnosis, feature
  implementation, all review rounds and lenses, review fixes, and `qa` verdicts. **Never
  downgrade** diagnosis, architecture judgment, or review lenses for speed or diff size.
- **Lower effort allowed**: running pre-specified verification commands (`mbx test`,
  `code_health.py check`, `git ls-files --eol`), collecting outputs, or sorting catalog keys.
  If a command fails and needs diagnosis, escalate back to full rigor before editing.

## 2. Mechanical Lane (No Behavior Change)

Use only for pure structural work that changes zero user-visible behavior, wire formats, or
runtime logic:
- Splitting focused modules out of oversized files (`main.rs`, `ui.rs`, `cli.rs`, `sync.rs`,
  `servers.rs`).
- Deleting verified dead code or unused i18n catalog keys (`code_health.py`).
- Deduplicating identical 10+ line clones into one shared helper.

**Gate**: `mbx test` on affected crates + `mbx clippy` +
`python .agents/skills/code-health/scripts/code_health.py check` + **1 fresh general
reviewer** (skip lens fan-out unless lifetime/concurrency or destructive-safety paths moved).
If any edit alters logic or fails bounds, drop the item or move to the standard lane.

## 3. Improve Lane (`bench/` Optimization Tasks)

Use for open-ended speed/latency goals (`bench/compare.ps1`, `bench/linux-copy.ps1`,
`bench/pointer-dispatch.ps1`):
1. Record **baseline**, **metric**, **noise threshold**, and hard **guardrails** (all tests
   pass, no data-loss/UI-freeze regressions) before editing.
2. Form **one** hypothesis, implement it, and re-measure in **alternating pairs** (`old, new,
   old, new` per [benchmarks.md](benchmarks.md)).
3. Keep the change only if it beats the noise threshold and passes guardrails; otherwise revert.
   Log every attempt (hypothesis, numbers, kept/reverted, why) in `improve-log.md`.
4. Stop when target is reached, ideas are exhausted, or **3 consecutive attempts** finish flat
   (no gain above the noise threshold). Run `qa` + `review-loop` over the retained diff.
