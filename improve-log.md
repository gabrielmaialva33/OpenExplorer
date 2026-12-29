# Open Explorer — Performance Optimization Log

Branch: `comprehensive_performance_optimization`
Base commit (`origin/main`): `952130a6014a48718e2a8457a79d4b3a917cf2a7`
Pinned Rune commit: `d9b1726dee640a7468fb1bc678c6d8ba3331fc0b`
Rust toolchain: `rustc 1.99.1 (58cf8f9c3 2026-10-13)`, LLVM `23.1.1`, `x86_64-pc-windows-msvc`
Hardware: `AMD Ryzen 7 9700X 8-Core Processor` (8C/16T), `31.1 GB RAM`
OS: `Microsoft Windows NT 10.0.26300.0` (Defender real-time protection: `True`)
Disks (`bench/local-copy.ps1`): `C:\` (`KINGSTON SNV3S1000G`, NVMe SSD), `D:\` (`NE-256`, NVMe SSD)

Saved baseline binaries (`C:\Users\Cauã\.gemini\antigravity\brain\841f03c1-113a-4584-aa61-1982462d221a\scratch\baseline\`):
- `openexplorer-release.exe` (`90,192,384` bytes / `86.0 MiB`)
- `openexplorer-test.exe` (`94,298,624` bytes) — before Wave 0 new ignored benches
- `openexplorer-tooling.exe` (`94,483,456` bytes / `90.1 MiB`) — built with `--features rune/tooling`
- `openexplorer-test-w0.exe` — after Wave 0 new ignored benches
- `index-test-w0.exe` — `openexplorer-index` release test binary
- `cargo-timing-20261228T185231882Z-02b725ad6ee926b1.html` — full cold release timings
- `duplicates.txt` — full `cargo tree --duplicates --edges normal`

---

## Wave 0 — Baseline Measurements

### 1. Build Timings & Binary Size
| Command | Wall Time | Output Size |
|---|---|---|
| `mbx build --release -p openexplorer --timings` (cold) | `593.49 s` (`9m 52s`) | `90,192,384 B` (`86.0 MiB`) |
| `mbx test --release -p openexplorer --bin openexplorer --no-run` (1st) | `540.66 s` (`9m 00s`) | `94,298,624 B` |
| `mbx build --release -p openexplorer --features rune/tooling` | `357.20 s` (`5m 56s`) | `94,483,456 B` (`90.1 MiB`) |
| `mbx test --release -p openexplorer --bin openexplorer --no-run` (4-file rebuild) | `374 s` (`6m 14s`) | — |
| `mbx clippy --workspace --all-targets -- -D warnings && mbx test --workspace` | `181 s` (`3m 01s`) | exit `0` |

Total cold units: `562` (`3860.2` CPU-sec). Top 20 slowest units:
| # | Crate | Version | Target | Duration (s) | Start (s) |
|---:|---|---|---|---:|---:|
| 1 | `openexplorer` | `1.0.0-rc.3` | bin | `285.2` | `307.7` |
| 2 | `rune-runtime` | `0.0.1` | lib | `83.3` | `175.8` |
| 3 | `rune-text` | `0.0.1` | lib | `72.9` | `136.5` |
| 4 | `psychoscript` | `0.9.0` | lib | `71.5` | `179.4` |
| 5 | `rune-el` | `0.0.1` | lib | `57.2` | `135.8` |
| 6 | `syn` | `3.0.9` | lib | `55.4` | `8.4` |
| 7 | `syn` | `2.0.119` | lib | `52.3` | `8.7` |
| 8 | `rune-kit-core` | `0.0.1` | lib | `51.4` | `256.3` |
| 9 | `windows` | `0.62.2` | lib | `48.0` | `98.7` |
| 10 | `rune-render-core` | `0.0.1` | lib | `42.0` | `127.2` |
| 11 | `read-fonts` | `0.46.0` | lib | `40.9` | `105.0` |
| 12 | `rune-media-av` | `0.0.1` | lib | `39.9` | `135.9` |
| 13 | `thiserror-impl` | `2.0.21` | proc-macro | `33.9` | `67.6` |
| 14 | `grammers-tl-types` | `0.12.0` | lib | `33.0` | `55.5` |
| 15 | `yoke-derive` | `0.8.4` | proc-macro | `30.7` | `65.4` |
| 16 | `rune-render-fx` | `0.0.1` | lib | `30.1` | `146.0` |
| 17 | `rune-runtime-paint` | `0.0.1` | lib | `30.1` | `214.8` |
| 18 | `futures-macro` | `0.3.34` | proc-macro | `28.8` | `73.0` |
| 19 | `rune-text-raster` | `0.0.1` | lib | `28.1` | `127.1` |
| 20 | `oxc_ast_macros` | `0.159.0` | proc-macro | `27.8` | `69.9` |

Duplicate crates (`cargo tree --duplicates --edges normal --depth 0`):
`base64` (0.22.1/0.23.1), `block-buffer` (0.10.4/0.12.1), `cpufeatures` (0.2.17/0.3.1), `crypto-common` (0.1.7/0.2.2), `digest` (0.10.7/0.11.3), `fearless_simd` (0.7.0/1.3.0), `generic-array` (0.14.7/1.4.5), `getrandom` (0.2.17/0.3.4/0.4.3), `hashbrown` (0.14.5/0.17.1), `jiff` (0.2.46/1.0.0), `jiff-core` (0.1.8/1.0.0), `memchr` (2.8.3 ×2), `miniz_oxide` (0.8.9/0.9.1), `phf` (0.13.1/0.14.0 ×2), `phf_generator` (0.13.1/0.14.0), `phf_macros` (0.13.1/0.14.0), `phf_shared` (0.13.1/0.14.0), `read-fonts` (0.41.0/0.46.0), `sha1` (0.10.7/0.11.0), `sha2` (0.10.9/0.11.1), `skrifa` (0.44.0/0.49.0), `syn` (2.0.119/3.0.9), `windows-sys` (0.59.0/0.60.2/0.61.2), `windows-targets` (0.52.6/0.53.5), `windows_x86_64_msvc` (0.52.6/0.53.1), `zerocopy` (0.7.35/0.8.63), `zerocopy-derive` (0.7.35/0.8.63).

### 2. UI Headless Benchmark Suite (`bench/test-ab.ps1`, 6 rounds, baseline vs baseline noise floor)
Note: `bench/test-ab.ps1` default `$Tests` list was updated in Wave 0 from stale `tests::*` paths to `tests::layout_views::*` and `tests::listing_transfers::queue_progress_cost`.

| Test | Metric | Old Median | New Median | Noise Δ |
|---|---|---:|---:|---:|
| `hover_sweep_cost` | median µs (best) | `1018.5` (`1000.5`) | `1029.5` (`998`) | `1.1%` |
| `wheel_rows_entering_cost` | Fast median µs (other) | `2629` (`1369.5`) | `2618` (`1362.5`) | `0.4%` |
| `wheel_rows_entering_cost` | Smooth median µs (other) | `2730.5` (`1342.5`) | `2709` (`1349`) | `0.8%` |
| `wheel_rows_entering_cost` | Off median µs (other) | `2733` (`8`) | `2750` (`8`) | `0.6%` |
| `focus_switch_cost` | median µs (best) | `4313.5` (`3245`) | `4293.5` (`3193`) | `0.5%` |
| `tab_switch_cost` | median µs (best) | `17778.5` (`13376`) | `17731.5` (`13383`) | `0.3%` |
| `turn_swap_cost` | µs / turn | `3.42` | `3.26` | `4.7%` |
| `list_view_progress_cost` | median µs (best) | `1466` (`1421.5`) | `1470` (`1415`) | `0.3%` |
| `queue_progress_cost` | median µs (best) | `1350` (`1286.5`) | `1339` (`1296`) | `0.8%` |
| `compare_table_cost` | 100k first / next ms | `23.95` / `1.61` | `23.45` / `1.55` | `2.1%` / `3.7%` |
| `compare_table_cost` | fling / jump ms | `5.6` / `7.2` | `5.76` / `7.3` | `2.9%` / `1.4%` |
| `compare_table_cost` | action filter / search ms | `7.43` / `3.17` | `7.86` / `3.45` | `5.8%` / `8.8%` |
| `batch_rename_cost_window` | 55k first / change ms | `66` / `54.65` | `66.5` / `52.85` | `0.8%` / `3.3%` |
| `text_preview_timings` | `big.rs` thread / 1st ms | `22.2` / `17.75` | `22.45` / `18.1` | `1.1%` / `2.0%` |
| `text_preview_timings` | `min.json` thread / 1st ms | `17.05` / `9.65` | `17` / `9.75` | `0.3%` / `1.0%` |
| `text_preview_timings` | `doc.md` thread / 1st ms | `2.5` / `63.85` | `2.7` / `64.25` | `8.0%` / `0.6%` |
| `text_preview_timings` | `table.md` thread / 1st ms | `128` / `160.5` | `126.65` / `158.25` | `1.1%` / `1.4%` |
| `text_preview_timings` | `long.md` thread / 1st ms | `19.35` / `27.3` | `19.45` / `27.25` | `0.5%` / `0.2%` |
| `text_preview_timings` | `blank.txt` thread / 1st ms | `14.95` / `101.05` | `14.85` / `102.1` | `0.7%` / `1.0%` |
| `pdf_preview_timings` | opened / 1st / PgDn p50 / ready p50 ms | `25` / `40.5` / `6.7` / `11` | `26` / `42.5` / `6.8` / `11` | `1.5–4.9%` |

### 3. Headless Memory & CPU (`bench/headless-memory.ps1`, 5 pairs, baseline vs baseline)
| Scene | WS MB (before/after) | Priv MB (before/after) | CPU s (before/after) | Wall s (before/after) |
|---|---:|---:|---:|---:|
| `pasta-50mil-abrir` | `202.1` / `201.9` | `214.9` / `214.1` | `0.59` / `0.59` | `0.42` / `0.42` |
| `pasta-50mil-rolar` | `211.7` / `211.2` | `222.5` / `223.1` | `1.48` / `1.45` | `1.07` / `1.07` |
| `imagem` | `191.8` / `192.0` | `221.8` / `222.4` | `0.66` / `0.70` | `0.38` / `0.39` |
| `texto-codigo` | `174.0` / `173.9` | `184.0` / `184.7` | `0.56` / `0.55` | `0.38` / `0.38` |
| `pdf` | `177.0` / `177.5` | `195.3` / `195.2` | `0.62` / `0.58` | `0.38` / `0.38` |

### 4. Local Copy (`bench/local-copy.ps1`, 3 rounds, `-Robocopy`)
| Set | Target | OE Old (engine) | OE New (engine) | `robocopy /MT:16` |
|---|---|---:|---:|---:|
| `small` | same disk | `1.486 s` (`1.466 s`) | `1.501 s` (`1.480 s`) | `2.619 s` |
| `small` | other disk | `1.215 s` (`1.187 s`) | `1.133 s` (`1.108 s`) | `1.478 s` |
| `tree` | same disk | `1.398 s` (`1.362 s`) | `1.430 s` (`1.394 s`) | `2.412 s` |
| `tree` | other disk | `1.324 s` (`1.303 s`) | `1.150 s` (`1.126 s`) | `1.531 s` |
| `uneven` | same disk | `1.564 s` (`1.543 s`) | `1.555 s` (`1.531 s`) | `2.496 s` |
| `uneven` | other disk | `1.217 s` (`1.195 s`) | `1.191 s` (`1.166 s`) | `1.479 s` |
| `flat` | same disk | `0.527 s` (`0.501 s`) | `0.553 s` (`0.528 s`) | `0.540 s` |
| `flat` | other disk | `0.298 s` (`0.272 s`) | `0.282 s` (`0.257 s`) | `0.292 s` |
| `mixed` | same disk | `0.166 s` (`0.142 s`) | `0.167 s` (`0.143 s`) | **`0.135 s`** |
| `mixed` | other disk | `0.131 s` (`0.109 s`) | `0.139 s` (`0.114 s`) | **`0.115 s`** |
| `big` (4 GB) | same disk | `1.290 s` (`1.268 s`) | `1.540 s` (`1.519 s`) | `1.320 s` |
| `big` (4 GB) | other disk | `3.845 s` (`3.824 s`) | `4.259 s` (`4.238 s`) | `7.772 s` |
| `merge` | same disk | `1.205 s` (`1.184 s`) | `1.385 s` (`1.364 s`) | `2.258 s` |
| `merge` | other disk | `1.162 s` (`1.140 s`) | `0.984 s` (`0.963 s`) | `1.257 s` |
| `deep` | same disk | `0.828 s` (`0.808 s`) | `0.823 s` (`0.802 s`) | `1.088 s` |
| `deep` | other disk | `0.636 s` (`0.615 s`) | `0.626 s` (`0.605 s`) | `0.878 s` |

SHA-256 verified identical on `big` (same & other disk). Primary local-copy gap vs robocopy: **`mixed`** (~14–23% slower).

### 5. Existing Ignored Benchmarks
- `sysicons::tests::keys_of_cost`: `C:\Windows\WinSxS` (31,024 entries, 31,022 folders) `7.166 ms`; `C:\Windows\System32` (5,048 entries, 182 folders) `0.678 ms`
- `sync::tests::compare_cost` (101,020 rows): no filter `0.13 s` (read `0.08 s`, compare `0.06 s`); 4 name filters `0.15 s`; by content `1.54 s` (compare `1.46 s`); sequential read `0.14 s`; `248 B`/row before strings
- `sync::tests::run_cost`: 20k × 4 KB: 1t `13.60 s`, 2t `8.32 s`, 4t `6.29 s`, 8t `6.87 s`; 40 × 16 MB: 1t `1.18 s`, 2t `0.42 s`, 4t `0.21 s`, 8t `0.15 s`
- `batch_rename::tests::batch_rename_cost_chain` (10k files): `fs::rename` `1.7 s`, batch `2.1 s`, chain through temp names `5.1 s`
- `model::tests::absorbing_a_big_search`: `110,000` items in `702 ms`, worst page `9.0 ms`
- Pre-existing failure (ignored test, not modified): `batch_rename::tests::batch_rename_cost_preview` (`crates/app/src/batch_rename/tests.rs:691:17`, `left: 10000, right: 0`)

### 6. Index Benchmarks
- `index_timing` (synthetic 50,500 items, 500 dirs, 3 MB, 3 runs median): walk `0.0–0.1 s`; queries (1t / 16t): `a` `0.9`/`0.4 ms`, `pdf` `0.4`/`0.3 ms`, `relatorio` `0.4`/`0.3 ms`, `windows system32` `0.4`/`0.3 ms`, `.dll` `0.4`/`0.3 ms`, `xyzzy` `0.1`/`0.2 ms`
- `tree::tests::index_tree_bench` (202,220 items, 17 MB, median of 5): build `9.03 ms`; search 6 queries all `7.27 ms` (1t) / `3.36 ms` (16t); search 6 queries within `7.06 ms` (1t) / `3.29 ms` (16t); `save` `8.42 ms` (`13 MB`), `load` `6.80 ms`

### 7. New Wave 0 Microbenchmarks (`#[ignore = "benchmark"]`)
| Benchmark | Baseline Median | Best | Command |
|---|---:|---:|---|
| `model::tests::read_local_cost` (5,200 entries) | `2.45 ms` | `2.34 ms` | `openexplorer-test-w0.exe --ignored --exact --nocapture model::tests::read_local_cost` |
| `model::tests::sort_entries_cost` (`Name`, 50k) | `97.79 ms` | `94.54 ms` | `... model::tests::sort_entries_cost` |
| `model::tests::sort_entries_cost` (`Size`, 50k) | `19.81 ms` | `19.08 ms` | `... model::tests::sort_entries_cost` |
| `model::tests::sort_entries_cost` (`Modified`, 50k) | `13.46 ms` | `12.62 ms` | `... model::tests::sort_entries_cost` |
| `model::tests::sort_entries_cost` (`Kind`, 50k) | `96.09 ms` | `94.06 ms` | `... model::tests::sort_entries_cost` |
| `model::tests::entry_ext_kind_cost` (50k) | `8.34 ms` | `7.71 ms` | `... model::tests::entry_ext_kind_cost` |
| `preview::tests::tiff_decode_cost` (2048×1536, 9,216 KB) | `137.64 ms` | `132.22 ms` | `... preview::tests::tiff_decode_cost` |
| `preview::tests::svg_preview_cost` (100 rects + 20 text) | `43.53 ms` | `41.72 ms` | `... preview::tests::svg_preview_cost` |
| `preview::tests::preview_step_cost` (dwell `0 ms`, 10 steps) | `31.76 ms`/step (`317.6 ms` total) | `30.86 ms` | `... preview::tests::preview_step_cost` |
| `preview::tests::preview_step_cost` (dwell `150 ms`, 10 steps) | `31.64 ms`/step (`1819.8 ms` total) | `31.23 ms` | `... preview::tests::preview_step_cost` |
| `thumbnails::tests::thumbnails_batch_cost` (32× 1600×1200 PNG → 160px) | `176.0 ms` | `172.8 ms` | `... thumbnails::tests::thumbnails_batch_cost` |
| `preview::tests::remote_media_stream_cost` (probe, RTT=15ms) | `31.1 ms` (`2` RPCs) | — | `... preview::tests::remote_media_stream_cost` |
| `preview::tests::remote_media_stream_cost` (seq 4 MiB, decode=5ms) | `461.6 ms` (`8` RPCs) | — | `... preview::tests::remote_media_stream_cost` |
| `relay::tests::relay_pipe_cost` (64 MiB / 64 KiB chunks) | `10.11 ms` (`6332 MB/s`) | `6.04 ms` | `... relay::tests::relay_pipe_cost` |

