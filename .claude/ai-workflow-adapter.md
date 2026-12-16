# Claude Code AI Workflow Adapter

Apply this adapter when a `.claude/` command, skill, or agent shim loads it. Canonical rules,
team roles, and skills live in `AGENTS.md` and `.agents/`.

## Harness Substitutions

- **Subagents**: Use Claude Code's `Agent` tool (`general-purpose`, or a named agent in
  `.claude/agents/`) wherever `.agents/` specifies `invoke_subagent` or `define_subagent`.
  Start independent reviewers in parallel in a single message; each subagent's return value IS
  its report (never wait on `SendMessage` from a disposable reviewer).
- **Effort / model**: Follow `.agents/shared/phase-effort.md`. Omit `model` to inherit the
  parent model for diagnosis, implementation, and reviews; only mechanical verification checks
  may use a lower-cost model if appropriate.
- **Arguments**: Substitute `$ARGUMENTS` from the slash command wherever `.agents/skills/`
  references user arguments.
- **Hooks**: `.claude/settings.json` runs `.claude/hooks/house_rules.py` after
  `Edit|Write|MultiEdit` under `crates/`. Fix any bare-LF or i18n catalog warning it reports.
- **Scoping & line endings**: Run `python .agents/shared/scripts/cross_review_scope.py` for
  review diffs (never touch the real git index or bare `git stash`), and keep CRLF endings per
  `AGENTS.md` and `.agents/shared/windows-and-gitbash.md`.
