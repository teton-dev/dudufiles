# AGENTS.md — Shared Engineering Standards

These instructions apply to all coding agents, delegated workers, and development sessions in this repository. Optimize for correct, secure, performant, maintainable software rather than volume of generated code. Follow more specific repository instructions where applicable; surface conflicts instead of silently ignoring requirements.

## 1. Inspect before implementing

- Read relevant project instructions, `PLAN.md`, architecture documentation, and existing code. Inspect the working tree and preserve user changes.
- Search definitions, references, call sites, types, tests, configuration, and dependencies before adding functionality. Do not infer that functionality is absent from limited context.
- Determine whether to reuse, extend, refactor, replace, or create an implementation. Prefer existing suitable solutions.
- For substantial changes, establish scope, dependencies, risks, and verification criteria before implementation. Keep plans proportional to the task.
- Verify unfamiliar library APIs against actual installed versions, source, or authoritative documentation. Never invent APIs, package names, configuration keys, or command flags.

## 2. Canonical implementations and naming

- Maintain one authoritative implementation per distinct responsibility. Do not duplicate business logic, protocol definitions, constants, types, validation rules, configuration defaults, or state ownership.
- Reuse existing functions, objects, services, and interfaces when appropriate. Improve an inadequate canonical implementation rather than introducing a parallel one.
- Use one consistent conceptual name for each operation. Avoid competing helpers, aliases, redundant wrappers, and names such as `New`, `Fixed`, `V2`, or `Final` that conceal architectural drift.
- Use descriptive, idiomatic names and explicit units where useful (`timeout_ms`, `size_bytes`, `bandwidth_bps`). Follow existing language conventions.
- Legitimate overloads, trait/interface implementations, scoped symbols, compatibility adapters, and measured specialized implementations are allowed. Do not require globally unique function names or merge unrelated behavior just because it looks similar.
- Centralize shared definitions at their natural ownership boundary. Avoid creating a catch-all utility module or premature abstraction.
- Derive state from its authoritative source where possible; do not maintain redundant mutable copies without a synchronization strategy.

## 3. Object lifecycle and resource ownership

- Reuse expensive resources when safe: network endpoints and clients, connection pools, asynchronous runtimes, thread pools, buffer pools, configuration, and logging services.
- Define ownership, initialization, lifetime, sharing, cancellation, and cleanup explicitly. Avoid duplicate workers, timers, subscriptions, or accidental repeated initialization.
- Avoid unnecessary allocations, cloning, copying, serialization, and repeated expensive computations.
- Use language-appropriate ownership and dependency injection where useful. Do not introduce global mutable state or singletons merely to avoid object creation.
- Distinguish process-wide, peer-specific, session-specific, transfer-specific, and operation-specific resources. Do not share resources across incompatible lifetimes or security boundaries.
- Never reuse cryptographic nonces, keys, or ephemeral session state where the protocol requires uniqueness. Follow library lifecycle guarantees.

## 4. Architecture and readability

- Apply DRY, KISS, YAGNI, separation of concerns, single responsibility, least privilege, and appropriate SOLID principles pragmatically.
- Keep modules cohesive, dependencies explicit, and public interfaces narrow and predictable. Prefer composition when useful.
- Separate UI, application logic, networking, persistence, security, and platform-specific code. Keep the core independently testable.
- Avoid god objects, circular dependencies, hidden side effects, excessive inheritance, unnecessary layers, and speculative future features.
- Use straightforward control flow, meaningful names, appropriate types, and clear contracts. Avoid obscure one-liners and excessive nesting.
- Explain non-obvious decisions, invariants, and concurrency or security constraints in comments; do not restate obvious code.
- Do not impose arbitrary file or function length limits. Split code by responsibility, complexity, and readability.

## 5. Refactoring and code hygiene

- Before replacing a system, identify its behavioral contract, callers, compatibility requirements, and tests.
- Modify the canonical implementation, migrate callers, verify behavior, and remove superseded code when safe. Do not leave competing generations active indefinitely.
- Retain compatibility adapters only for a genuine requirement; document purpose and deprecation criteria.
- Remove dead functions, unused imports and dependencies, stale options, commented-out code, redundant wrappers, and obsolete debug instrumentation introduced or exposed by the change.
- Use version control as historical storage, not abandoned implementations in production files.
- Keep refactors relevant to the task. Do not introduce sweeping unrelated cleanup or change public behavior without justification.
- Avoid warning suppressions, unchecked casts, unsafe code, and lint exceptions without a specific documented reason.

