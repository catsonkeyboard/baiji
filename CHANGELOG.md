# Baiji release notes

## 0.3.0 (unreleased)

The first candidate is `0.3.0-rc.1`. It targets macOS on Apple Silicon and Linux x86-64 with musl. The Linux executable has been cross-compiled and inspected. Runtime validation on Linux is pending.

### Since the first candidate

- [Subscription performance](docs/chatgpt-subscription.md) adds live activity signals, compact tool schemas and reversible lookups for long tasks. Staged work shows the active file scope, open task IDs and rechecked dependency outputs.

- [ChatGPT subscription](docs/chatgpt-subscription.md) through Codex CLI is the new setup default. Existing provider routes remain available. Approved design cases can also check known faulty implementations, and the opt-in engineering suite now uses ChatGPT.

- [Coding across modules](docs/coding-core.md) adds opt-in adaptive reasoning, multi-entry context ranking and a local migration check that compares caller identities before and after a rename.

- [Model reliability](docs/model-reliability.md) adds optional provider wait limits, per-phase timing, draft-only reasoning settings, immediate draft checks and explicit recovery for incomplete specifications.

- [Adaptive execution](docs/adaptive-execution.md) adds draft clarification, atomic prerequisite insertion, repair guidance based on successive failures, opt-in verification path coverage and repeated-task evaluation.

- [Coding efficiency](docs/coding-efficiency.md) adds guarded line edits, request-only deduplication of overlapping pages, intermediate stage handoffs and an optional first-pass implementation gate.

- [Staged delivery](docs/staged-delivery.md) adds dependency-ordered implementation, file scope checks, automatic local change review and recovery checks. The optional delivery gate requires both the approved case runner and a separate project check.

- [Structured designs](docs/autonomous-delivery.md) connect requirements, reviewed tasks and generated acceptance cases. A project-configured runner verifies approved case inputs, and reports distinguish missing evidence from successful execution.

- [Engineering evaluations](docs/field-evaluation.md) add persistent task splits, source locations for failed checks, downstream Cargo package selection and historical quality comparisons. The optional regression gate detects missing evidence and resource increases as well as functional regressions.

- [Coding quality](docs/coding-quality.md) adds offline model comparisons with `baiji eval`, JSON output assertions for verification and independent subagent reviews. The optional `--require-behavior` gate returns exit code 3 for insufficient evidence, differing plans or unresolved reviews.

- [Large project workflows](docs/large-project-collaboration.md) support scoped incremental indexes, review assignments, shared subagent budgets, optional file revision checks and dependency-ordered verification rules.

- [Impact analysis and task recovery](docs/engineering-execution.md) trace indirect consumers and tests, support dependency-driven changes to the task order, and track unresolved edits through explicit continuation. CLI automation returns exit code 2 for outstanding file failures. Desktop protocol 2 reports these runs as failed.

- [Coding workflows](docs/intelligent-coding.md) add ordered task planning, cross-file edit preflight, retry guidance and compact read results. Verification repairs can distinguish a repeated diagnostic. Project memory releases its file lock explicitly when an export or edit finishes.

- [Terminal and recovery improvements](docs/product-polish.md) reduce the memory used by long transcripts, show retry timing, preserve a local preview of an incomplete reply and direct users back to the saved session after a conflict.

- [Long-session improvements](docs/product-polish.md) bound terminal layout caches, keep idle windows quiet and surface retry and session recovery instructions. Automatic follow-ups track actual edits and prioritize the current task list.

- [Long-session search](docs/daily-use.md) now filters incrementally, tracks matching rows and preserves the current message across a refresh. Project indexing avoids repeated folder comparisons and qualifier conversions.

- [Product acceptance](docs/product-acceptance.md) now covers cross-client task handoff and real Gradle builds. A new task or confirmed workspace restore retires stale checks. Interrupted checks and denied headless verification remain visible in session history.

- [Desktop protocol 2](docs/desktop-integration.md) adds project session queries, progress, separate verification results and approvals, pause and explicit recovery. Pet can select a model for one run. Existing clients keep the original stream unless they opt in.

- Open the [conversation reader](docs/tui-personalization.md) with F2, search with F3, restore prompts with Ctrl+R and preview code blocks with F5. Use F10 for theme colors, layouts, shortcut overrides and optional mouse interaction.

