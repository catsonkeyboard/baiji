# baiji

> A terminal AI coding agent built in Rust — a multi-crate workspace with a streaming ReAct runtime, multi-vendor providers (API-key-only setup), built-in coding tools, and sessions with JSONL persistence and context compaction.

![Rust](https://img.shields.io/badge/Rust-2024_Edition-orange?logo=rust)

![License](https://img.shields.io/badge/License-MIT-blue)

---

## Features

- 🤖 **Streaming ReAct loop** — reasoning + native tool calling, with steering (inject new instructions mid-run) and instant cancellation (`Esc`)
- 🔌 **Multi-vendor providers** — Anthropic Messages + OpenAI Chat Completions + OpenAI Responses protocols; 12 vendor presets (OpenAI, Anthropic, DeepSeek, GLM, Kimi, MiniMax, MiMo, Bailian, OpenRouter, xAI Grok, OpenCode Zen, TokenHub) with model auto-discovery
- 🧠 **Thinking/reasoning support** — hot-swappable reasoning level (`/thinking high`), cross-protocol replay of thinking blocks within the current tool loop
- 🛠️ **Built-in coding tools** — read / write / edit (multi-edit, mismatch hints, post-edit snippet) / bash / grep (grouped by enclosing symbol) / find / ls / search (BM25) / imports (tree-sitter index) / expand / recall (search past sessions) / webfetch / websearch (DuckDuckGo, no API key), plus external agent delegation (`/codex`, `/claude`, …)
- 🧵 **Context engineering** — reversible tool-output compression (content-addressed store + `expand` to recover), tiered compaction (deterministic or LLM-generated summaries), usage-anchored token estimation (cache-aware), Anthropic prompt-caching breakpoints, per-provider tool-schema normalization
- 🩹 **Robust loop** — recovers tool calls leaked as text markup (DSML / `to=functions.*`), retries empty responses, auto-continues truncated answers, repairs tool names and argument types
- 💾 **Sessions** — tree-structured (fork/branch), JSONL persistence, `--session <id>` resume, cross-session project memory
- 📋 **Todo & goal & spec modes** — long-horizon task state externalized; auto-continue chains runs until todos complete; spec-driven drafting → approve → implement
- 👥 **Subagents** — `task` tool spawns isolated-context read-only subagents with role files (`agents/*.md`), optional per-role model/thinking config
- 🛡️ **Guardrails** — blast-radius command-risk classifier (catastrophic commands blocked, irreversible ones must be justified and always confirmed, read-only ones skip the prompt), path whitelisting (lexical + realpath), HITL confirmation gates, plan mode (read-only tool gate), hook system (`exit 2` on `tool_call` blocks the call), AGENTS.md / CLAUDE.md project instructions, output truncation
- 🖥️ **TUI** — Ratatui UI with streaming Markdown render, inline edit/write diffs, concise tool summaries, multi-line composer (Shift/Alt+Enter, cursor editing, paste preserved), prompt history, 19 slash commands, fish-style ghost completion, bilingual (en/zh) interface
- 📊 **Observability** — correlated JSONL telemetry (`BAIJI_TELEMETRY=file`), daily-rotated logs, compression savings accounting

---

## Quick Start

### Prerequisites

- A Rust toolchain supporting edition 2024 and `std::fs::File::try_lock` (tested with Rust 1.98.1)
- An API key for any supported vendor

### Build and install

Build from the workspace root on macOS or Linux with a Rust toolchain and a C compiler.

```bash
git clone https://github.com/catsonkeyboard/baiji.git
cd baiji
cargo build --release --locked -p baiji --bin baiji
./target/release/baiji --version
```

To install the CLI on your Cargo bin path, run the following command from the same directory. You can also use `./target/release/baiji` directly in the examples below.

```bash
cargo install --path . --locked --bin baiji
```

### First run

1. Open the workspace you want to use. Run `baiji` once to create `~/.baiji/config.json` if it is missing. The [complete example](config.sample.json) matches the generated defaults.
2. The default provider is GLM. Set `ZHIPU_API_KEY` in your environment. To use a different vendor, edit the global configuration and set both `vendor` and the corresponding `api_key` reference. For example, use `"vendor": "openai"` together with `"api_key": "$OPENAI_API_KEY"`. If the key is missing, the first run exits before opening the TUI. Existing configuration files are preserved.
3. Run `baiji --doctor` to check your local settings. Then run `baiji` to start the terminal UI. Once the UI is open, `/config` lets you change providers and `/model` selects a model.

```bash
baiji --help
baiji --sessions                  # List saved sessions without creating files
baiji -e "Explain this project" --plan
baiji serve                       # Resident process for a desktop client
```

### Offline diagnostics

Run `baiji --doctor` in the project directory for a local readiness report. Use `baiji --doctor --json` in scripts. The JSON object includes `version`, `ready` and a `checks` array. Each check has a stable `name`, `status` (`ok`, `warning` or `error`), `code` and a human-readable `message`. The process exits with 1 for an error and 0 otherwise.

The check reads global and project settings, checks the provider route, credential presence and turn budget, inspects MCP configuration and trust, and checks local session and trace paths. It runs before logging or application setup and creates no files. It does not start MCP processes, contact providers, verify credentials online or test write permissions. If the log directory is occupied by a file, Baiji warns on stderr and continues without file logs. The report omits credential values, provider URLs, model names, commands and raw errors. An untrusted MCP configuration produces a warning because the application can still run without those tools.

### Configuration

The global file is `~/.baiji/config.json`. A project can override selected fields in `./.baiji/config.json`. The global settings control credentials, vendor routing, allowed paths and required confirmations. The minimal global example below uses the GLM environment variable.

```json
{
  "vendor": "glm",
  "api_key": "$ZHIPU_API_KEY"
}
```

See [config.sample.json](config.sample.json) for the full set of defaults, including model limits, retry settings, command approval, external agents, web tools and UI preferences.

- Set `model` to pin the model. If omitted, Baiji uses the endpoint default when available or queries the vendor's model list at startup.
- `vision_model` (optional) names a model of the same vendor that accepts images (e.g. GLM `"glm-4.6v"`). It only matters for `baiji serve`: a run that carries images uses it for the whole run, tool loop included, while runs without images keep using `model` (so a follow-up question goes back to `model`). With images but no `vision_model` the run does not start (`-32000`). Like `model`, a project may override it in `./.baiji/config.json`, but `status` — which is what the desktop pet checks before it sends an image — reads only the global `~/.baiji/config.json`, so a `vision_model` set only in a project config is not reported and the pet will not send images for it.
- `api_key` supports `$ENV_VAR` / `${ENV_VAR}` syntax; if omitted, the vendor's recommended env var is read.
- `endpoint` selects vendor endpoint variants — Coding Plan subscriptions use dedicated endpoints (e.g. GLM `"anthropic"` / `"coding"` / `"responses"`; deepseek/kimi/minimax/mimo/bailian expose verified `"anthropic"`-compatible endpoints).
- `thinking` sets the reasoning level: `"minimal"` / `"low"` / `"medium"` / `"high"` (null = off), mapped per protocol and hot-swappable via `/thinking`.
- `require_confirmation_tools` (HITL): listed tools prompt a y/a/n dialog before executing; empty list = auto-approve.
- `hooks` (global-only): user shell hooks on `run_start` / `turn_start` / `tool_call` / `tool_result` / `run_end`. Convention: **exit code 2 on `tool_call` blocks the call**; all other hook failures fail open. `BAIJI_HOOKS=off` disables.

### Editing and loading settings

On first launch the CLI creates a complete global template if needed, then loads the same project overrides and environment values as on later launches. Baiji expands environment references in JSON string values after parsing. Undefined references stay in the file. If the API key still starts with `$`, Baiji reports the missing value before making a request.

The `/config` wizard keeps its input separate from chat and masks the key on screen. Entering `$NAME` or `${NAME}` saves the reference. Entering a key directly saves it in the global configuration. Closing the picker or choosing manual entry cancels the pending model lookup.

The CLI and TUI use the same model routing rules. An explicit `base_url` pins model discovery to that gateway. A full inference URL such as `https://gateway.example/v1/messages` uses `https://gateway.example/v1/models` for discovery. Built-in Anthropic-compatible presets can still query the vendor's primary endpoint. Model discovery and inference follow redirects only within the same scheme, host and port. Configure the final URL if a gateway redirects to a different origin.

Settings updates lock the file beside the resolved target (normally `~/.baiji/config.json.lock`) and atomically replace the JSON file. If a concurrent save is in progress, retry the command. If another client changed the global vendor, endpoint, URL, protocol, model or key since startup, restart the stale terminal before switching models. `/thinking` edits only its own field. External editors that ignore the lock can still race a save.

### MCP Tools

Place an `mcporter.json` in the project root. It uses the `mcpServers` format with `command`, `args` and `env`. **Review the commands and the programs they refer to before trusting a project.** MCP starts local processes during setup, before any tool approval dialog.

Run `baiji --trust-mcp` from that directory to approve the current file. The command records a SHA-256 fingerprint under `~/.baiji/mcp-trust/` and exits without starting servers. It needs no model key. A different project directory or any change to the file requires fresh approval. The fingerprint covers the configuration bytes only. It does not track changes to executables or environment variables.

Untrusted configurations are skipped, including with `--yes`. Starting with `--plan` skips MCP for that process. In normal mode, trusted servers run in the project directory over stdio, serve repeated tool calls and restart lazily after a crash. Models see names like `mcp__<server>__<tool>`.

### Desktop pet integration (baiji serve)

`baiji serve` is a resident mode meant to be spawned by a desktop app (the desktop pet). One process serves many runs: it reads commands from stdin and writes responses and events to stdout, one JSON object per line. stdout carries protocol messages only; logs go to `~/.baiji/logs/`, fatal errors to stderr. When stdin closes, all runs are cancelled and the process exits after a short grace period (1.5 s at most); runs that are still stuck after the grace period are abandoned without a terminal event.

**Messages** are plain JSON lines without a `jsonrpc` field:

- request: `{"id": 1, "method": "...", "params": {...}}`
- response: `{"id": 1, "result": {...}}` or `{"id": 1, "error": {"code": -32000, "message": "..."}}`
- notification (no `id`): `{"method": "...", "params": {...}}`

**Methods** (client → baiji):

| Method | Params | Result |
|---|---|---|
| `status` | none | `{version, vendor, model, visionModel, ready, reason?}`. Reads the global config only, never touches the network; `model` is `null` when it would be auto-selected, `visionModel` is `null` when no `vision_model` is set (the desktop pet sends images only when it is not `null`) |
| `run/start` | `{runId, cwd, prompt, sessionId?, extraRoots?, images?}` | `{sessionId}`. Streams `run/event` notifications afterwards. `sessionId` continues an existing session; `extraRoots` are extra directories allowed for this run only; `images` attaches pictures to this question (see below) |
| `run/cancel` | `{runId}` | `{cancelled}` |

`run/cancel` also works during image loading, model discovery and MCP setup. If cancellation wins during preparation, a valid start receives its `sessionId` followed by a single `cancelled` event. A new session contains only its metadata. An existing session keeps its history. Neither records the cancelled prompt. File reads check for cancellation between chunks.

**Images** (`run/start`'s `images`) is an array of `{path, mimeType}`: `path` is an existing absolute file and `mimeType` is one of `image/png`, `image/jpeg`, `image/gif` or `image/webp`; at most 8 images per question, each file at most 20 MB and all of them together at most 40 MB (by file size). baiji reads the files when `run/start` arrives, before the run is assembled, so a file that is gone, unreadable, of another type or too large (the message names the file), more than 8 images, or a total over 40 MB is answered with `-32602`; no session is created and no `run/event` is sent. A run with images uses `vision_model` (see Configuration) and fails with `-32000` when there is none. Pictures are sent to the model with that one question only and are never written to the session file: one placeholder line per image, `[图片：<file name>]`, is appended to the prompt, and that text is what the session keeps. A follow-up question therefore sees the placeholders and the model's earlier answer, not the pictures, and is answered by `model` again.

**`approval/request`** goes the other way (baiji → client, a request with its own `id`): `params` is `{runId, tool, summary, reason?}`. Answer with `{"id": <same id>, "result": {"decision": "allow" | "allow_all" | "deny"}}`; any other answer, including an `error` response, counts as a denial. When the run is cancelled, its pending requests are abandoned and a late answer is ignored.

**`run/event`** notifications carry `{runId, event}`, where `event.type` is one of eight types: `turn_started`, `text_delta` (`text`), `text_reset` (the streamed text so far is discarded), `tool_started` (`callId`, `name`, `summary`), `tool_finished` (`callId`, `name`, `ok`, `summary`), `completed` (`answer`), `failed` (`error`) and `cancelled`. Every run ends with exactly one of `completed` / `failed` / `cancelled`, and that is its last line; the `run/start` response always comes before the run's first event. A run that cannot be prepared ends with an error response instead and sends no events. The one exception is a run abandoned at shutdown (see above), which gets no terminal event.

**Summaries** (`summary` in `tool_started`, `tool_finished` and `approval/request`) are a single line: the first non-empty line of the tool's main argument (or of its output for `tool_finished`), cut at 120 characters. When anything was left out — later non-empty lines, or the rest of an over-long first line — the summary ends with `…`, so it is at most 121 characters.

**Error codes:** `-32601` unknown method, `-32602` invalid params (including an image that is missing, unreadable, of an unsupported type or over 20 MB, more than 8 images, or images over 40 MB in total), `-32000` the run could not start (config or assembly failure, or images without a `vision_model`; the message says why, in plain words), `-32004` the session does not exist.

**Differences from the terminal:**

- Background jobs are off: `bash` has no `run_in_background` parameter and the `jobs` tool is not registered (a background request is still refused with a message telling the model to run in the foreground). Processes started with `&` inside a command are killed when the command returns: the whole process group gets `SIGKILL`. A command that moves itself out of the group (for example with `setsid`) can still escape.
- No plan mode and no auto-continue: a run ends when the model answers.
- The config is read fresh every time. `status` and every `run/start` re-read `~/.baiji/config.json` (and, for runs, `<cwd>/.baiji/config.json`), so changes made in the terminal apply to the next run without a restart. A missing or broken config is reported as an error; `serve` never generates a template file. Only model discovery results are cached in the process (at most four, so text runs and image runs do not push each other out), keyed by vendor, endpoint, base URL, protocol, model and a hash of the API key.
- Each run checks the trust record for `cwd/mcporter.json` before starting MCP servers.
- Within one `serve` process, each session has a single writer. A concurrent start for the same session returns `-32000` with `session is busy` and emits no events. Retry after the active run's terminal event. Other sessions can run concurrently.

---

## Architecture

See the [architecture review](docs/architecture-review.md) for module responsibilities, regression cases and the dependency checks.

```
crates/
  baiji-telemetry/   Span/event contracts (noop default, in-memory recorder, JSONL backend)
  baiji-command-risk/ Shell command risk classification and read-only policy
  baiji-context/     Shared token estimates, context budgets, and content-addressed storage
  baiji-ai/          Provider layer: types, Provider trait, Anthropic Messages,
                     OpenAI Chat Completions + Responses, 12-vendor registry, model discovery
  baiji-agent/       Agent runtime: AgentTool trait, ToolRegistry, streaming ReAct loop,
                     HookRegistry, SteeringQueue, ConfirmationGate, subagents
  baiji-tools/       Coding tools (read/write/edit/bash/grep/find/ls/search/imports/expand)
                     + ExecutionEnv (path whitelist, output truncation, timeouts)
                     + reversible output compressors
  baiji-harness/     AgentHarness: session tree, JSONL persistence, compaction,
                     skills, prompt templates, todo/goal/spec/memory, run loop
  baiji-extensions/  Plugin layer (Plugin/PluginManager) + built-ins: clock, safety,
                     command hooks, MCP stdio client
  baiji-app/         Shared application services for configuration, model resolution,
                     runtime assembly, session operations and run control
  baiji-tui/         Ratatui terminal UI (streaming, steering, ghost completion,
                     wizard, i18n en/zh)
src/                 Root binary with CLI parsing, logging, headless output and
                     the desktop client's JSON lines protocol
```

`baiji-agent` uses `baiji-ai` for model protocols, `baiji-context` for budget estimates and `baiji-telemetry` for spans. Tools and the harness both depend on the agent and use the same `ctx:` store. The harness only imports the tool crate in tests. `baiji-app` injects command policies through `baiji-extensions`.

### Application services

The terminal, headless CLI and desktop client share `AgentService::prepare`. The caller supplies the current config, work directory, session options and approval handler. The returned `SessionManager` owns the active session. The app crate has no terminal or desktop protocol dependency.

| Component | Responsibility |
| --- | --- |
| [ModelManager](crates/baiji-app/src/models.rs) | Coalesces discovery for identical configurations. Different models can initialize concurrently. Failed or cancelled lookups can be retried. |
| [SessionManager](crates/baiji-app/src/session.rs) | Manages history, branches, workflows and model switches. Plan mode and thinking level can change while the model is streaming. |
| [RunControl and RunSummary](crates/baiji-app/src/run.rs) | Carry cancellation and steering into a run. Clients receive progress through a callback and the final result after persistence and lock release. |
| [RunManager](crates/baiji-app/src/registry.rs) | Reserves run and session IDs for concurrent clients, orders cancellation and completion, and releases reservations on exit. |

The TUI uses `policy.auto_continue` or an active goal to continue unfinished tasks. The headless CLI opts in with `--continue-until-done`. Outside plan mode, `policy.auto_continue_max_turns` caps the main agent's turns across the initial run and all automatic follow-ups. Each run gets at most `max_turns` and at most the remaining chain budget. A zero chain budget rejects the input before it enters history. Planning and interruption both stop automatic follow-ups.

Tool results carry a structured `status` in new session logs. The TUI can still replay older records without it. A completed headless chain exits with code `2` if the user, a hook or a policy denied a tool in any run. An interrupted chain exits with `130`. The desktop protocol keeps the `tool_finished.ok` boolean.

During active runs, workflow commands report that the session is busy so the event loop can still process approvals and Esc.

### Agent run loop

```
AgentRuntime::run()
  ├─ drain steering queue (mid-run user instructions)
  └─ loop (≤ max_turns):
       ├─ ChatRequest(system + history + tool definitions)   # plan mode filters to read-only tools
       ├─ chat_stream (transient errors retried w/ backoff)  # HTTP status, stream error code or transport failure
       ├─ no tool calls → final answer, done
       └─ tool calls → per call:
            hooks.on_tool_call (Deny/Modify/Proceed)
            ConfirmationGate (HITL y/a/n) → execute → hooks.on_tool_result
            # up to eight independent calls per runtime, results in request order
       └─ context near window → elide old tool results (reversible, ctx-store handles)
```

Each run owns its approvals, cancellation token and steering queue. The executor applies plan restrictions, hooks and approval checks. `AgentHarness` persists new messages, pending tasks and usage before reporting completion. Clients receive one terminal event even if the first or last write fails.

### Tool scheduling and subagents

The [scheduler](crates/baiji-agent/src/runtime/scheduler.rs) runs adjacent independent calls concurrently, with a default limit of eight per runtime. A sequential tool or a call requiring confirmation waits for the preceding group to finish. The next group waits for that call. For example, two reads before an edit may overlap, and two reads after it can start only when the edit finishes. Results always follow the model's call order. Set `AgentRuntime::with_parallel_limit(1)` for serial execution.

An `AgentService` shares four subagent slots across its sessions by default. When slots are busy, a pending `task` can wait without occupying a worker in the same independent group. Cancellation or a new steering instruction wakes waiting tasks. Calls skipped before starting still have a matching result in history. Steering lets work already in progress finish.

The application builds subagents with `SubagentTool::from_runtime`. They inherit retry settings, the per-runtime tool concurrency limit and storage for elided results. Each subagent has its own history, read-only tool subset and turn budget. A role can select a different model. Concurrent requests for the same role model share provider initialization. Each parent model keeps at most 16 role providers and clears its cache on a model switch.

Direct external commands such as `/codex` use the registered tool in the active workspace. They pass through plan restrictions, tool hooks, confirmation and cancellation. A running task keeps its cancellation token if another command arrives. The tool output stays out of the model conversation. Embedded clients must register the tool before the TUI can offer its command.

### Streaming and retry behavior

Anthropic Messages, OpenAI Chat Completions and Responses share the [SSE reader](crates/baiji-ai/src/sse.rs). It accepts split UTF-8 characters, multiline data and a complete final frame without a trailing blank line. The buffer limit is 16 MiB per event. A clean EOF still flushes complete calls for gateways that omit the final marker. A transport error or a partial JSON frame at EOF discards the pending batch and can trigger a retry. A malformed complete frame ends the request.

The runtime joins tool arguments by call ID and preserves call order. Unknown IDs, duplicate starts and ambiguous fragments fail before scheduling. Responses can also supply complete arguments in a final event. If the model reaches its output limit after a tool header without arguments, the tool receives an error result and does not run.

Retries use the existing `retry` settings. The TUI and desktop stream reset the failed attempt and replay any confirmed prefix of a continued answer. Headless stdout is append-only. Its reset notice goes to stderr, so a consumer that needs to replace partial text should use the desktop event stream.

### Tracing a run

Set `BAIJI_TELEMETRY=file` or `BAIJI_TELEMETRY=jsonl` to enable local traces. Each prepared runtime creates a unique file under `~/.baiji/traces/`. A terminal session can contain several runs. Group records by file and `trace_id`, pair `span_start` and `span_end` by `span_id`, and use `parent_span_id` to follow nested work. The default backend records nothing.

- `harness.run` includes session persistence and records the number of messages before and after a successful or interrupted run.
- `agent.run` and `agent.turn` identify the model, protocol, turn budget and tool counts. `agent.tool` reports execution status, duration and compression savings. Child agents share the trace of the calling tool.
- `model.request` covers one attempt. It reports time to first text in milliseconds, token usage when available, HTTP status when present on failure, and retryability. A `model.retry` event records the reason, delay and whether streamed output was reset.
- The built-in instrumentation stores error categories such as `authentication`, `rate_limit`, `transport`, `turn_limit` and `storage`. It excludes prompts, tool arguments, response bodies and raw error details. It still includes model and tool names. Custom telemetry producers are responsible for their own attributes.

The file writer accepts up to 2,048 queued records. Under sustained overload, it drops excess records and reports their count in `telemetry.dropped` at flush or orderly shutdown. The last handle waits up to 250 ms for the queue to drain. Library users can call `JsonlTelemetry::try_flush` to wait explicitly and check for write errors. Traces are best-effort and separate from the session log.

### Session storage and context

Sessions with a project identifier can only resume in the original working directory. In the TUI, press `Ctrl+O`, then `a` to show all projects. Selecting another project's session opens a read-only preview. Press `Esc` or `q` to return to your draft. Older sessions without a project identifier can still resume in the current workspace.

Project memory lives in `~/.baiji/memory/`. Writers use a per-project lock and replace the file atomically. Readers skip expired facts. The next successful rewrite drops them. Invalid records block updates so the original file remains available for recovery.

The TUI, headless CLI and desktop client coordinate access to each session with a nonblocking file lock. Busy sessions reject competing writers. If another client has appended records since a session was loaded, reopen it with `/resume` or `--session` before sending another message. The check uses the length of the append-only log. It assumes all writers honor the lock and the filesystem supports it. On Windows the lock uses a separate `.lock` file beside the session.

After each tool batch, the assistant call, matching results and any changed todo snapshot are appended as ordinary JSONL records and synced together. Resuming restores the last saved tasks. Baiji never runs a command as part of loading a session. It matches calls and results by ID within each batch. Valid pairs stay in the model context even if a different call in the same batch has missing or ambiguous results. Those calls get an interruption notice. The original log stays intact. Check for side effects before repeating an interrupted action.

If an append or sync fails, Baiji compares the bytes written since the start of the batch with the expected records. It retries only the missing suffix or just the sync when all bytes match. A mismatch or a second failure stops the run. Reopen the session to load the records that reached disk before continuing.

Progress now flows through `EventSink` and `SessionManager::run_streaming`. The TUI queues up to 64 input and agent events and renders bursts of up to 32 events together. The desktop output writer allows up to 128 pending text deltas across runs. Approval requests, control replies and terminal events share the same FIFO and do not consume text slots. Cancellation can stop a blocked delta. At EOF the 1.5 second shutdown grace period also covers draining the writer.

Switching sessions resets the active goal, spec, expert mode and token estimates. Forks persist a snapshot of the current task list. Compaction keeps at least the current turn, even if `keep_recent_turns` is set to zero.

[Compaction](crates/baiji-harness/src/compaction.rs) skips prefixes containing only previously generated summaries. Both summary modes keep file lists from recorded tool calls. For long summaries, Baiji retains the beginning and the latest progress and marks the omitted middle. Original messages remain available through `recall`.

The summary targets a quarter of the configured compaction budget, limited by the space left after the intact turns and clamped to 256–4,096 estimated tokens. The optional model receives up to 8,192 estimated transcript tokens and a request for at most 1,024 output tokens. A very small budget or a large current turn can still exceed the compaction threshold. Token reports cover the corresponding assistant response. Tool results and later replies without usage reports are estimated separately.

`/model` uses the same routing rules as startup. It preserves `base_url`, `protocol`, explicit compaction budgets and disabled compaction. A model switch also refreshes the provider used by new subagent tasks. When using a custom gateway, change `vendor` and `base_url` together in the global config before restarting to switch vendors.

---

The CLI and TUI use the same indexed session tree. Missing parents appear as roots. Cycles are broken in the display index only, leaving the underlying JSONL unchanged. Spec filenames preserve Unicode letters and digits. Approving a spec twice leaves task progress and the session log unchanged.

### Reading history and large outputs

`recall` with `scope: "current"` opens the active session directly, even if it falls outside the 300 most recently modified logs. Project and all-session searches examine up to 300 recent candidates. Search and range reads count raw messages before compaction. A summary, todo snapshot or incomplete trailing JSON line does not consume a message number. Each scan stops at the file size observed when it opened the log.

`read` and `expand` use one-based line numbers. Supply `offset` and `limit` for a small page. The file-size policy still applies to `read`. If `expand` is truncated, page through the original `ctx:` handle. Repeated expansions reuse that handle. If a cached read points to a missing or truncated backing file, Baiji reads the source again.

`jobs output` snapshots the log at its current size. It streams large snapshots to the context store when configured and keeps a bounded preview in memory. Running jobs can still grow their log files on disk. A background command appears in the job list only after startup succeeds. The last owner of the registry releases running jobs and their log files on normal shutdown.

### Terminal rendering

The TUI indexes the cumulative display rows of completed messages. Redrawing an unchanged viewport uses a binary search to find the first visible entry and copies only visible rows. Tool results inserted out of order invalidate the affected suffix. A change of width, theme or language rebuilds the layout. The streaming Markdown and reasoning rows are reused until their contents or layout change. See the [local performance measurements](docs/performance.md).

## Keyboard & Commands

| Key         | Action                                        |
| ----------- | --------------------------------------------- |
| `Enter`     | Send message (mid-run = steering)             |
| `Esc`       | Cancel current run / stop auto-continue chain |
| `Ctrl+O`    | Session picker (switch / fork)                |
| `Ctrl+C`    | Quit                                          |
| `PgUp/PgDn` | Scroll chat history                           |

19 slash commands: `/help` `/config` `/model` `/thinking` `/plan` `/goal` `/spec` `/experts` `/subagents` `/todos` `/tasks` `/kill` `/compact` `/usage` `/status` `/session` `/fork` `/new` `/resume` — plus dynamic `/codex`-style commands for configured external agents. Ghost completion suggests as you type; `Tab` accepts.

---

## Development

Before preparing a release, run `bash scripts/preflight.sh` with the locked dependencies cached. It checks local file paths in Git and Cargo source inventories, runs the workspace checks, builds the optimized `baiji` binary and runs the CLI smoke tests against that build. See the [release checklist](docs/release-preflight.md) for scope and remaining integration work.

The [live integration guide](docs/live-integration.md) covers local HTTP and MCP fixtures, opt-in GLM Coding tests and the desktop protocol. The GLM tests consume API quota. Both the standard workspace suite and the release checklist leave them disabled.

The [stability checks](docs/stability.md) exercise interrupted sessions, transport retries, large tool outputs and overlapping runs against a temporary loopback provider.

See the [0.3.0 release notes](CHANGELOG.md) and the [release candidate guide](docs/release-candidate.md) for the Apple Silicon and Linux x86-64 musl builds. The packaging script stages the candidate version separately and leaves the workspace version and Git tags unchanged. The [final checks](docs/final-acceptance.md) distinguish runtime tests on macOS from static inspection of the Linux executable.

Run [the workspace checks](scripts/check.sh) with `bash scripts/check.sh` after the locked Cargo dependencies are cached. This checks formatting, whitespace, strict Clippy, documentation, the build and the test suite. It skips the local HTTP listener and MCP subprocess fixtures, and verifies that every exclusion still matches exactly one test. Cargo runs in offline mode. This flag controls dependency resolution and does not sandbox test code. The [pull request workflow](.github/workflows/check.yml) fetches dependencies first and runs the same script on Linux.

See [Performance measurements](docs/performance.md) for the workload definitions and results. Each query checks filesystem visibility, ignore rules and size limits before reusing per-file parse results and BM25 postings. The application keeps the latest search snapshot for reuse across requests.

```bash
cargo build                # Build the whole workspace
cargo test --workspace     # Includes local HTTP fixtures and MCP subprocesses
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
cargo test -p baiji-agent  # Test a single crate
cargo run                  # Local logs go to ~/.baiji/logs/
cargo build --release      # Optimized build
cargo bench -p baiji --bench agent_perf   # Local synthetic workloads, no API key
```

Unit tests live next to their implementations. Integration tests under [tests](tests) exercise the CLI, workspace dependency boundaries and tool scheduling.

---

## License

[MIT](./LICENSE) © [catsonkeyboard](https://github.com/catsonkeyboard)
