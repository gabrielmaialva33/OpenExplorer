---
name: l10n
description: Localization and i18n catalog workflow for Open Explorer (crates/i18n/locales/app/*.json, sorted keys, {{placeholders}}, CLDR plurals, CRLF UTF-8 no-BOM, CHANGELOG.<id>.md, and test-portuguese verification). Use when adding UI strings, updating translations, or adding a new language.
---

# Open Explorer Localization (`l10n`)

Every user-visible string in Open Explorer is localized at compile time through `openexplorer-i18n`
(`crates/i18n/src/lib.rs`). No literal UI text is allowed in `crates/`.

## Catalog Rules

- **Languages**: declared in `crates/i18n/locales/locales.json` (English `"en"` is source and
  fallback; `"pt-BR"` is active by default in tests via the `test-portuguese` feature).
- **Files**: one flat JSON object per language at `crates/i18n/locales/app/<id>.json`.
- **Encoding & format**: UTF-8 **without BOM**, **strict CRLF (`\r\n`)**, and **keys sorted
  alphabetically**.
- **Key naming**: `<file or crate>.<words>` (e.g. `actions.address_copied`, `cli.unknown_flag`).
- **Parity**: every key (or plural base) in `en.json` must exist and be translated in **every**
  other `<id>.json` catalog.

## Macros, Placeholders & Plurals

- `t!("key")` — plain `&'static str` with no placeholders.
- `tr!("key", name)` / `tr!("key", size = format_size(b))` — named `{{name}}` placeholders. The
  build fails at compile time if passed names don't match every language's placeholders.
- `tn!("base", count)` — CLDR plurals (`base.one` / `base.other` in English; each language adds
  its own CLDR forms such as `base.zero`, `base.few`, `base.many`). Never write `"item(s)"`.
- `key!("key")` — compile-time checked `Key` for static tables (`services.rs`, etc.).
- `openexplorer_i18n::decimal(...)` and `grouped(...)` format numbers with the active locale's
  separators.

## Adding a Language

Follow *Adding a language* in `crates/i18n/src/lib.rs` plus the changelog/installer steps:

1. Copy `crates/i18n/locales/app/en.json` to `crates/i18n/locales/app/<id>.json` and translate
   every value, keeping `{{placeholders}}` intact and keys sorted.
2. Register `{ "id", "tag", "label" }` (and `"rtl": true` if RTL) in
   `crates/i18n/locales/locales.json`.
3. Add the language under `[Languages]` in `installer/openexplorer.iss` when Inno Setup supports
   it.
4. Create `CHANGELOG.<id>.md` at the repo root holding the newest `## X.Y.Z - date` entry
   (matching `CHANGELOG.md` byte-for-byte on headings), and add its link to the top language-link
   row of `CHANGELOG.md` and every `CHANGELOG.*.md`.

## Verification

Run after any catalog or UI text change (use `mbx` in a linked worktree with `MBX_CACHE_DIR`):

```bash
mbx test -p openexplorer-i18n -- --nocapture
python .agents/skills/code-health/scripts/code_health.py check
git ls-files --eol crates/i18n/locales/
```

`openexplorer-i18n` tests report how many messages each language still lacks and verify
placeholder parity across all catalogs. Tests in other crates run with `test-portuguese` enabled,
so compare test output against `tr!`/`tn!` rather than hardcoded English strings.