- Inspect [usage and cost estimates](docs/usage.md) in F9, `/usage` or `baiji usage`. Configure local pricing, recording and advisory budgets in `/settings usage`. The new daily ledger contains metadata only. Set `BAIJI_USAGE=off` to stop recording.

- Switch [projects](docs/projects.md) with F8 or `/projects`, pin recent directories and use `-C` and `--add-dir` in the CLI. Input history, model session recall and cached tool outputs are scoped to the project. Existing unscoped history and cache files remain untouched.

- Monitor [subagent tasks](docs/subagents.md) with F7 or `/subagents`. View isolated output, elapsed time, model and tokens, cancel individual calls, retry failures and inspect batch results. Configure session limits and role models. Structured CLI results include per-attempt metadata.

- Browse [skills and extensions](docs/skills-and-extensions.md) with `/skills`. Toggle skills for a session, reload configuration and instructions, inspect recent calls, plugins and MCP tools, or run `baiji skills doctor` offline.

- Inspect definitions, references, types, documentation, signatures and diagnostics with [`/lsp` and `baiji lsp`](docs/lsp.md). Manage local language servers and send post-edit diagnostic summaries to the agent in authorized workspaces.

- Build and refresh a local project index with `baiji index` or `/index`. Inspect module dependencies, Java and other language declarations, related code and candidate call paths. Press F6 to review task-based suggestions or opt in with `--auto-refs`.

- Search, edit, pin and categorize project notes in `/memory`. Renew expired notes, keep sensitive entries local, resolve duplicate imports and review JSON or JSONL transfers before saving.

- Route conversations, coding, planning, vision, summaries, subagents and reviews independently. Inspect `/route` or use `--route` for a single CLI request. Configure ordered fallback models, cooldowns and request limits globally. Switching profiles automatically requires explicit opt-in.

- Attach and preview multiple images in the terminal with `/image`, clipboard, region capture or workspace references. One-shot commands accept repeated `--image` options and offline metadata previews. Image bytes are scoped to the current run.

- Manage named provider profiles and gateways with `/models`. Search and filter models, save favorites, inspect reported capabilities and limits, and confirm optional catalog or inference checks with elapsed times.

- Compare global, project and running settings in `/settings`. Search and validate one field at a time, review overrides before saving, restore defaults and bind API keys to existing environment variables. Changes to startup policies are marked for restart.

- One-shot requests accept `--json`, `--stream-json`, `--output` and `--model`. Automation receives one authoritative final answer with task and session IDs, usage, timings, tool and file changes, verification reports and stable errors. Exhausting automatic continuation with unfinished work returns exit code 1.

- Review selected patches with validated file and line references. Generate and edit bilingual Conventional Commits drafts, split them by feature and separately confirm individual local commits from staged blobs. Recognized Git mutations through Bash require one interactive decision per action.

- Inspect local Git status, staged and unstaged differences, branches, commits and line attribution. Branch creation and switching have a separate confirmation step. Use `@git:diff`, `@git:staged` and `@git:last` to review patches before sharing. Configuration and checkpoint writes now explicitly release file locks during concurrent process startup.

- Inspect task and operation history, undo a selected line block, redo a batch and opt in to session-bound checkpoint storage. Multi-file restores attempt compensation on failure. Verification now discovers nested modules, supports path rules and stores bounded result summaries for comparison.

- Inspect and revoke temporary grants with `/permissions`. Task approvals can be limited to a tool, an exact directory or a foreground command family. Irreversible Bash operations reach the approver even when ordinary Bash prompts are off. Review project MCP trust and disable individual services. Use `baiji --untrust-mcp` for offline revocation.

- Select line ranges with `@path#L10-20`, search across directories, mark several files and review individual attachments. The TUI tracks recent files, pins and exclusions for the active session. Use `/context` to inspect token estimates and compaction.

- Use F1 or `/help` for bilingual command search, and Tab for argument completion. `/btw` asks the current model a temporary question without adding it to main chat history. Use `--no-context` after `/btw` to exclude recent messages. CLI argument errors now fail before startup and suggest nearby spellings.

- TUI task control now supports `/progress`, `/pause`, `/stop`, `/goal edit` and manual `/todo` changes. A paused task can resume explicitly. Task guards limit repeated calls, stalled follow-ups and optional main-model token consumption. Session summaries report turn counts, usage and blockers.

