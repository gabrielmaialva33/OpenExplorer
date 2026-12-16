# Benchmarks & Performance Protocol

- Open Explorer must beat Air Explorer in every benchmark; any loss is a bug to fix.
- `bench/compare.ps1` measures both apps through Windows UI Automation (see `bench/README.md`).
  It drives both apps on screen (and temporarily sets Open Explorer to `-AtOnce 2` to match Air
  Explorer's free tier, restoring settings afterward), so **run it only when the maintainer asks**.
- **Alternating pairs**: always measure in alternating pairs (`old, new, old, new`), never one
  block per side — networks and machines drift minute to minute. For two builds, copy both test
  binaries and run them in turn.
- **Commit requirement**: every performance commit carries a before/after benchmark in its body
  (what was measured, conditions, numbers before and after, and the command to rerun it). If a
  change meant to be faster wasn't measured, say so explicitly.
- Scripts cited by a commit live in the repository (`bench/`), never in a scratchpad that
  disappears. Local copies: `pwsh bench/local-copy.ps1 -Old <exe> -New <exe>` on Windows,
  `pwsh bench/linux-copy.ps1 [-Old <ref>]` on Linux. See also `bench/pointer-dispatch.ps1` for
  input-to-present latency, `bench/headless-memory.ps1`, and `bench/test-ab.ps1`.