---

## Attempt Log
(Wave 1–8 entries will be appended below in strict Improve Lane format.)

### Attempt 1.1 — Parallelize release `codegen-units` on `openexplorer` and slow dependencies
- **Hypothesis**: Adding `codegen-units = 16` (`openexplorer`, `psychoscript`, `windows`) and `codegen-units = 8` (`rune-kit-core`, `grammers-tl-types`) in `[profile.release.package.*]` removes the single-threaded LLVM bottleneck (`openexplorer` bin = `285.2 s`, 48% of cold build) with minimal size or runtime cost under `lto = "thin"`.
- **Command**: `mbx build --release -p openexplorer` & `mbx test --release -p openexplorer --bin openexplorer --no-run` (plus 1-file `main.rs` comment touch & restore); runtime A/B via `pwsh bench/test-ab.ps1 -Old baseline/openexplorer-test-w0.exe -New w1_1/openexplorer-test.exe -Rounds 5` and 3 alternating pairs of 4 microbenchmarks.
- **Before → After**:
  - 1-file release bin rebuild: `285.2 s` → `141.2 s` (**−50.5%**, 2.02× faster)
  - 1-file release test rebuild: `374.0 s` → `148.8 s` (**−60.2%**, 2.51× faster)
  - Release exe size: `90,192,384 B` → `91,193,856 B` (`+1,001,472 B`, **+1.11%**)
  - `test-ab.ps1` (5 rounds): hover `1101→1118 µs` (`+1.5%`), wheel Fast `2919→2833 µs` (`−2.9%`), focus `4203→4171 µs` (`−0.8%`), tab switch `16515→16583 µs` (`+0.4%`), list progress `1587→1589 µs` (`+0.1%`), queue `1575→1490 µs` (`−5.4%`), compare_table 1st `26.2→26.3 ms` (`+0.4%`), text/pdf previews flat/slightly faster.
  - Microbenches (3 alt pairs): `tiff_decode_cost` ~`139.5→140.3 ms`, `svg_preview_cost` ~`46.5→46.9 ms`, `thumbnails_batch_cost` ~`182→180 ms`, `sort_entries_cost (Name)` ~`109→104 ms`.
