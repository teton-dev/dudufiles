# Claude Code — Repository Instructions

@AGENTS.md

## Session workflow

- Apply all instructions in `AGENTS.md` to every task, including delegated work.
- Read `PLAN.md` and relevant architecture/security documentation before substantial implementation. Inspect the working tree and actual code before relying on prior completion claims.
- For nontrivial tasks, identify the affected components, canonical implementations, dependencies, and verification steps before editing.
- Use existing repository tools, conventions, and test commands. Verify unfamiliar APIs against installed dependencies or authoritative documentation.
- Keep changes focused. Preserve user modifications and avoid destructive commands or unrelated rewrites.
- Update `PLAN.md` after significant changes, milestones, bug discoveries, architectural decisions, and benchmark results.
- Run relevant formatting, linting, build, test, and security checks; review the diff before reporting completion. Clearly report anything not verified.

## Delegation

Claude may delegate isolated research, implementation, testing, profiling, or review to Codex CLI or other available coding agents when useful. Give each agent the shared instructions, precise scope, relevant context, and acceptance criteria. Avoid overlapping write ownership; review and integrate results yourself. Do not assume delegated claims are verified.

`AGENTS.md` is the canonical shared engineering policy. Do not duplicate its contents here. Keep Claude-specific workflow instructions in this file only.
