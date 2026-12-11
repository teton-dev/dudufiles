# Claude Code — Dindufiles

@AGENTS.md

`AGENTS.md` is the shared engineering policy for every agent, including delegated ones, and stays the long-form reference. This file adds the project facts and the Claude-specific rules. If the two seem to conflict, say so instead of picking one silently.

## Project

- A Windows encrypted peer-to-peer file sharing app: a Rust workspace in `crates/` plus the Windows app in `app-windows/`.
- "Dindufiles" is the internal name only. Anything public uses "Dudufiles"; see the naming rule at the top of `PLAN.md`.
- `PLAN.md` is the authoritative development record. Design, threat model and privacy: `ARCHITECTURE.md`, `SECURITY.md`, `PRIVACY.md`.
- `AGENTS.md` §15 (P2P file-sharing invariants) was written for this project and applies in full.
- This project has no Android test device today. The Test devices section applies only if one is ever attached.

## Session start

- Read the plan and notes named above, then run `git status` in the repo you will touch, before substantial work. Trust the working tree and the code over earlier completion claims, including your own summaries.
- Check whether the task, or part of it, is already done or already investigated: plan and notes, memory, `git log`, existing scripts and tools. Reuse the result instead of deriving it again.

## Working rules

- **Know the goal and the check.** Before editing, state what "done" means and the command or observation that proves it (a test, a build, a result on a device). A successful compile is not proof.
- **Don't guess silently.** When a request has more than one reasonable reading and a wrong guess is costly to undo, ask. Otherwise state the assumption and proceed.
- **Smallest change that solves it.** No features, options, abstractions or error paths that nobody asked for.
- **Surgical diffs.** Every changed line traces to the task. Match the surrounding style and keep each file's line endings and encoding. Don't reformat, rename or "improve" nearby code; report unrelated problems instead of fixing them. Preserve the owner's uncommitted work.
- **Fix causes, not symptoms.** Reproduce, find the root cause, and fix it in the code that owns the behaviour. No sleeps, retries or special cases that hide a failure. After two failed attempts at the same fix, stop and gather new evidence instead of trying a third variation.
- **Verify, then report honestly.** Run the relevant build, tests and checks and read the final diff before saying a task is done. Report what was run, what passed, and what was not verified. Never present an estimate as a measurement.
- **Keep the record current.** Update the plan and notes after milestones, decisions, bugs found and measurements, so the next session does not rediscover them.
- **Ask before irreversible actions.** Commit only when asked or when the project's plan says to. Never push, publish, force, or delete the owner's files without explicit approval. Keep keys, game dumps, saves and other owner data out of commits, logs and uploads.

## Code rules

### Clean code
- Names say what a thing is or does, with units where they matter (`timeout_ms`, `size_bytes`). Follow the conventions of the file you are in.
- One responsibility per function and module. Straightforward control flow, shallow nesting, no clever one-liners.
- Comments explain why (invariants, constraints, non-obvious decisions). They never restate the code.
- No magic numbers or strings: define a named constant once and use it everywhere.
- Handle an error where something useful can be done about it; otherwise surface it with context. Never swallow a failure or report success after one.
- Leave no debris: in the same change, remove the dead code, unused imports, commented-out blocks, debug logging and temporary files that your change created or made obsolete.

### One solution per problem
- Search before you write. Look for an existing function, script, setting, constant or document that already does the job, in this repo, in its `tools/` and `scripts/`, and in sibling projects where reuse is allowed. Extend or fix what exists.
- One canonical implementation per responsibility. Never add a parallel version: no `foo2`, `foo_new` or `fixed_foo`, no second script that does almost the same thing, no second setting for the same behaviour.
- When an approach is replaced, migrate its callers and delete the old one in the same change. No leftover fallback, toggle or compatibility shim "just in case" unless the owner asks for one.
- One fix per bug. If a fix did not work, revert it before trying another; never stack workarounds on top of each other.
- Don't do work twice. Don't repeat a long build, benchmark or investigation whose result is already recorded and whose inputs have not changed. Record a result the first time, with the command that produced it.
- One home per fact in the documentation too. Link to it instead of copying it into another file.

### Reusable and portable
- Write a thing once, parameterised, in the place that naturally owns it. Add a shared helper at its second real use, not in anticipation of one.
- No machine-specific values in code or scripts: no absolute paths (`S:\...`, `C:\Users\...`), adb serials, IP addresses, display IDs or user names. Take them from arguments, environment variables or an ignored local config file, and fail with a clear message when one is missing.
- No branches keyed on a device model or GPU marketing name. Probe the capability (API level, Vulkan feature, display count, memory) and branch on that.
- Scripts run from any working directory (resolve paths from the script or the repo root), handle paths with spaces, and exit non-zero on failure.
- Keep platform-specific code behind a narrow boundary so the core builds and tests on the host. Don't assume word size, endianness, path separators, line endings or locale.
- Use the toolchain and dependencies the project already pins. Add a dependency only when nothing already present does the job, and pin it.