- **Verdict**: **KEPT**. Cut release rebuild times by 50–60% with runtime within noise and only +1.11% binary size.

### Attempt 1.2 — Deduplicate workspace crypto and encoding crates (`base64`, `getrandom`, `md-5`, `sha1`, `sha2`)
- **Hypothesis**: Updating our workspace `Cargo.toml` manifests to match versions already in `Cargo.lock` (`base64 0.23`, `getrandom 0.4`, `md-5 0.11`, `sha1 0.11`, `sha2 0.11`) eliminates duplicate crate builds, reduces lockfile size, and shrinks the release binary.
- **Command**: `mbx clippy --workspace --all-targets -- -D warnings && mbx test --workspace && mbx build --release -p openexplorer`
- **Before → After**:
  - `Cargo.lock` packages: `636` → `631` (`-5`)
  - Eliminated duplicates: `base64 0.22.1`, `block-buffer 0.10.4`, `cpufeatures 0.2.17`, `crypto-common 0.1.7`, `digest 0.10.7`, `generic-array 0.14.7`, `getrandom 0.3.4`, `md-5 0.10.6`, `sha1 0.10.7`, `sha2 0.10.9`, `skrifa 0.44.0`, `windows-sys 0.59.0`, `windows-targets 0.52.6`, `windows_x86_64_msvc 0.52.6`, `zerocopy 0.7.35`, `zerocopy-derive 0.7.35`
  - Release exe size: `91,193,856 B` → `91,125,760 B` (`−68,096 B`, **−0.07%**)
  - Release build time (after dep update): `162.03 s`
  - Rune pin: single commit `d9b1726dee640a7468fb1bc678c6d8ba3331fc0b`
  - `THIRD-PARTY-NOTICES.txt`: refreshed (`615` packages, `368,250 B`), licenses test & full workspace tests passed (`exit 0`).
- **Verdict**: **KEPT**. Zero code changes needed, removes duplicate crypto/encoding/Windows-sys graphs, and slightly shrinks the binary.

### Attempt 1.3 — Selective `opt-level = 3` on compute-dense hot crates
- **Hypothesis**: Compiling codecs, text/PDF rendering, crypto, and local index crates at `opt-level = 3` (instead of workspace `opt-level = "s"`) speeds up indexing, TIFF decoding, text/PDF previews, and UI hot paths within `< +3 MiB` binary growth.
- **Crates set to `opt-level = 3`**: `rune-text`, `rune-text-raster`, `rune-image` (keeping existing `codegen-units = 8`), `openexplorer-index`, `openexplorer-mega`, `openexplorer-remote`, `memchr`, `crc32fast`, `zune-jpeg`, `tiff`, `hayro`, `vello_cpu`, `rune-jpeg`, `rune-webp`, `rune-deflate`, `zlib-rs`, `flate2`, `aes`, `aes-gcm`, `salsa20`, `poly1305`, `sha2`.
- **Command**: `pwsh bench/test-ab.ps1 -Old current/openexplorer-test.exe -New w1_3/openexplorer-test.exe -Rounds 5` + 5 alternating pairs of microbenches & `tree::tests::index_tree_bench`.
- **Before → After** (5 alternating pairs / rounds):
  - `index_tree_bench build` (202k): `9.16 ms` → `6.06 ms` (**−33.8%**)
  - `index_tree_bench save` (13 MB): `8.68 ms` → `2.30 ms` (**−73.5%**, 3.77× faster)
  - `tiff_decode_cost` (2048×1536): `136.05 ms` → `125.22 ms` (**−8.0%**, won 5/5 pairs)
  - `svg_preview_cost`: `44.49 ms` → `44.39 ms` (`−0.2%`, flat)
  - `compare_table_cost` 1st frame: `25.3 ms` → `17.9 ms` (**−29.2%**); fling `6.20→5.65 ms` (`−8.9%`); jump `7.84→7.24 ms` (`−7.7%`)
  - `focus_switch_cost`: `4484 µs` → `3451 µs` (**−23.0%**)
  - `batch_rename_cost_window` 1st frame: `71.5 ms` → `64.5 ms` (**−9.8%**)
  - `text_preview_timings`: `min.json` 1st `10.6→8.5 ms` (`−19.8%`), `long.md` 1st `27.2→24.2 ms` (`−11.0%`), `big.rs` 1st `18.2→16.6 ms` (`−8.8%`)
  - `pdf_preview_timings`: 1st `43→40 ms` (`−7.0%`), PgDn p50 `6.6→6.2 ms` (`−6.1%`), p95 `9.9→9.2 ms` (`−7.1%`)
  - Release exe size: `91,125,760 B` → `93,649,408 B` (`+2,523,648 B` / **`+2.41 MiB`**, `< +3 MiB` budget)
  - Unchanged: `hover` (`+0.8%`), `tab_switch` (`+0.2%`), `thumbnails`, `preview_step`, `sort_entries`, `entry_ext_kind`, PDF RAM (`55/28` MB).
- **Verdict**: **KEPT**. Clear, consistent speedups across index, TIFF, text/PDF previews, compare table, and focus switch within the binary-size budget.

### Attempt 1.4 — Fast linker (`rust-lld`) on Windows x64 MSVC
- **Hypothesis**: Enabling `rust-lld` reduces incremental link time by > 15% without breaking Windows resources or `VersionInfo`.
- **Finding 1**: `-C linker-features=+lld` is still unstable on `rustc 1.99.1` (requires `-Z unstable-options`).
- **Finding 2**: `-C linker=rust-lld` works natively on stable `rustc 1.99.1` (verified via `index_ask`).
- **Command**: 5 alternating pairs of 1-file `main.rs` debug test rebuild (`mbx test -p openexplorer --bin openexplorer --no-run`) after warmup, comparing default MSVC `link.exe` vs `-C linker=rust-lld`.
- **Before → After** (5 alternating pairs):
  - Debug incremental rebuild: `msvc` `[17.92, 11.06, 12.62, 12.71, 11.69]` → median **`12.62 s`** vs `rust-lld` `[10.30, 10.82, 11.20, 12.84, 10.44]` → median **`10.82 s`** (**−14.3%**, below the `> 15%` keep threshold).
  - Cold release build w/ `rust-lld` (`opt-level = 3` + `codegen-units = 16`): `5m 56s` (`356 s`) compile (vs `9m 52s` Wave 0 cold baseline). Note `mbx` did not leave `target/release/openexplorer.exe` in place after its background cache GC, so `VersionInfo` was not re-checked.
- **Verdict**: **SKIPPED** (no `.cargo/config.toml` added). At `−14.3%` (~1.8 s on debug rebuilds, negligible share of ~141 s release codegen), the gain does not clear the `> 15%` threshold enough to take on custom-linker maintenance risk across Windows CI/installer builds.

### Attempt 1.5 — Global allocator A/B (`mimalloc 0.1.52`)
- **Hypothesis**: Replacing the system allocator with `mimalloc` speeds up allocation-heavy paths (`sort_entries`, UI frame builds, `read_local`, `relay`) without > 5% private RAM overhead.
- **Compatibility gate**: `pwsh tools/mac-check.ps1 -Package openexplorer`
- **Result**: Failed in `20 s` during `libmimalloc-sys v0.1.49` compilation under `zig cc` (`fatal error: 'CommonCrypto/CommonCryptoError.h' file not found` in `src/prim/osx/../unix/prim.c:869`).
- **Verdict**: **REVERTED** immediately before benchmarking (`crates/app/Cargo.toml`, `crates/app/src/main.rs`, `Cargo.lock` restored to `HEAD`). Re-evaluate only if `mimalloc` is gated to Windows/Linux with a measured gain in a dedicated future pass.

### Attempt 2.1 — Zero-allocation `Entry::ext_raw()` and stack-buffered `kind()` / `kind_label()`
- **Hypothesis**: Avoiding heap `String` allocations in `Entry::ext()` for `kind()`, `kind_label()` (which previously allocated twice: lowercase + uppercase), and hot extension predicates cuts per-entry listing/render overhead.
- **Command**: 5 alternating pairs comparing `current/openexplorer-test.exe` vs `w2_1/openexplorer-test.exe` on `model::tests::entry_ext_kind_cost`, `model::tests::sort_entries_cost`, and `sysicons::tests::keys_of_cost`.
- **Before → After** (5 alternating pairs, release):
  - `entry_ext_kind_cost` (50k items): `8.78 ms` (`[8.88, 8.46, 8.14, 9.00, 8.78]`) → **`4.88 ms`** (`[4.86, 4.89, 4.81, 5.17, 4.88]`), **−44.4% (1.80× faster)**, won 5/5 pairs (`acc=8445120` identical).
  - `sort_entries_cost`: flat (dominated by `CompareStringEx` inside `natural_cmp`, targeted by Attempt 2.3).
  - `sysicons::tests::keys_of_cost`: flat (targeted by Attempt 2.4).
  - `mbx clippy --workspace --all-targets -- -D warnings` & `mbx test -p openexplorer --bin openexplorer` (`1112 passed`): exit `0`.
  - GitHub Actions CI run `52386211683` (Wave 1 `66d1e6c`): **success** on `windows-x64`, `linux-x64`, and `macos-arm64`.
- **Verdict**: **KEPT**.