- Reopen a session to inspect the saved goal, spec phase, linked task progress, expert mode, interruption reason and last verification summary. Use `/continue` to resume unfinished work. Check the spec file again if its contents changed. Approval grants stay local to the original run.

- TUI tasks with tracked edits now select verification checks for Rust, Node.js, Python, Maven and Gradle. Use `/verify plan` to inspect, `/verify last` to review results or `/verify off` to disable automatic checks. The CLI adds `--verify-plan` and opt-in `-e ... --verify`. A project may supply `.baiji/verify.json`. Check approvals stay separate from the editing run. Model-assisted repair is off by default.

- Review TUI file changes with `/changes` and `/diff`. Preview `/undo` for the last edit, a file or the whole task. `/checkpoint` and `/restore` cover built-in file operations across tasks in the same open session. Snapshots stay in memory. Inspect the reversal and press `y` to confirm. Conflicting changes block restoration.

- Attach project files and directory listings with `@path`. Press Tab to complete a path and Enter to review it before sending. Headless users can inspect a local snapshot with `--preview-refs` or attach files with `--refs`. Original prompts keep their paths and session resume does not reattach the files.

- Resume the latest nonempty conversation in this project with `baiji --continue`, or open a specific ID with `--session`. Both work in the terminal and with `-e`.
- Use `Ctrl+O` or `/resume [text]` to search, rename, favorite, pin, archive and restore conversations. The CLI supports the same operations, local summaries and Markdown or JSON export. Session labels live alongside the original logs in `*.meta.json` files. Include them in backups.

- Interactive first launch now offers English and Chinese setup before chat. Use `baiji init` to configure the global file separately. Choose optional model discovery or manual entry, review the masked credential choice and save explicitly.
- Use `/plan approve` to execute a reviewed plan. An empty Enter leaves the session read-only. Planning and spec prompts keep case-sensitive identifiers intact.
- Approving a spec preserves existing task IDs, progress and notes. Unrelated tasks no longer keep the active spec running.
- Interactive file approvals show the proposed disk changes with line numbers, sizes and scrolling. If the file changes before approval takes effect, Baiji refuses the stale write and asks again on the next attempt.

### Before upgrading

- Back up the current executable, the private `~/.baiji` directory and any project settings. Stop active runs before changing versions.
- Review each project's `mcporter.json`. Baiji now starts project MCP processes only after explicit trust with `baiji --trust-mcp`. Review the configuration again after changes. Plan mode skips MCP startup.
- Run `baiji --doctor` for local readiness checks. Use `baiji --doctor --json` in scripts. These checks do not contact the model provider.
- Open project-bound sessions from their original project. If another client has written to a session, reopen it before continuing. Older sessions without a project identifier remain readable.

### Changes

- The terminal UI, CLI and desktop protocol share startup, model selection and session handling. Approval decisions apply to a single run.
- Tool output can be paged through `expand`. Session recovery pairs calls and results by ID and flags interrupted actions whose result is uncertain. Check existing side effects before retrying.
- Streaming retries clear abandoned text in the terminal UI and desktop event stream. The CLI keeps streaming to stdout and reports a reset on stderr.
- Reading an empty session list no longer creates files. An unavailable log directory produces a warning, allowing configuration diagnostics to continue.
- Provider debug output omits credentials and gateway URLs. Dependency updates preserve the timestamp format of existing sessions and project memory.

### Integration changes

Workflow mutations such as `goal_set`, `spec_end` and `experts_set` now return a result so callers can handle persistence errors. Code constructing `RunOptions` or `RunControl` directly can use `..Default::default()` for the additional task control fields. Rust consumers should check the runtime, event, tool status and TUI interfaces before upgrading. Rust code constructing `baiji_app::RunRequest` directly must supply `references: None` for plain requests or use `RunRequest::text`. The CLI remains the distribution target. For desktop clients, handle `text_reset` and use the final `completed.answer` when replacing a partial stream.

### Limits and rollback

The macOS candidate is ad hoc signed. Public distribution signing and notarization are pending. Keep both binaries in separate directories. To roll back, stop all writers, save the new data separately and switch to the previous binary. Restore an older data snapshot in isolation first. Old clients may start MCP commands without explicit trust and can remove expired memory records while reading them.