## 6. Performance and scalability

- Choose appropriate algorithms and data structures; consider worst-case complexity and expected workloads.
- Minimize unnecessary allocations, copies, disk I/O, network round trips, lock contention, and repeated work.
- Use bounded queues, buffers, concurrency, and backpressure. Keep memory use independent of arbitrarily large input sizes where practical.
- Never block UI threads or async executors with long synchronous operations; use appropriate I/O and worker mechanisms.
- Measure baseline performance and profile real bottlenecks before significant optimization. Record reproducible workload, environment, methodology, and results.
- Do not claim measured gains without measurements. Distinguish estimates, algorithmic improvements, and actual benchmark results.
- Do not sacrifice authentication, encryption, integrity, reliability, or correctness for benchmark numbers.

## 7. Errors, state, and concurrency

- Validate inputs at trust boundaries. Return meaningful errors with context; never silently swallow failures or report success on failure.
- Distinguish recoverable and fatal errors. Use explicit timeouts, bounded retries, and appropriate backoff for external operations. Do not retry permanent or security failures indiscriminately.
- Ensure cleanup during failure and cancellation. Handle partial failures, interruptions, and unexpected shutdowns.
- Define authoritative state owners and legal transitions. Use explicit state machines where lifecycle complexity warrants them.
- Minimize shared mutable state; prevent races, deadlocks, duplicate subscriptions, and lock-order problems. Define task shutdown and cancellation behavior.
- Prefer idempotent operations where practical. Use atomic operations or transactions when consistency requires them.
- Do not substitute arbitrary sleeps, blanket exception handlers, or endless retries for proper synchronization or root-cause fixes.

## 8. Security and privacy

- Treat external data, remote peers, files, and protocol messages as untrusted. Enforce authentication and authorization at the actual trust boundary.
- Use established cryptographic protocols and maintained libraries. Never invent cryptographic primitives or bypass certificate, identity, or integrity verification.
- Apply least privilege, secure defaults, input size limits, resource limits, and fail-closed security behavior.
- Never hardcode secrets or expose private keys, credentials, tokens, invitation secrets, or sensitive content in logs, fixtures, or diagnostics.
- Validate filesystem paths, filenames, identifiers, lengths, and numeric conversions. Account for traversal, symlinks, junctions, reparse points, and race conditions as applicable.
- Keep dependency vulnerabilities, threat modeling, and security regression tests current. Document residual risks and trust assumptions.
- Do not introduce telemetry or external data transmission without a project requirement and appropriate user consent.

## 9. Dependency management

- Check existing dependencies and standard-library options before adding packages.
- Evaluate maintenance, licensing, security, compatibility, footprint, and performance. Prefer mature libraries over bespoke implementations of complex protocols.
- Avoid overlapping libraries for the same responsibility without justification.
- Maintain appropriate lockfiles and reproducible builds. Avoid unrelated upgrades and major migrations.
- Document significant dependency decisions and their tradeoffs.

## 10. Testing and verification

- Cover meaningful behavior with suitable unit, integration, end-to-end, failure-path, boundary, security, and regression tests. Add performance benchmarks where warranted.
- For bug fixes, reproduce the issue and add a regression test when practical.
- Test observable contracts rather than brittle implementation details. Include realistic inputs and adverse conditions.
- Use mocks only at appropriate boundaries; do not present mocked or placeholder behavior as working production functionality.
- Never delete failing tests, weaken valid assertions, hardcode expected test outputs, or bypass security to obtain passing results.
- Run relevant formatter, compiler/type checker, linter, test suite, and applicable security tooling using repository conventions. Successful compilation alone is not proof of correctness.
- Report exactly what was run, what passed or failed, and what remains untested. Do not claim real-world verification from simulations alone.

## 11. Root-cause debugging

1. Reproduce the issue where possible and collect evidence.
2. Trace the execution path, state transitions, and relevant dependencies.
3. Identify the underlying cause and affected scope.
4. Correct the canonical implementation rather than layering workarounds.
5. Add regression coverage and verify the original failure and surrounding behavior.

If evidence is incomplete, document uncertainty. Do not repeatedly modify code speculatively after failed attempts; reassess assumptions and gather new evidence.

## 12. Version control and change discipline