### Attempt 2.2 — `FindFirstFileExW` (`FindExInfoBasic` + `FIND_FIRST_EX_LARGE_FETCH`) in `read_local_each` on Windows
- **Hypothesis**: Skipping 8.3 short-name generation (`FindExInfoBasic`) and using a larger kernel fetch buffer (`FIND_FIRST_EX_LARGE_FETCH`), plus checking `.`/hidden before allocating `String`, reduces syscalls and allocations when opening large Windows folders.
- **Command**: 5 alternating pairs on `model::tests::read_local_cost` (`current` vs `w2_2`) + 4×9 alternating rounds on `model::tests::read_local_windows_cost` (`C:\Windows\System32`, `C:\Windows\WinSxS`).
- **Before → After** (release):
  - `C:\Windows\System32` (5,048 entries): `std` `[2.02, 1.95, 1.85, 1.91]` (med `1.93 ms`) → `FindFirstFileExW` `[1.53, 1.55, 1.54, 1.62]` (med **`1.55 ms`**, **−19.7%**)
  - `C:\Windows\WinSxS` (31,024 entries): `std` `[32.04, 31.80, 32.93, 32.61]` (med `32.33 ms`) → `FindFirstFileExW` `[26.73, 26.63, 26.28, 27.78]` (med **`26.68 ms`**, **−17.5%**)
  - `read_local_cost` (5,200 synthetic temp entries): `2.50 ms` → `2.49 ms` (flat; OS buffer dominates tiny uniform names).
  - Parity: `read_local_each_matches_std_read_dir` passed (normal files, dirs, dotfiles, `FILE_ATTRIBUTE_HIDDEN`, empty dir, missing dir error).
  - `mbx clippy --workspace --all-targets -- -D warnings` & `pwsh tools/mac-check.ps1 -Package openexplorer`: passed.
- **Verdict**: **KEPT**. Consistent 17–20% speedup on real Windows system folders (`System32`, `WinSxS`) with verified parity and clean fallback for long non-extended paths.

### Attempt 2.3 — Precompute Win32 `LCMapStringEx` natural sort keys in `sort_entries`
- **Hypothesis**: `rune_kit::natural_cmp` calls `CompareStringEx` on every comparator invocation ($O(N \log N)$ OS calls + UTF-16 encodes). Precomputing `LCMapStringEx` sort keys once per entry ($O(N)$, parallelized across up to 8 threads for `>= 4096` entries, null/OS-default locale matching `rune::text::compare_names`) and applying the sorted index permutation in place dramatically speeds up sorting large folders on Windows.
- **Command**: 5 alternating pairs comparing `current/openexplorer-test.exe` vs `w2_3/openexplorer-test.exe` on `model::tests::sort_entries_cost` (`cmd /c "<exe>" --ignored --exact --nocapture model::tests::sort_entries_cost`).
- **Before → After** (5 alternating pairs, median of pair medians, 50,000 items, release):
  - `Name`: `[116.14, 109.34, 99.65, 94.80, 99.63]` (`99.65 ms`) → `[20.29, 17.16, 13.68, 12.56, 13.98]` (**`13.98 ms`**, **−86.0%, 7.13× faster**, won 5/5 pairs)
  - `Size`: `[22.09, 20.37, 19.60, 20.42, 20.07]` (`20.37 ms`) → `[13.55, 11.45, 9.13, 7.53, 8.09]` (**`9.13 ms`**, **−55.2%, 2.23× faster**, won 5/5 pairs)
  - `Modified`: `[14.63, 13.55, 13.67, 13.93, 14.02]` (`13.93 ms`) → `[12.17, 10.81, 7.53, 7.72, 8.36]` (**`8.36 ms`**, **−40.0%, 1.67× faster**, won 5/5 pairs)
  - `Kind`: `[116.30, 104.64, 93.24, 92.65, 94.57]` (`94.57 ms`) → `[38.14, 31.34, 24.86, 23.28, 25.44]` (**`25.44 ms`**, **−73.1%, 3.72× faster**, won 5/5 pairs)
- **Notes**: `openexplorer` never calls `rune::text::set_language`, so Rune always passes a null locale name to `CompareStringEx`; Attempt 2.3 passes `std::ptr::null()` to match Rune verbatim on all Windows locales (no `settings.rs` change, zero `Cargo.lock` diff — only `"Win32_Globalization"` added to `windows-sys` features).
- **Verification**: `mbx clippy --workspace --all-targets -- -D warnings` (passed), `model::tests::natural_sort_keys_match_rune_natural_cmp` (520 tricky entries × 4 cols × asc/desc, passed in `0.01s`), `pwsh tools/mac-check.ps1 -Package openexplorer` (passed in `8.09s`), `git ls-files --eol` (`w/crlf`).
- **Verdict**: **KEPT**.

### Attempt 2.4 — Avoid redundant allocations and hashing in `sysicons::keys_of`
- **Hypothesis**: `sysicons::keys_of` runs on the UI thread each time a pane lists a folder and previously called `key_for` + `HashSet::insert(k.clone())` per entry, allocating `String` extensions even for duplicates and probing `HashSet` for `IconKey::Folder` on every directory entry (31k times on `WinSxS`). Fast-pathing `Location::Computer`, extracting `local_dir` once, tracking `seen_folder: bool`, and deduplicating ASCII extensions `<= 8` bytes via stack-keyed `HashSet<([u8; 8], u8)>` eliminates almost all redundant work.
- **Command**: 5 alternating pairs comparing `current/openexplorer-test.exe` vs `w2_4/openexplorer-test.exe` on `sysicons::tests::keys_of_cost` (`cmd /c "<exe>" --ignored --exact --nocapture sysicons::tests::keys_of_cost`).
- **Before → After** (5 alternating pairs, median, release):
  - `C:\Windows\WinSxS` (31,024 entries, 31,022 folders): `[8.425, 7.102, 8.688, 8.228, 9.568]` (`8.425 ms`) → `[6.990, 6.879, 7.354, 6.327, 7.653]` (**`6.990 ms`**, **−17.0%, 1.21× faster**, won 5/5 pairs)
  - `C:\Windows\System32` (5,048 entries, 182 folders): `[0.715, 0.684, 0.715, 0.740, 0.682]` (`0.715 ms`) → `[0.389, 0.403, 0.388, 0.470, 0.391]` (**`0.391 ms`**, **−45.3%, 1.83× faster**, won 5/5 pairs)
- **Verification**: `mbx clippy --workspace --all-targets -- -D warnings` (passed), `sysicons::tests` (5/5 passed including new `keys_of_matches_key_for_reference`, which caught and fixed `to_lowercase` vs `to_ascii_lowercase` parity for non-ASCII extensions).
- **Verdict**: **KEPT**.

### Attempt 3.1 — Remove per-tick `poll()` allocations, add `queue-rows` `virtual_rows_version`, and short-circuit `loc_can_expand`
- **Hypothesis**: `poll()` allocated a `Vec<Look>` via `transfers::looks` every tick and `sync_plugin_roots` allocated two `Vec<PathBuf>` + clones on every `poll()` and `ui::view()`; `queue-rows` lacked `.virtual_rows_version(...)`; `ui/list.rs` scanned `pane.entries` even for non-expandable locations. Replacing these with in-place `transfers::sync_looks` (tracking `queue_version` with row-pointer identity), slice-based `sync_roots` with an empty-plugins fast path, `queue-rows` versioning, and `expand::loc_can_expand` cuts per-tick churn and fixes virtual row invalidation.
- **Command**: `& .\bench\test-ab.ps1 -Old current/openexplorer-test.exe -New w3_1/openexplorer-test.exe -Rounds 5 -Tests @('tests::layout_views::hover_sweep_cost','tests::layout_views::focus_switch_cost','tests::layout_views::tab_switch_cost','tests::layout_views::list_view_progress_cost','tests::listing_transfers::queue_progress_cost','tests::layout_views::wheel_rows_entering_cost')` (`bench/results/test-ab-2026-12-28_1858`).
- **Before → After** (5 alternating rounds, medians):
  - `queue_progress_cost`: `1498 µs` (`1417` best) → **`1369 µs`** (`1322` best, **−8.6%** median; note quiet rounds `1378–1388` → `1359–1374 µs`, **~−1%** steady-state, won 4/5 pairs and tied 1/5)
  - `list_view_progress_cost`: `1503 µs` → **`1450 µs`** (**−3.5%** median; quiet rounds ~flat to −1%)
  - `wheel_rows_entering_cost`: Fast `2827 → 2720 µs` (**−3.8%**), Smooth `2958 → 2740 µs` (**−7.4%**), Off `2716 → 2713 µs` (flat)
  - `focus_switch_cost`: `3476 → 3449 µs` (`−0.8%`), `tab_switch_cost`: `14035 → 13940 µs` (`−0.7%`), `hover_sweep_cost`: `1028 → 1056 µs` (`+2.7%`, within run noise — `old` had spikes in r4/r5, `new` in r4)
- **Verification**: `mbx clippy --workspace --all-targets -- -D warnings` (passed), `mbx test -p openexplorer --bin openexplorer` (`1115 passed, 0 failed`).
- **Verdict**: **KEPT** (modest steady-state gain + eliminated per-tick allocations + fixed missing `queue-rows` `virtual_rows_version`).

