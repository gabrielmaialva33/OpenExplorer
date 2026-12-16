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