- Inspect status and relevant diffs before editing. Preserve user changes and unrelated work.
- Make small, coherent, reviewable changes. Avoid broad formatting churn and unnecessary rewrites.
- Never perform destructive repository operations, discard user work, or force-push without explicit authorization.
- Do not modify generated or third-party code when the authoritative source can be corrected. Regenerate artifacts through the appropriate process.
- Review final diffs for unintended changes, secrets, debug code, duplicated functionality, and regressions.
- Use clear commit messages when committing is authorized or required by project workflow.

## 13. Persistent planning and multi-agent coordination

Maintain root-level `PLAN.md` as the authoritative development progress record. Create it if absent before substantial implementation; otherwise update rather than replace existing useful content.

Track milestones, completion status, current implementation, architectural decisions and rationale, dependencies, known bugs, technical debt, security concerns, test and benchmark evidence, blockers, and immediate next steps. Determine milestone ordering based on dependencies and risk. Update after significant implementation, bugs, architectural changes, and milestones. Do not mark unverified features complete.

Keep durable architecture in `ARCHITECTURE.md` and security assumptions in `SECURITY.md` when appropriate; reference rather than duplicate these documents. Keep documentation aligned with actual code.

For delegated or parallel work, assign explicit ownership and acceptance criteria, communicate shared contracts, prevent overlapping edits, and review results before integration. Treat repository state and evidence as authoritative, not previous conversational claims or agent summaries.

## 14. AI-specific anti-patterns

Explicitly avoid:

- Recreating existing functionality because it was outside the current context.
- Adding competing systems to avoid understanding an existing architecture.
- Generating helpers, wrappers, interfaces, configuration, or boilerplate without meaningful benefit.
- Leaving silent placeholders, fake successes, unfinished migrations, or dead code behind.
- Making speculative changes without inspecting callers or validating assumptions.
- Fixing symptoms with special-case conditions, arbitrary sleeps, or retries.
- Silently changing contracts or weakening validation to pass tests.
- Claiming completion, security, or performance without evidence.
- Duplicating documentation or creating unnecessary files to demonstrate activity.

When uncertain, inspect, trace, test, and verify. Prefer a small correct change over a large speculative one.

## 15. Windows encrypted P2P file sharing — project-specific invariants

These requirements apply to the Windows file-sharing project. For reuse in an unrelated project, remove this section.

- Prefer direct authenticated end-to-end encrypted peer connections. Use mature QUIC/TLS and NAT traversal implementations rather than inventing cryptography or transport mechanisms.
- Treat signaling and relays as untrusted with respect to file content and peer authentication. A compromised signaling service must not be able to silently impersonate a trusted peer. Do not expose plaintext file manifests or content to infrastructure.
- Clearly distinguish direct and relayed connectivity. Never silently relay when relay use is prohibited. Document NAT/firewall cases where direct connectivity cannot work.
- Use explicit user authorization and narrowly scoped file-sharing access. Prevent arbitrary remote filesystem access, traversal, junction/reparse-point escapes, unintended overwrites, and automatic execution of received files.
- Store credentials using appropriate Windows-backed mechanisms. Preserve Windows security protections and avoid requiring administrator privileges for normal operation.
- Stream large files with bounded memory, pipelined disk/network operations, backpressure, and appropriately scoped reusable resources. Do not load entire large files into memory.
- Maintain verifiable partial-transfer state and validate resumed data. Detect source changes; finalize files only after successful integrity checks. Never report corrupted or incomplete transfers as successful.
- Keep networking and transfer logic independent of the Windows UI. Ensure progress updates do not block the transfer engine or UI thread.
- Benchmark throughput against measured network and disk capacity. Include latency, packet loss, interruptions, large files, small-file workloads, CPU/memory consumption, and direct versus relay behavior.
- Never disable encryption, identity checks, integrity verification, or resource bounds to improve performance. Document the threat model, privacy limitations, and infrastructure dependencies.

## 16. Completion gate

Before declaring a significant task complete, verify:

- [ ] Existing implementations and call sites were inspected.
- [ ] No unnecessary duplicate functions, objects, state, or systems were introduced.
- [ ] Naming, ownership, lifecycle, cleanup, and architecture remain consistent.
- [ ] Superseded code was removed or its retention justified.
- [ ] Error handling, concurrency, security, and performance implications were addressed.
- [ ] Relevant tests were added or updated; available checks were executed.
- [ ] Final diff was reviewed and user changes preserved.
- [ ] Documentation and `PLAN.md` reflect actual progress where applicable.
- [ ] Failures, blockers, limitations, and unverified behavior are explicitly reported.

If a check cannot be completed, explain why. Do not represent partial completion as full completion.