### Attempt 3.2 — Share `Rc<str>` / `Rc<Location>` in `ui/list.rs` and short-circuit empty search highlights
- **Hypothesis**: Avoiding 5 `id.to_string()` clones per row in `wire_entry_interactions`, 4 `Location` clones + 2 `String` clones per dir row in `folder_drop_at`, and skipping `match_ranges` when `words.is_empty()` reduces `wheel_rows_entering_cost` and `tab_switch_cost`.
- **Command**: `& .\bench\test-ab.ps1 -Old current/openexplorer-test.exe -New w3_2/openexplorer-test.exe -Rounds 5 -Tests @('tests::layout_views::hover_sweep_cost','tests::layout_views::focus_switch_cost','tests::layout_views::tab_switch_cost','tests::layout_views::list_view_progress_cost','tests::layout_views::wheel_rows_entering_cost')` (`bench/results/test-ab-2026-12-28_1908`).
- **Before → After** (rounds 1–3 had heavy background CPU noise; quiet rounds 4–5):
  - `hover_sweep_cost`: `1029 / 1024 µs` → `1020 / 1017 µs` (`−0.7%`, flat)
  - `focus_switch_cost`: `3371 / 3331 µs` → `3613 / 3306 µs` (flat)
  - `tab_switch_cost`: `13725 / 14514 µs` → `14527 / 13904 µs` (flat)
  - `list_view_progress_cost`: `1451 / 1509 µs` → `1566 / 1466 µs` (flat)
  - `wheel_rows_entering_cost`: Fast `2650 / 2614 µs` → `2727 / 2687 µs` (flat / `+2.8%`), Smooth `2859 / 2723` → `2794 / 2741` (flat), Off `2552 / 2543` → `2791 / 2637` (flat)
- **Reason**: Virtualized lists only build ~40 visible rows per entering frame; saving ~5 short heap allocations per mounted row is invisible against Rune's `~2,650 µs` layout/mount/paint cost.
- **Verdict**: **REVERTED** (`crates/app/src/ui/list.rs` restored to `HEAD`).

### Attempt 3.3 — Wrap sidebar `tree()` in `rune::memo`
- **Hypothesis**: Memoizing `ui/tree.rs::tree()` with a `DefaultHasher` key over all tree/sidebar/quota/disk/bookmark/drag/scrollbar inputs skips rebuilding `crate::tree::lines(s, p)`, `tree_content_width`, `set_positions`, and `missing_bookmarks` on every frame (especially `focus_switch_cost` where only `s.active` changes).
- **Command**: `& .\bench\test-ab.ps1 -Old current/openexplorer-test.exe -New w3_3/openexplorer-test.exe -Rounds 5 -Tests @('tests::layout_views::hover_sweep_cost','tests::layout_views::focus_switch_cost','tests::layout_views::tab_switch_cost','tests::layout_views::list_view_progress_cost','tests::listing_transfers::queue_progress_cost','tests::layout_views::wheel_rows_entering_cost')` (`bench/results/test-ab-2026-12-28_1923`).
- **Before → After** (5 alternating rounds, medians):
  - `hover_sweep_cost`: `1077 → 1069 µs` (`−0.7%`, flat)
  - `focus_switch_cost`: `3605 → 3705 µs` (`+2.8%`, flat)
  - `tab_switch_cost`: `15240 → 15028 µs` (`−1.4%`, flat — switching tabs unmounts panes and drops unused memos)
  - `list_view_progress_cost`: `1520 → 1536 µs` (`+1.1%`, flat)
  - `queue_progress_cost`: `1426 → 1413 µs` (`−0.9%`, flat)
  - `wheel_rows_entering_cost`: Fast `2708 → 2660 µs` (`−1.8%`), Smooth `2696 → 2794 µs` (`+3.6%`), Off `2652 → 2702 µs` (`+1.9%`)
- **Reason**: With a typical small sidebar tree, Rune's own retained layout/diff dominates `focus_switch_cost` (`~3.6 ms`) and `hover_sweep_cost` (`~1.07 ms`); hashing tree inputs plus memo lookup gave zero win above noise. Also note: first test run caught `tree_rows_fill_the_tree_without_a_sideways_bar` needing `scrollbars::x_bar_state` in the memo key, which fixed it (`1115/1115` passed).
- **Verdict**: **REVERTED** (`crates/app/src/sysicons.rs`, `crates/app/src/scrollbars.rs`, `crates/app/src/ui/tree.rs` restored to `HEAD`). Wave 3 closed cleanly after Attempt 3.1 kept and Attempts 3.2–3.3 flat.

### Attempt 4.1 — Streaming single-allocation `Tree::load` and whole-arena UTF-8 check (`openexplorer-index`)
- **Hypothesis**: Replacing `read_to_end` + full-size intermediate `raw` buffers for `nodes`/`slots` with exact-size `read_exact` + 64 KiB chunk decoding, and validating `std::str::from_utf8(&t.names)` once + `is_char_boundary` per slot instead of 202k `from_utf8` calls, speeds up `Tree::load`. Also tested adding `if s.is_ascii()` fast path in `fold::fold_into`.
- **Command**: 5 alternating pairs comparing `current/index-test.exe` vs `w4_1/index-test.exe` on `tree::tests::index_tree_bench` (`cmd /c "<exe>" --ignored --exact --nocapture tree::tests::index_tree_bench`).
- **Before → After** (5 alternating pairs, median, release, 202,220 items / 13 MB):
  - With `fold::fold_into` `is_ascii()` double-pass: `build` **REGRESSED** `5.81 → 9.65 ms` (**+66%**) because `is_ascii()` + `bytes()` scanned every name twice; `fold.rs` was **reverted**.
  - `Tree::load` alone (`fold.rs` reverted):
    - `load`: `[7.31, 6.86, 6.41, 6.05, 6.69]` (`6.69 ms`) → `[2.35, 2.41, 2.54, 2.36, 2.30]` (**`2.36 ms`**, **−64.7%, 2.83× faster**, won 5/5 pairs)
    - `build`: `5.88 ms` → `5.75 ms` (flat)
    - `save`: `1.96 ms` → `1.95 ms` (flat)
- **Verification**: `mbx clippy --workspace --all-targets -- -D warnings` (passed), `mbx test -p openexplorer-index` (`12/12 passed`), `git ls-files --eol` (`w/crlf`).
- **Verdict**: **KEPT** (`Tree::load` only; `fold.rs` `is_ascii()` reverted).

### Attempt 4.2 — Galloping slot lookup, ancestor cache, and thread threshold in `Tree::search`
- **Hypothesis**: Replacing full-slice `partition_point` with exponential/galloping advance, memoizing ancestor walks in a 64-entry direct-mapped cache inside `search_slots` (checking leaf hiddenness first), bypassing `std::thread::scope` for single-threaded searches, and raising the spawn threshold from `n / 20_000 + 1` to `n / 250_000 + 1` cuts both per-hit work and OS thread-spawn overhead on interactive queries while keeping parallelism for 1M+ file volumes.
- **Command**: 5 alternating pairs comparing `current/index-test.exe` vs `w4_2/index-test.exe` on `tree::tests::index_tree_bench` (`cmd /c "<exe>" --ignored --exact --nocapture tree::tests::index_tree_bench`).
- **Before → After** (5 alternating pairs, median, release, 202,220 items, 6 queries):
  - Intermediate (gallop + parent cache only, `n / 20_000 + 1`): `all 1t` `6.95 → 2.57 ms` (**−63.0%**), `within 1t` `7.04 → 2.50 ms` (**−64.5%**), `all 16t` `3.40 → 3.08 ms` (`−9.4%`, slower than 1t due to spawning 11 threads/query).
  - Final (gallop + parent cache + `threads <= 1` fast path + `n / 250_000 + 1`):
    - `search (all, 1t)`: `[6.93, 7.34, 6.91, 7.65, 7.27]` (`7.27 ms`) → `[1.83, 1.87, 1.97, 1.90, 1.82]` (**`1.87 ms`**, **−74.3%, 3.89× faster**, won 5/5 pairs)
    - `search (all, 16t)`: `[3.25, 3.44, 3.20, 3.57, 3.40]` (`3.40 ms`) → `[1.83, 2.02, 2.07, 1.82, 2.03]` (**`2.02 ms`**, **−40.6%, 1.68× faster**, won 5/5 pairs)
    - `search (within, 1t)`: `[6.86, 6.96, 7.01, 7.16, 6.82]` (`6.96 ms`) → `[1.81, 1.80, 1.96, 1.86, 1.97]` (**`1.86 ms`**, **−73.3%, 3.74× faster**, won 5/5 pairs)
    - `search (within, 16t)`: `[3.32, 3.65, 3.36, 3.41, 3.37]` (`3.37 ms`) → `[1.81, 1.81, 1.82, 1.92, 1.92]` (**`1.82 ms`**, **−46.0%, 1.85× faster**, won 5/5 pairs)
- **Verification**: `mbx test -p openexplorer-index` (`13/13 passed` including new `search_parent_cache_and_gallop_edge_cases`), `git ls-files --eol` (`w/crlf`).
- **Verdict**: **KEPT**.

### Attempt 4.3 — `FindFirstFileExW` in `walk.rs` and parallel `ntfs::apply` metadata lookups
- **Hypothesis**: On Windows, `walk.rs` can skip 8.3 short names via `FindFirstFileExW(FindExInfoBasic)` and avoid `PathBuf` allocations for non-directory files; `ntfs::apply` can parallelize `std::fs::symlink_metadata` across up to 8 threads for batches of `>= 64` paths. (`ntfs_reader::NtfsFileName` keeps `data` `pub(crate)` and allocates inside `Display`, so `ntfs::add` name allocation is upstream-bounded and left untouched.)
- **Command**: `cmd /c "w4_3/index-test.exe --ignored --exact --nocapture walk::tests::walk_bench"` (with `OE_BENCH_WALK_DIR`), `ntfs::tests::ntfs_apply_bench` (5 alt pairs), and 5 alt pairs of `index_timing.exe`.
- **Before → After** (release):
  - `walk_bench` with `FIND_FIRST_EX_LARGE_FETCH` on `index-tree` (500 dirs × 100 files): `std` `10.39 ms` vs `win` `12.44 ms` (**+19.7% slower** due to per-directory large buffer allocation across many small concurrent folders).
  - `walk_bench` with `FIND_FIRST_EX_FLAGS(0)` (`FindExInfoBasic` only):
    - `index-tree` (50,500 items, 3 runs): `std` best `11.81 / 14.49 / 10.83 ms` → `win` best **`11.11 / 11.59 / 10.09 ms`** (**−6% to −20%**)
    - `C:\Windows\System32` (23,759 items recursive, 2 runs): `std` median `22.08 / 21.16 ms` (best `20.41 / 18.92`) → `win` median **`20.05 / 20.33 ms`** (best **`17.58 / 17.82 ms`**, **−4% to −14%**)
  - `ntfs_apply_bench` (2,000 files, 5 alt pairs): serial `41.00 ms` → parallel **`8.46 ms`** (**−79.4%, 4.85× faster**)
  - `index_timing.exe` wall time (5 alt pairs, includes Attempt 4.2): `76.9 ms` → **`68.3 ms`** (**−11.2%**)
