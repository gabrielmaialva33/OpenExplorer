# Windows Line Endings, Git Bash & Short Paths

## CRLF Line Endings

- The working copy is CRLF (`core.autocrlf=true`). Edit sources with an editor tool that keeps
  line endings, or with Python opening files with `newline=''` and writing `\r\n`.
- **Never** use `sed -i`, `printf >>`, or `cat >>` from Git Bash: they leave bare-LF lines.
- **New files count too**: files created by a write tool usually come out LF; convert them to
  CRLF before finishing.
- **Exceptions** (`.gitattributes` keeps them LF):
  - Shell scripts run by bash: `tools/*.sh`, `bench/*.sh`, `.github/mac-check/*.sh`.
  - `Cargo.lock`: Cargo always writes LF; either ending is fine there, and Git's `"LF will be
    replaced by CRLF"` warning about it means nothing.
- **Verify endings**:
  - `git ls-files --eol <paths>` (expect `w/crlf`, not `w/lf` or `w/mixed`), or
  - `python .agents/skills/code-health/scripts/code_health.py check`, or count `\r\n` against `\n`
    bytes in Python.
  - `grep -vc $'\r$'` in Git Bash is unreliable, and so is `git diff` (`autocrlf` hides
    line-ending-only breakage).
- **Compare across refs** via `git diff <ref> -- <file>`, never `cmp` against `git show
  <ref>:<file>` (which reports every line different due to CRLF vs LF).

## PowerShell Markdown & Quoting

- In PowerShell double-quoted strings (`"..."`), the backtick (`` ` ``) is the escape
  character, **not** backslash (`\`). Writing `` \`anomalyco/rune\` `` or `` \`e6e2dfd5\` ``
  inside `--body "..."` leaves literal `\` characters, turns `` `a ``/`` `r ``/`` `e `` into
  BEL/CR/ESC control bytes (`\x07`/`\x0d`/`\x1b`), strips Markdown code spans, and breaks
  `**bold**` formatting.
- **Always** write PR descriptions, comments, issue bodies, and release notes to a UTF-8 file
  (e.g. in the scratch directory) and pass **`--body-file <path>`** to `gh pr create`,
  `gh pr edit`, `gh pr comment`, `gh issue`, and `gh release` (or pipe via `--body-file -`).
- Use `git commit -F <file>` whenever a commit message contains backticks or multiline
  Markdown in PowerShell.
- After creating or editing a PR, verify the stored Markdown with `gh pr view <N> --json body`.

## Git Bash & Python Quirks

- Git Bash rewrites arguments that look like paths: prefix `MSYS_NO_PATHCONV=1` to
  `git show <ref>:<path>`.
- In Python run from a Git Bash heredoc, write Windows paths with `/` or as raw strings
  (`'.claude\agents'` turns `\a` into a bell control character!).
- Under `python -I`, call `sys.stdout.reconfigure(encoding='utf-8')`: isolated mode ignores
  `PYTHONIOENCODING`.
- A user folder with an accented name has a short 8.3 form (`C:\Users\ABC~1\...`), which a
  scratchpad path may use. PowerShell's `Set-Location` and `Remove-Item` reject 8.3 short paths:
  use the long path in PowerShell, or Git Bash where both work.

## Claude Code Hook

- `.claude/settings.json` runs `.claude/hooks/house_rules.py` after `Edit|Write|MultiEdit` on
  `crates/` files. It warns when a Rust file under `crates/` gets bare-LF lines or when a
  translation catalog stops matching `en.json`'s keys, and is silent otherwise.