## Test devices

These rules apply whenever a session touches a physical device, over adb or by hand. The devices are the owner's personal handhelds and carry real saves.

- **Select the device explicitly.** Run `adb devices -l` and pass `-s <serial>` on every adb command. If the expected device is missing or the serial is ambiguous, ask; never fall back to whatever happens to be attached. Only one agent drives a given device at a time.
- **Battery floor: 20%.** No device may drop below 20%.
  - Read the level before starting, between runs, and at least every 15 minutes of device activity: `adb -s <serial> shell dumpsys battery` (`level`, `status`, and the `powered` lines).
  - At 25% or lower and not rising: stop the workload (`adb -s <serial> shell am force-stop <package>`), lock the device, let it charge, and continue with host-side work. Resume device work above 40%.
  - If the device is plugged in but not charging, or the level keeps falling while idle, stop and tell the owner.
  - Unplugged or no-charge runs (energy and thermal measurements): start only with enough charge to finish above 25%, and abort at 25%.
  - Never leave the battery state faked or charging disabled. After `dumpsys battery set` or `unplug`, always run `dumpsys battery reset`.
- **Lock the device when done.** As soon as device work is finished (before reporting completion, before waiting on the owner, and before any host-only stretch longer than about 10 minutes), force-stop the app under test and lock the device: `adb -s <serial> shell input keyevent KEYCODE_SLEEP`. Confirm with `adb -s <serial> shell "dumpsys power | grep mWakefulness"` (expect `Asleep` or `Dozing`). Use `KEYCODE_SLEEP`, not `KEYCODE_POWER`, which toggles and can wake a sleeping device. Do this for every device used in the session, including when the task failed or was interrupted.
- **Leave it as found.** Undo what the session changed: `svc power stayon false`, brightness, refresh rate and other settings, temporary files, and any logcat, screenrecord or shell left running.
- **Protect saves and data.** Update an app with `adb install -r`. Never uninstall or clear the data of an app that holds the owner's saves, and never reset a device, unless the owner asks. Back up saves before a risky install or migration. Follow any per-device restriction in the project's notes (for example a device that must not be screenshotted or recorded).
- **Report device state.** Record serial, model, OS and driver, and installed build with every device result. In the final report, state for each device used its battery level and that it is locked.

## Delegation

- Subagents, Codex CLI or other coding agents may take isolated research, implementation, testing, profiling or review. Give each one the shared instructions, an exact scope, the files it owns and the acceptance check. No overlapping write ownership.
- Check first that the work is not already done or in progress in another worktree, session or agent.
- Review and verify delegated results yourself before integrating them. An agent's claim is not evidence.
- Send large exploratory reads and log digging to a subagent so the main conversation keeps only the conclusion.

## Compact Instructions

When summarising this conversation, whether by `/compact` or automatically, keep everything needed to continue the work without redoing or re-deciding anything.

Preserve, exactly where exactness matters:
1. **The owner's instructions.** The current request, its acceptance criteria, and every constraint, preference, correction, approval or refusal given in this session, in the owner's own words when short ("don't commit", "don't touch X", which device to use).
2. **Task state.** The plan, what is done, what is in progress, and the single next action. Include the plan items or milestone ids involved.
3. **Decisions and dead ends.** What was decided and why. Every approach that was tried and failed or was rejected, with the reason, so that it is not tried again.
4. **Code state.** Repo, branch, worktree and commit. Every file created, changed or deleted, with one line on what changed. What is uncommitted. The existing functions, scripts and settings identified as the canonical ones to reuse.
5. **Evidence.** The commands run and their decisive results (pass or fail, numbers with units, error text verbatim), the build and device they came from, and what is still unverified.
6. **Exact identifiers.** Paths, function and symbol names, addresses and offsets, build IDs, hashes, version codes, package names, APK file names, and the build, install and test command lines that work.
7. **Device state.** Each device used (serial, model), its last battery level and whether it was charging, what was installed or changed on it, anything still to restore, and whether it is locked.
8. **Still running.** Background processes, agents and worktrees started in this session, and how to stop or remove them.
9. **Open items.** Questions waiting on the owner, blockers and known risks.

Drop: file contents and documents that can be re-read from disk, raw build, log and test output beyond the decisive lines, superseded drafts and exploration, repeated tool output, and narration.

Around a compaction:
- Before a long task, or when the context is filling up, write the durable state (decisions, evidence, next action) into the plan and notes so the summary is not the only copy. Prefer compacting at a finished step over compacting mid-edit.
- After a compaction, re-read the plan and the files being edited before changing them (the summary is not the source of truth for code), re-check `git status`, and re-check the battery level and lock state of any device in use. Don't repeat steps the summary records as done. Do re-verify anything it records as unverified.