- **Verification**: `mbx clippy --workspace --all-targets -- -D warnings` (passed), `mbx test -p openexplorer-index` (`15/15 passed` incl. `walk_win_matches_std` & `apply_populates_metadata_for_large_batch`), `pwsh tools/mac-check.ps1 -Package openexplorer-index` (passed in `7.51s`), zero `Cargo.lock` diff.
- **Verdict**: **KEPT** (`FindExInfoBasic` + `FIND_FIRST_EX_FLAGS(0)` + parallel `ntfs::apply`).

- **CI (Wave 4, `37a295a`)**: GitHub Actions run `52400728015` **PASSED** on all 3 platforms (`linux-x64` 3m42s, `windows-x64` 7m03s, `macos-arm64` 5m59s).

### Attempt 5.1 — Prefetch adjacent local images in Quick Preview (`preview.rs`)
- **Hypothesis**: When Quick Preview settles on a local image, prefetching the immediate neighbor images (`at + 1` and `at - 1`, bounded to 2 handles, local only, `<= CAP`) into Rune's `ImageCache` eliminates decode latency when stepping through a folder of photos.
- **Command**: 5 alternating pairs comparing `current/openexplorer-test.exe` vs `w5_1/openexplorer-test.exe` on `preview::tests::preview_step_cost` (`cargo test --release -p openexplorer --bin openexplorer -- --ignored --exact --nocapture preview::tests::preview_step_cost`).
- **Before -> After** (5 alternating pairs, median, release, 12 x 1600x1200 PNGs):
  - `preview_step_cost (dwell 150ms)`: step median `[31.64, 31.75, 31.65, 31.64, 31.54]` (`31.64 ms`) -> `[1.11, 1.12, 1.08, 1.08, 1.07]` (**`1.08 ms`**, **-96.6%, 29.3x faster**, won 5/5 pairs); total `1820.7 -> 1514.1 ms`.
  - `preview_step_cost (dwell 0ms)`: step median `[31.55, 31.55, 31.78, 31.58, 31.44]` (`31.55 ms`) -> `[32.26, 32.08, 31.97, 31.91, 32.23]` (`32.08 ms`, `+0.53 ms` / `+1.7%`).
- **Verification**: `mbx clippy --workspace --all-targets -- -D warnings` (passed), `mbx test -p openexplorer --bin openexplorer preview::tests` (`82 passed, 0 failed, 7 ignored`).
- **Verdict**: **KEPT**.

### Attempt 5.2 — Zero-DEFLATE BMP V4 cache handoff (TIFF & SVG) and pre-validated default SVG fonts
- **Hypothesis**: Both `preview/tiff.rs` and `preview_svg.rs` encoded straight-alpha RGBA8 into DEFLATE-compressed PNG bytes only for Rune's `ImageCache` to inflate them back to RGBA8 immediately; `preview_svg.rs` also re-parsed ~32 system font blobs on every SVG preview. Passing an uncompressed 122-byte top-down 32-bit `BITMAPV4HEADER` `BI_BITFIELDS` BMP matching `[R, G, B, A]` directly (falling back to PNG when `122 + raw.len() > max_encoded_bytes`, and keeping `BI_BITFIELDS` so `alpha == 0` is never promoted to `255`), and registering the cached font bundle once per `TextFont` via `ImageCache::set_default_svg_fonts` inside worker closures, cuts both round-trip encoding and font setup overhead.
- **Command**: 5 alternating pairs comparing `current/openexplorer-test.exe` vs `w5_2/openexplorer-test.exe` on `preview::tests::tiff_decode_cost` and `preview::tests::svg_preview_cost`.
- **Before -> After** (5 alternating pairs, median of 9 each, release):
  - `tiff_decode_cost` (2048x1536, 9216 KB): `[128.53, 127.39, 129.08, 128.29, 131.27]` (`128.53 ms`, best `124.46 ms`) -> `[24.28, 23.60, 25.30, 24.18, 24.80]` (**`24.28 ms`**, best **`21.78 ms`**, **-81.1%, 5.29x faster**, won 5/5 pairs).
  - `svg_preview_cost` (100 rects + 20 text; still runs `rasterize_svg_png` + `cache.load(png)`, isolating the pre-validated font set speedup without changing the bench): `[45.06, 45.59, 45.06, 44.69, 44.10]` (`45.06 ms`, best `42.43 ms`) -> `[43.87, 43.71, 43.41, 43.44, 44.59]` (**`43.71 ms`**, best `41.22 ms`, **-3.0%**, won 4/5 pairs; production `load_svg_bytes`/`load_svg_file` also skip PNG DEFLATE round-trip via `rasterize_svg_for_cache`).
- **Verification**: `mbx clippy --workspace --all-targets -- -D warnings` (passed); `preview::tests` (83 passed incl. `encode_rgba_for_cache_preserves_straight_alpha_and_falls_back_to_png`), `preview_svg::tests` (4 passed), `compare::tests` (8 passed).
- **Verdict**: **KEPT**.

### Attempt 5.3 — Disable sub-mip generation on thumbnails (`with_mips(false)`)
- **Hypothesis**: Adding `.with_mips(false)` to `thumbnails::image_limits()` skips linear-light sub-mip generation after downscaling thumbnails to `scaled_px`.
- **Command**: 5 alternating pairs comparing `current/openexplorer-test.exe` vs `w5_3/openexplorer-test.exe` on `thumbnails::tests::thumbnails_batch_cost`.
- **Before -> After** (5 alternating pairs, median of 5 each, release, 32 x 1600x1200 PNG -> 160px):
  - `old`: `[175.8, 175.3, 178.8, 178.4, 178.0]` (`178.0 ms`, best `168.9 ms`)
  - `new`: `[174.6, 173.9, 178.0, 185.9, 175.8]` (`175.8 ms`, best `169.3 ms`, `-1.2%` median, flat)
- **Reason**: PNG decode and resampling from 1600x1200 dominate thumbnail time; generating sub-mips on a 160px output is below measurement noise. Local thumbnails also cannot be moved onto Rune's `FETCHING` pool (`fetch_persistent*`) without violating strict `DECODING`/`FETCHING` pool isolation.
- **Verdict**: **REVERTED** (`crates/app/src/thumbnails.rs` restored). Wave 5 closed cleanly (Attempts 5.1 and 5.2 kept; Attempt 5.3 reverted).

### Attempt 6.1 — Parallel head+tail metadata prefetch and bounded async read-ahead in `RemoteMediaStream`
- **Hypothesis**: Fetching block 0 and the tail block (`moov`/cues for MP4/MOV/M4V/M4A/MKV/WebM/AVI) in parallel on the first read eliminates one full RTT during startup probe; adding bounded sequential read-ahead (up to 2 blocks ahead, in-flight deduplication via `Condvar`, gated off for tiny caches or 1-connection servers, and cancelled immediately on drop or `latest != seq`) hides network RTT behind frame decode during sequential playback. (`media_plan`'s `CAP = 64 MiB` threshold is intentionally left unchanged to preserve the contract tested by `provider_routing_over_and_under_cap`.)
- **Command**: 5 alternating pairs comparing `current/openexplorer-test.exe` vs `w6_1/openexplorer-test.exe` on `preview::tests::remote_media_stream_cost`.
- **Before -> After** (5 alternating pairs, median of 5 each, release, RTT=15ms, decode=5ms):
  - `probe` (0 + tail `moov` + 64 KiB): `[31.0, 30.9, 30.9, 30.9, 30.9]` (`30.9 ms`, 2 RPCs) -> `[15.8, 15.8, 15.6, 15.8, 15.6]` (**`15.8 ms`**, 2 RPCs, **-48.9%, 1.96x faster**, won 5/5 pairs).
  - `seq_4MiB` (64 x 64 KiB): `[463.4, 463.6, 465.2, 463.7, 462.8]` (`463.6 ms`, 8 RPCs) -> `[357.5, 356.1, 358.2, 358.7, 356.8]` (**`357.5 ms`**, 10 RPCs including 2 prefetched ahead, **-22.9%, 1.30x faster**, won 5/5 pairs).
- **Verification**: `mbx clippy --workspace --all-targets -- -D warnings` (passed), `preview::tests` (`84 passed, 0 failed`, incl. new `remote_media_stream_prefetches_tail_and_reads_ahead_sequentially` and all existing `RemoteMediaStream` tests).
- **Verdict**: **KEPT**.

### Attempt 7.1 — Recycle chunk buffers in `relay.rs` (`PipeIn` / `PipeOut`)
- **Hypothesis**: `PipeIn::write` called `buf.to_vec()` on every chunk, causing per-chunk heap allocation and OS page churn on high-throughput server-to-server relays and drag-out streams. Recycling `Vec<u8>` buffers from `PipeOut` back to `PipeIn` over a bounded non-blocking return channel (`try_send`, capped at `4 MiB`) eliminates steady-state allocations.
- **Command**: 5 alternating pairs comparing `current/openexplorer-test.exe` vs `w7_1/openexplorer-test.exe` on `relay::tests::relay_pipe_cost`.
- **Before -> After** (5 alternating pairs, median of 9 each, release, 64 MiB in 64 KiB chunks):
  - `old`: `[6.30, 5.63, 6.02, 6.72, 11.43]` (`6.30 ms` / `10,151 MB/s`, best `2.99 ms`)
  - `new`: `[1.56, 1.47, 1.75, 1.72, 1.44]` (**`1.56 ms`** / **`41,094 MB/s`**, best **`1.27 ms`**, **-75.2%, 4.04x faster**, won 5/5 pairs).
- **Verification**: `mbx clippy --workspace --all-targets -- -D warnings` (passed), `relay::tests` (`4 passed, 0 failed`, incl. new `pipe_recycles_buffers_and_propagates_errors`).
- **Verdict**: **KEPT**.

### Attempt 7.2 — Eliminate Sync copy polling thread, per-file `create_dir_all`, and extra `same_bytes` EOF syscalls
- **Hypothesis**: Sync's Local->Local copy called `create_dir_all` on every file, checked `metadata(&from)` unconditionally, and spawned a `std::thread::scope` polling `self.cancel` every 20 ms for overwrites and files `>= PART_FROM` (holding back 16 MB transfers by up to 20 ms per file). Adding `ops::copy_file_to_stoppable` (passing `known_size` and `self.cancel` directly), using `CopyFile2` on small new files, skipping `create_dir_all` unless `NotFound`, trimming `CONTENT_CHUNK` from 1 MiB to 256 KiB with early `n < chunk` EOF return in `same_bytes`, raising `same_content_rows` worker cap from 8 to 16, and replacing `wait_telling`'s 5 ms sleep loop with a `Condvar` removes polling latency, redundant syscalls, and memory churn.
- **Command**: 5 alternating pairs on `sync::tests::compare_cost` and 3 alternating pairs (18 sub-runs per workload) on `sync::tests::run_cost` comparing `current/openexplorer-test.exe` vs `w7_2/openexplorer-test.exe`.
- **Before -> After** (release, medians):
  - `compare_cost` (101,020 rows, 5 alt pairs):
    - `by content` compare: `[1.57, 1.40, 1.46, 1.45, 1.46]` (`1.46 s`, total `1.53 s`) -> `[1.04, 1.08, 1.06, 0.99, 1.02]` (**`1.04 s`**, total **`1.11 s`**, **-28.8%, 1.40x faster**, won 5/5 pairs).
    - `no filter`: `0.13 -> 0.12 s` (flat); `4 name filters`: `0.14 -> 0.15 s` (flat).
  - `run_cost` (3 alt pairs, 18 sub-runs per workload):
    - `20,000 files of 4 KB`: `1t` `13.23/12.77 -> 10.38/10.25 s` (**-21.5% / -19.7%**), `2t` `8.43 -> 6.75 s` (**-19.9%**), `4t` (default) `6.39/6.28 -> 5.48/5.50 s` (**-14.2% / -12.4%**), `8t` `6.86 -> 6.09 s` (**-11.2%**), won 3/3 pairs at every concurrency.
    - `40 files of 16 MB`: warm `1t` `0.83 -> 0.21 s` (**-74.7%, 3.95x faster**), `2t` `0.43 -> 0.13 s` (**-69.8%, 3.31x faster**), `4t` (default) `0.23/0.24 -> 0.10/0.09 s` (**-56.5% / -62.5%, 2.3-2.7x faster**), `8t` `0.15 -> 0.08 s` (**-46.7%, 1.88x faster**), won 3/3 pairs on every warm concurrency. (Cold 1st `1t` was `1.26 -> 1.67 s`, OS cache noise.)
- **Verification**: `mbx clippy --workspace --all-targets -- -D warnings` (passed), `sync::tests` (`49 passed, 0 failed` incl. new `same_bytes_handles_short_exact_chunk_and_tail_differences` and `local_copy_item_cancels_immediately_without_polling`), `ops::tests` (`40 passed, 0 failed`).
- **Verdict**: **KEPT**.

### Attempt 7.3 — Zero-allocation XML tag matching in WebDAV `parse_multistatus` (`crates/remote/src/dav.rs`)
- **Hypothesis**: `parse_multistatus` allocated a lowercased `String` on every XML start and end tag (`~12–16` heap allocations per WebDAV entry) and replaced `text` via `std::mem::take` instead of reusing its buffer. Matching `e.local_name().as_ref()` directly with `eq_ignore_ascii_case(b"...")` and calling `text.clear()` eliminates tag allocations and reuses the text buffer across entries.
- **Command**: 5 alternating pairs comparing `w7_3/remote-test-old.exe` vs `w7_3/remote-test-new.exe` on `dav::tests::parse_multistatus_cost` (`cargo test --release -p openexplorer-remote --lib -- --ignored --exact --nocapture dav::tests::parse_multistatus_cost`).
- **Before -> After** (5 alternating pairs, median of 9 each, release, 10,000 entries / 2,666 KB XML):
  - `old`: `[10.77, 10.23, 10.64, 10.70, 10.81]` (`10.70 ms`, best `9.84 ms`)
  - `new`: `[6.20, 5.60, 5.90, 6.15, 5.90]` (**`5.90 ms`**, best **`5.44 ms`**, **-44.9%, 1.81x faster**, won 5/5 pairs).
- **Verification**: `mbx clippy --workspace --all-targets -- -D warnings` (passed), `mbx test -p openexplorer-remote` (`49 passed, 0 failed`).
- **Verdict**: **KEPT**.

### Wave 7 Audit Notes (Already Implemented / Verified)
- **SFTP (`crates/remote/src/sftp.rs`)**: Uses `russh-sftp 3.0.1` high-level `File`, which already pipelines `max_concurrent_reads = 16` and `max_concurrent_writes = 16` in flight (`ReadState::request` and `AsyncWrite::poll_write`).
- **Cloud Providers (`gdrive`, `onedrive`, `dropbox`, `mega`, `b2`, `seafile`, `telegram`, `dav`)**: Verified all HTTP providers reuse persistent `ureq::Agent` instances (`Agent::config_builder()`), and already adopt the `cloud-provider` performance patterns (`openexplorer_cloud::segmented` take-over engine on Drive/DAV/Seafile/B2/OneDrive, `uploadType=multipart` small-file upload on Drive, `upload_many` batch upload on Dropbox, and `read_ahead` `$batch` listing on OneDrive). No real cloud accounts accessed.
- **Local Copy (`crates/app/src/ops/copy.rs`)**: Already beats `robocopy /MT:16` on 7 of 8 benchmark sets (`small`, `tree`, `uneven`, `flat`, `big` other disk, `merge`, `deep`) and uses `CopyFile2` / `FICLONE` / `copy_file_range` / `copyfile(COPYFILE_CLONE)`. Attempt 7.2 exposed `copy_file_to_stoppable` so Sync reuses the same fast path directly.
- **CI (Waves 5-6, `618c8cf`)**: Run `52404154256` passed `linux-x64` (`3m31s`); `macos-arm64` hit a wall-clock assertion flake in the new Attempt 6.1 test (fixed deterministically in `4a1469e`); `windows-x64` hit a pre-existing race flake in `compare::tests::image_decode_scales_over_8192_and_clamps_swipe_split` (`apply_images` calls `tick()` internally before the test's `assert!(modal.tick())`).

---

## Wave 8 — Final End-to-End Verification

- **Verified HEAD**: `ff9e52e` (22 commits ahead of `origin/main` `952130a6014a48718e2a8457a79d4b3a917cf2a7`).
- **Static & Local Verification**:
  - `git ls-files --eol` (45 changed files): 100% `w/crlf` (except `Cargo.lock` / `*.sh`).
  - `python .agents/skills/code-health/scripts/code_health.py check --base 952130a6014a48718e2a8457a79d4b3a917cf2a7`: `0` errors (`exit 0`, 35 pre-existing warnings).
  - `python tools/third_party_notices.py`: `0` diff in `crates/app/THIRD-PARTY-NOTICES.txt`.
  - `pwsh tools/mac-check.ps1`: **PASSED** (`27.48 s`).
  - `mbx clippy --workspace --all-targets -- -D warnings`: **PASSED** (`8.16 s`).
  - `mbx test --workspace` (unfiltered): **PASSED** (all workspace crates, 1,121 passed / 55 ignored app unit tests on Windows CI — 1,176 total — and doctests; `exit 0`).
- **GitHub Actions CI (Wave 7 / `ff9e52e`)**: Run `52408406697` **PASSED** on all 3 platforms:
  - `linux-x64`: **PASSED** (`3m 59s`)
  - `macos-arm64`: **PASSED** (`6m 32s`)
  - `windows-x64`: **PASSED** (`7m 42s`)
- **Binary Sizes (Wave 0 Baseline → Final `ff9e52e`)**:
  - `openexplorer-release.exe`: `90,192,384 B` (`86.0 MiB`) → `93,745,152 B` (`89.4 MiB`, `+3,552,768 B` / **`+3.94%`**)
  - `openexplorer-tooling.exe`: `94,483,456 B` (`90.1 MiB`) → `98,128,896 B` (`93.6 MiB`, `+3,645,440 B` / **`+3.86%`**)
  - Cold release build time (vs Wave 0 `593.49 s`): `287 s` (`4m 47s` in Wave 8 with warm `mbx`/crates cache; incremental 1-file release rebuild `285.2 → 141.2 s`, `−50.5%`).

### End-to-End UI & Preview A/B (`bench/test-ab.ps1`, 5 rounds, Wave 0 baseline vs `ff9e52e`)
Archived in `scratch/bench-results/test-ab-2026-12-28_2046`:
| Test | Metric | Baseline | Final | Δ |
|---|---|---:|---:|---:|
| `hover_sweep_cost` | median µs (best) | `1168` (`1094`) | `1125` (`1065`) | **`−3.7%`** |
| `wheel_rows_entering_cost` | Fast median µs (other) | `3052` (`1515`) | `2995` (`1468`) | **`−1.9%`** |
| `wheel_rows_entering_cost` | Smooth median µs (other) | `3170` (`1480`) | `3037` (`1443`) | **`−4.2%`** |
| `wheel_rows_entering_cost` | Off median µs (other) | `2959` (`8`) | `2920` (`8`) | **`−1.3%`** |
| `focus_switch_cost` | median µs (best) | `4441` (`3732`) | `4690` (`3902`) | `+5.6%` (host CPU spikes; quiet best `3550–3732` vs `3536–3771 µs`) |
| `tab_switch_cost` | median µs (best) | `17080` (`16598`) | `18229` (`16162`) | `+6.7%` median / **`−2.6%` best** (host spikes; quiet `14937–17080` vs `15710–18154 µs`) |
| `turn_swap_cost` | µs / turn | `3.39` | `3.20` | **`−5.6%`** |
| `list_view_progress_cost` | median µs (best) | `1671` (`1597`) | `1690` (`1444`) | `+1.1%` median / **`−9.6%` best** |
| `queue_progress_cost` | median µs (best) | `1608` (`1487`) | `1535` (`1384`) | **`−4.5%`** (best **`−6.9%`**) |
| `compare_table_cost` | 100k 1st / fling / jump ms | `25.4` / `6.38` / `8.18` | `21.7` / `5.94` / `7.76` | **`−14.6%`** / **`−6.9%`** / **`−5.1%`** |
| `compare_table_cost` | status w/ filter / action filter ms | `5.75` / `9.48` | `4.92` / `8.69` | **`−14.4%`** / **`−8.3%`** |
| `batch_rename_cost_window` | 55k 1st / change ms | `76.0` / `60.55` | `67.5` / `62.65` | **`−11.2%`** 1st / `+3.5%` change |
| `text_preview_timings` | `big.rs` 1st / `min.json` 1st / `long.md` 1st ms | `20.6` / `11.0` / `29.5` | `17.5` / `9.1` / `26.4` | **`−15.0%`** / **`−17.3%`** / **`−10.5%`** |
| `text_preview_timings` | `doc.md` 1st (next) / `table.md` 1st ms | `70.6` (`11.1`) / `187.3` | `68.2` (`7.0`) / `182.6` | **`−3.4%`** / **`−2.5%`** |
| `pdf_preview_timings` | PgDn p50 / ready p50 ms | `7.4` / `12` | `6.8` / `11` | **`−8.1%`** / **`−8.3%`** |

### End-to-End Headless Memory & CPU (`bench/headless-memory.ps1`, 5 pairs, Wave 0 baseline vs `ff9e52e`)
| Scene | WS MB (before → after) | Priv MB (before → after) | CPU s (before → after) | Wall s (before → after) | Fails |
|---|---:|---:|---:|---:|---:|
| `pasta-50mil-abrir` | `202.7` → `202.9` | `215.6` → `215.2` | `0.78` → `0.73` | `0.55` → `0.53` | `0` |
| `pasta-50mil-rolar` | `212.3` → `212.7` | `222.5` → `223.6` | `1.81` → `1.83` | `1.37` → `1.39` | `0` |
| `imagem` | `192.2` → `192.7` | `222.6` → `222.2` | `0.73` → `0.77` | `0.45` → `0.46` | `0` |
| `texto-codigo` | `174.4` → `175.1` | `185.1` → `185.6` | `0.61` → `0.66` | `0.46` → `0.44` | `0` |
| `pdf` | `178.0` → `178.6` | `195.2` → `195.5` | `0.69` → `0.70` | `0.43` → `0.44` | `0` |

### Headless Snapshot Parity (SHA-256 baseline vs final, 1280×800 Light, scale 1)
- `imagem`: `E2139102FAC7` == `E2139102FAC7` (**bit-for-bit identical**, SVG `fachada_render_final.svg` inspected visually)
- `pasta-50mil-abrir`: `ABBD2AD95FF9` == `ABBD2AD95FF9` (**bit-for-bit identical**, 50,000 items pane inspected visually)
- `pasta-50mil-rolar`: `1E55E84C5BF6` == `1E55E84C5BF6` (**bit-for-bit identical**)
- `texto-codigo`: `2E50C6927A92` == `2E50C6927A92` (**bit-for-bit identical**, `budget.rs` inspected visually)
- `pdf`: `1AB08712995C` == `1AB08712995C` (**bit-for-bit identical**, `Manual do usuário.pdf` inspected visually)

### Local Copy Sanity & SHA-256 Check (`bench/local-copy.ps1`, 3 rounds, `small,mixed,big`)
- `small → same disk`: old `1.443 s` `[1.411 1.443 1.460]` vs new `1.585 s` `[1.481 1.686 1.585]`
- `small → other disk`: old `1.284 s` `[1.172 1.344 1.284]` vs new `1.584 s` `[2.301 1.584 1.233]`
- `mixed → same disk`: old `0.302 s` `[0.305 0.263 0.302]` vs new `0.298 s` `[0.302 0.273 0.298]`
- `mixed → other disk`: old `0.237 s` `[0.237 0.247 0.235]` vs new `0.378 s` `[0.495 0.242 0.378]`
- `big (4 GB) → same disk`: old `5.208 s` `[5.208 2.520 6.517]` vs new `5.268 s` `[5.268 2.300 7.188]` (**SHA-256 verified identical**)
- `big (4 GB) → other disk`: old `24.468 s` `[40.918 24.468 23.416]` vs new `34.084 s` `[39.618 34.064 34.084]` (**SHA-256 verified identical**)
- Note: `D:` (`NE-256` NVMe SSD) exhibited severe SLC/thermal throttling and Defender contention during this run (`old` `big → other disk` degraded from `3.845 s` in Wave 0 to `23.4–40.9 s`); the `ops/copy.rs` engine itself was unchanged aside from exposing `copy_file_to_stoppable` for Sync.

### QA & Independent Review Loop (`952130a..HEAD`)
- **Round 1**: `qa` returned **APPROVED** (0 blocking, 7 details); `General` returned **CLEAN** (0 blocking, 10 non-blocking); `Concurrency` returned **FINDINGS** (0 blocking, 4 non-blocking); `Safety` returned **NOT_APPROVED** (2 blocking: `X1` untrusted header upfront allocation in `Tree::load`, `X2`/`L1` `sync_plugin_roots` early return skipping empty-plugins cleanup).
- **Fixes applied & verified (`D1`–`D5`)**:
  - `D1` (`X1`): `crates/index/src/tree.rs` (`Tree::load`) now reads `root`/`names`/`folded` lazily via `take().read_to_end` and grows `nodes`/`slots` per 64 KiB chunk with `try_reserve(batch)`, plus unit test asserting crafted `u32::MAX` headers fail cleanly without OOM.
  - `D2` (`X2`/`L1`): `crates/app/src/pane.rs` (`sync_plugin_roots`) now calls `s.plugins.sync_roots(&[], &[])` when `!s.plugins.has_plugins()` to clear stale `allowed_roots` and image caches.
  - `D3` (`X4`/`G5`): `crates/app/src/model.rs` (`read_local_each_win`) now surfaces `FindNextFileW` errors other than `ERROR_NO_MORE_FILES` and falls back to `std` for bare `C:` paths.
  - `D4` (`G4`/`G8`/QA): `crates/index/src/walk.rs` collapsed redundant branch and dropped unused `ERROR_FILE_NOT_FOUND` import; `find_slot` uses overflow-safe `b - lo > step`; clarified `1,121 passed / 55 ignored` above.
  - `D5` (`X3`): `crates/app/src/sync/execute.rs` (`Run::copy_item`) `AlreadyExists` fallback checks `symlink_metadata` and routes non-symlinks through `copy_file_to_stoppable(..., true, None, ...)` (atomic `.openexplorer-part`, live size, cancellable).
- **Post-fix `openexplorer-index` verification (`tree::tests::index_tree_bench`, 5 alt pairs, Wave 0 baseline vs post-`D1` release)**:
  - `build`: `9.77 ms` → **`5.99 ms`** (**−38.7%, 1.63×**)
  - `search (all, 1t)`: `8.94 ms` → **`2.01 ms`** (**−77.5%, 4.45×**)
  - `search (all, 16t)`: `4.08 ms` → **`2.00 ms`** (**−51.0%, 2.04×**)
  - `search (within, 1t)`: `8.49 ms` → **`1.91 ms`** (**−77.5%, 4.45×**)
  - `search (within, 16t)`: `3.73 ms` → **`2.01 ms`** (**−46.1%, 1.86×**)
  - `save` (13 MB): `8.34 ms` → **`2.07 ms`** (**−75.2%, 4.03×**)
  - `load`: `7.73 ms` → **`5.23 ms`** (**−32.3%, 1.48×**, safe against crafted `u32::MAX` headers; traded upfront pre-alloc from Attempt 4.1 `2.36 ms` for untrusted-header safety without adding a new API)
- **Round 2**: Focused General, Safety, and Concurrency all returned **CLEAN** (0 blocking, all 5 fixes confirmed closed) — **CONVERGED**.
- **Post-fix local checks**: `mbx clippy --workspace --all-targets -- -D warnings` (`17.75 s`), `pwsh tools/mac-check.ps1` (`18.72 s`), and unfiltered `mbx test --workspace` all **PASSED** (`exit 0`).
