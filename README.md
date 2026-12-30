# baiji

> A terminal AI coding agent built in Rust — a multi-crate workspace with a streaming ReAct runtime, ChatGPT subscription and API-key providers, built-in coding tools, and sessions with JSONL persistence and context compaction.

![Rust](https://img.shields.io/badge/Rust-2024_Edition-orange?logo=rust)

![License](https://img.shields.io/badge/License-MIT-blue)

---

[Product roadmap in Chinese](docs/product-roadmap.md)

## Features

- 🤖 **Streaming ReAct loop** — reasoning + native tool calling, with steering (inject new instructions mid-run) and instant cancellation (`Esc`)
- 🔌 **Multi-vendor providers** — [ChatGPT subscription](docs/chatgpt-subscription.md), Anthropic Messages, OpenAI Chat Completions and Responses. 13 presets (ChatGPT, OpenAI, Anthropic, DeepSeek, GLM, Kimi, MiniMax, MiMo, Bailian, OpenRouter, xAI Grok, OpenCode Zen, TokenHub) with discovery where available
- 🧠 **Thinking/reasoning support** — hot-swappable reasoning level (`/thinking high`), cross-protocol replay of thinking blocks within the current tool loop
- 🛠️ **Built-in coding tools** — read / write / edit (multi-edit, revision-bound line ranges, mismatch hints, post-edit snippet) / bash / grep (grouped by enclosing symbol) / find / ls / search (BM25) / imports (tree-sitter index) / expand / recall (search past sessions) / webfetch / websearch (DuckDuckGo, no API key), plus external agent delegation (`/codex`, `/claude`, …)
- 🧵 **Context engineering** — reversible tool-output compression (content-addressed store + `expand` to recover), tiered compaction (deterministic or LLM-generated summaries), usage-anchored token estimation (cache-aware), Anthropic prompt-caching breakpoints, per-provider tool-schema normalization
- 🩹 **Robust loop** — recovers tool calls leaked as text markup (DSML / `to=functions.*`), retries empty responses, auto-continues truncated answers, repairs tool names and argument types
- 💾 **Sessions** — branching history, search, favorites, pins, archiving, local summaries and Markdown or JSON export
- 📋 **Todo & goal & spec modes** — long-horizon task state externalized; auto-continue chains runs until todos complete; spec-driven drafting → approve → implement
- 👥 **[Subagents](docs/subagents.md)** — `task` tool spawns isolated-context read-only subagents with role files (`agents/*.md`), optional per-role model/thinking config
- 🛡️ **Guardrails** — blast-radius command-risk classifier (catastrophic commands blocked, irreversible ones must be justified and always confirmed, read-only ones skip the prompt), path whitelisting (lexical + realpath), HITL confirmation gates, plan mode (read-only tool gate), hook system (`exit 2` on `tool_call` blocks the call), AGENTS.md / CLAUDE.md project instructions, output truncation
- 🖥️ **TUI** — Ratatui UI with streaming Markdown render, inline edit/write diffs, concise tool summaries, multi-line composer (Shift/Alt+Enter, cursor editing, paste preserved), prompt history, 55 slash commands, fish-style ghost completion, bilingual (en/zh) interface
- 📊 **Observability** — correlated JSONL telemetry (`BAIJI_TELEMETRY=file`), daily-rotated logs, compression savings accounting

---

## Quick Start

### Prerequisites

- A Rust toolchain supporting edition 2024 and `std::fs::File::try_lock` (tested with Rust 1.98.1)
- For the default ChatGPT subscription, install the [official Codex CLI](https://developers.openai.com/codex/cli/) and sign in with `codex login`. Other providers use their own API keys.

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

New configurations use `chatgpt` with `gpt-6.3-astra`. Select **Sign in with ChatGPT** in `codex login` and check `codex login status`. Choose a different supported model ID if needed. For this provider, skip the endpoint and API key steps below. Baiji passes one structured turn at a time through Codex CLI. It validates the complete response before displaying text or dispatching tool requests. Use `/progress` to check activity during long turns. The default subscription view uses concise built-in tool descriptions and lets the model recover older lookups with `expand`. See [setup and limitations](docs/chatgpt-subscription.md).

In an interactive terminal, run `baiji` from a trusted workspace. The setup wizard opens before chat when the global configuration is missing or its API key is unavailable. Run `baiji init` at any time to configure the global file and exit without starting a session.

1. Choose English or 简体中文, then select a provider. For an API-key provider also select its endpoint.
2. For API-key providers enter an environment reference such as `$OPENAI_API_KEY` or paste a key. A blank field keeps an existing credential for the same provider or uses the selected provider's recommended environment variable. References must resolve before saving. Key input is masked. A literal key is stored as plain text in the private global file.
3. Choose **Check connection and list models** for an optional request to the selected endpoint's models API. This checks listing access without sending a chat message. Press **M** to enter a model ID directly, including while a request is pending. A successful list request does not guarantee access to every model.
4. Review your choices and press **S** to save. **Shift+Tab** goes back. **Esc** or **Ctrl+C** cancels without writing the configuration. Starting with `baiji` continues into chat, where `/config` and `/model` remain available.

Setup edits only `~/.baiji/config.json`. The [example](config.sample.json) shows the starting defaults. Project overrides apply when chat starts. If the global file changes during setup, reopen the wizard to review the new values. A custom gateway or protocol must be reviewed in the global file before changing providers.

```bash
baiji --help
baiji --sessions                  # List saved sessions without creating files
baiji --continue                  # Reopen the most recent conversation in this project
baiji -e "Explain this project" --plan
baiji serve                       # Resident process for a desktop client
```

### Offline diagnostics

Run `baiji --doctor` in the project directory for a local readiness report. Use `baiji --doctor --json` in scripts. The JSON object includes `version`, `ready` and a `checks` array. Each check has a stable `name`, `status` (`ok`, `warning` or `error`), `code` and a human-readable `message`. The process exits with 1 for an error and 0 otherwise.

The check reads global and project settings, checks the provider route, credential presence and turn budget, inspects MCP configuration and trust, and checks local session and trace paths. It runs before logging or application setup. ChatGPT checks invoke `codex login status` in a temporary directory. It does not start MCP processes, contact providers, verify credentials online or test write permissions. If the log directory is occupied by a file, Baiji warns on stderr and continues without file logs. The report omits credential values, provider URLs, model names, commands and raw errors. An untrusted MCP configuration produces a warning because the application can still run without those tools.

### Projects and working directories

Use [`/projects`](docs/projects.md) or **F8** to search recent workspaces, pin a project and switch without leaving the terminal. Enter resumes the latest eligible session in that project or starts a new one. Press `n` to start fresh. Review the full path before confirming. Finish running tasks and handle drafts first.

```bash
baiji projects list --json
baiji projects pin ../backend
baiji -C ../backend --continue
baiji --cwd ../backend --add-dir ../shared --plan -e "Compare the interface definitions"
baiji -C ../backend index status --json
```

`-C` sets the primary project, including relative file arguments and output paths. Repeat `--add-dir` for up to eight additional tool directories. In the TUI, use `/projects add-dir <path>` and `/projects remove-dir <path>`. These grants expose the directory paths to the model and allow file access under the current approval policy. Extra directories do not supply configuration, memory or server trust. Switching primary projects clears these grants.

Recent paths and timestamps are stored in `~/.baiji/projects.json`. Set `BAIJI_PROJECTS=off` to skip automatic registration. Input history and reversible tool output caches are now project-specific. Old unscoped cache files remain on disk and are not automatically imported.

### Configuration

Open [`/settings`](docs/settings-center.md) in an idle TUI to compare global, project, merged and running values. Use Tab to switch scope, ←/→ to change groups, `/` to search, Enter to edit and `y` to confirm. Try `/settings project ui.language`, `/settings verify` or `/settings env`. Press `r` to preview a single-field reset. Credentials stay in a separate masked editor. The panel marks settings that require a restart and routes MCP trust decisions to `/permissions mcp`.

The global file is `~/.baiji/config.json`. A project can override selected fields in `./.baiji/config.json`. The global settings control credentials, vendor routing, allowed paths and required confirmations. The minimal global example below uses the existing ChatGPT login.

```json
{
  "vendor": "chatgpt",
  "model": "gpt-6.3-astra",
  "vision_model": "gpt-6.3-astra"
}
```

See [config.sample.json](config.sample.json) for the full set of defaults, including model limits, retry settings, command approval, external agents, web tools and UI preferences.

- Set `model` to pin the model. If omitted, Baiji uses the endpoint default when available or queries the vendor's model list at startup.
- `vision_model` (optional) names a model of the same vendor that accepts images (e.g. GLM `"glm-4.6v"`). TUI, one-shot CLI and desktop image requests use this model throughout the tool loop. A later text request returns to `model`. Without `vision_model`, choose a model for the request in the terminal or use `--model` in the CLI. Desktop image requests without a configured vision model fail with `-32000`. Like `model`, a project may override it in `./.baiji/config.json`, but `status` — which is what the desktop pet checks before it sends an image — reads only the global `~/.baiji/config.json`, so a `vision_model` set only in a project config is not reported and the pet will not send images for it.
- For API-key providers, `api_key` supports `$ENV_VAR` / `${ENV_VAR}` syntax; if omitted, the vendor's recommended env var is read.
- `endpoint` selects vendor endpoint variants — Coding Plan subscriptions use dedicated endpoints (e.g. GLM `"anthropic"` / `"coding"` / `"responses"`; deepseek/kimi/minimax/mimo/bailian expose verified `"anthropic"`-compatible endpoints).
- `thinking` sets the reasoning level: `"minimal"` / `"low"` / `"medium"` / `"high"` (null = off), mapped per protocol and hot-swappable via `/thinking`.
- `require_confirmation_tools` (HITL): listed tools prompt before execution. An empty list skips ordinary prompts. Irreversible Bash commands still go through the configured approver.
- `hooks` (global-only): user shell hooks on `run_start` / `turn_start` / `tool_call` / `tool_result` / `run_end`. Convention: **exit code 2 on `tool_call` blocks the call**; all other hook failures fail open. `BAIJI_HOOKS=off` disables.

### Image input

In the TUI, attach `@screens/before.png` or `@"screens/after update.png"` to a regular message. Press Ctrl+V for a clipboard image, Ctrl+G for an interactive screenshot, or F4 to manage attachments. Review the thumbnails and destination, use `d` to remove an image or `m` to select a vision model for this request, then press `y` on the send preview. See the [image input guide](docs/image-input.md) for platform requirements and privacy details.

```bash
baiji -e "Compare these screens" --image before.png --image after.png --preview-refs
baiji -e "Compare these screens" --image before.png --image after.png --plan
baiji -e "Describe this image" --image demo.png --model gpt-6.3-astra --json
```

Use workspace PNG, JPEG, GIF or WebP files. The limit is eight images, 20 MiB each and 40 MiB total. Offline preview reports metadata. Sending includes original file metadata and any additional frames. Only basename placeholders remain in the user message after the run.

### Provider profiles and model catalog

Open [`/models`](docs/model-profiles.md) to manage multiple providers and custom gateways. Start with `/models add`. Each profile has its own route, credential binding, chat and vision models, and favorites. Use Tab to browse profiles, `r` to fetch models, `/` to search, `s` to cycle filters, `f` to favorite and Enter to review a switch. The panel distinguishes provider-reported limits from estimates and marks undeclared capabilities as unknown.

Use `/models use lab [model-id]` to preview a switch and press `y` to confirm. Subsequent requests may include conversation history. Use `/new` for a separate conversation. The optional `t` test sends only a fixed prompt to the selected model, reports elapsed time and may incur charges. Both network actions require confirmation.

The active profile uses the original top-level global fields. Other routes and profile-specific favorites live under `model_profiles` in the same global file. Project settings cannot supply profiles or credentials. A project model override still applies on the next launch.

### Task routing and failover

Use [`/route`](docs/model-routing.md) to inspect model selection, remaining cooldowns and request counts. Select `/route chat`, `/route coding` or `/route architecture` for the current terminal. Use `/route auto` to restore the default. For a single CLI task use `baiji -e "Review service boundaries" --route architecture --plan --json`.

Configure `routing` in the global file or in `/settings routing`, then restart. Independent rules cover chat, coding, architecture, vision, summaries, subagents and patch reviews. Each rule accepts an optional `primary`, up to three ordered `fallbacks`, and an output cap. A transient failure before output can switch to the next available destination. Authentication failures and partially emitted responses stop the failover chain. The global `max_requests_per_task` limit includes failed requests and backups.

Automatic use of another profile requires an explicit global `routing.allow_cross_provider` opt-in. The destination may receive conversation history, tool results, attached files or images. The default template leaves this disabled and contains no routing rules.

### Editing and loading settings

Headless runs (`-e`) and non-interactive startup keep the existing template behavior and never prompt. `baiji init` requires terminal input and output. The read-only commands and `baiji serve` skip setup. Baiji expands environment references in JSON string values after parsing. Undefined references stay in the file. If the API key still starts with `$`, Baiji reports the missing value before making a request.

The `/config` wizard keeps its input separate from chat and masks the key on screen. Entering `$NAME` or `${NAME}` saves the reference. Entering a key directly saves it in the global configuration. Closing the picker or choosing manual entry cancels the pending model lookup.

The CLI and TUI use the same model routing rules. An explicit `base_url` pins model discovery to that gateway. A full inference URL such as `https://gateway.example/v1/messages` uses `https://gateway.example/v1/models` for discovery. Built-in Anthropic-compatible presets can still query the vendor's primary endpoint. Model discovery and inference follow redirects only within the same scheme, host and port. Configure the final URL if a gateway redirects to a different origin.

Settings updates lock the file beside the resolved target (normally `~/.baiji/config.json.lock`) and atomically replace the JSON file. If a concurrent save is in progress, retry the command. If another client changed the global vendor, endpoint, URL, protocol, model or key since startup, restart the stale terminal before switching models. `/thinking` edits only its own field. External editors that ignore the lock can still race a save.

### Permissions and trust

Use `/permissions` to see active grants and global policy, `/permissions history` for recent approval decisions and `/permissions revoke <id>` or `/permissions revoke all` to revoke temporary grants. Use ←/→ to switch pages and **r** to refresh. The panel and its last 100 decisions stay in memory. Revocation affects future checks.

In a tool approval, **y** allows once and **a** allows that tool for this run. Press **p** for task scopes. Choose **t** for this tool, **d** for this file tool in the exact resolved parent directory, or **c** for a supported foreground command family. Review the scope and confirm with **y**. Task grants cover automatic continuations only within the same task. Resuming, verification and automatic repair do not inherit them. Irreversible commands still require an individual decision. See the [Chinese permissions guide](docs/permissions-and-trust.md).

### MCP Tools

Place an `mcporter.json` in the project root. It uses the `mcpServers` format with `command`, `args` and `env`. **Review the commands and the programs they refer to before trusting a project.** MCP starts local processes during setup, before any tool approval dialog.

Run `baiji --trust-mcp` from that directory to approve the current file. The command records a SHA-256 fingerprint under `~/.baiji/mcp-trust/` and exits without starting servers. It needs no model key. A different project directory or any change to the file requires fresh approval. The fingerprint covers the configuration bytes only. It does not track changes to executables or environment variables.

Use `/permissions mcp` to review the configuration fingerprint, trust source and service status. The TUI actions `/permissions trust` and `/permissions untrust` require confirmation. Use `/permissions disable <server>` to stop a service in this instance and `/permissions enable <server>` to allow a lazy restart. New or changed services require startup discovery. The standalone `baiji --untrust-mcp` revokes trust for the current directory even if the configuration is missing or invalid. It does not interrupt active calls in other processes.

Project configurations must be regular files up to 4 MiB. Untrusted configurations are skipped, including with `--yes`. Starting with `--plan` skips MCP for that process. In normal mode, trusted servers run in the project directory over stdio, serve repeated tool calls and restart lazily after a crash. Models see names like `mcp__<server>__<tool>`.

### Desktop pet integration (baiji serve)

`baiji serve` is a resident mode meant to be spawned by a desktop app (the desktop pet). One process serves many runs: it reads commands from stdin and writes responses and events to stdout, one JSON object per line. stdout carries protocol messages only; logs go to `~/.baiji/logs/`, fatal errors to stderr. When stdin closes, all runs are cancelled and the process exits after a short grace period (1.5 s at most); runs that are still stuck after the grace period are abandoned without a terminal event.

The [desktop integration guide](docs/desktop-integration.md) covers Pet's session controls and recovery. Send `{"id":1,"method":"status","params":{"protocolVersion":2}}` to check capabilities. A supporting server returns `protocolVersion`, `capabilities` and `favoriteModels`. Leave the version out for the original protocol below.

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

Protocol 2 clients include `protocolVersion: 2` in each run request. Text runs can specify a one-run `model`. Use `session/list` and `session/get` with the original project directory, `run/pause` to request a checkpoint, and `run/resume` or `run/verify` with the saved session ID and a fresh run ID. Resume and verification accept no prompt or images. Wait for the terminal `paused` event before resuming. `progress` and `verification` provide structured updates. A completed answer can still have a failed check. Pet reports that failure separately. Recovery never automatically resends the previous prompt.

`run/cancel` also works during image loading, model discovery and MCP setup. If cancellation wins during preparation, a valid start receives its `sessionId` followed by a single `cancelled` event. A new session contains only its metadata. An existing session keeps its history. Neither records the cancelled prompt. File reads check for cancellation between chunks.

**Images** (`run/start`'s `images`) is an array of `{path, mimeType}`: `path` is an existing absolute file and `mimeType` is one of `image/png`, `image/jpeg`, `image/gif` or `image/webp`; at most 8 images per question, each file at most 20 MB and all of them together at most 40 MB (by file size). baiji reads the files when `run/start` arrives, before the run is assembled, so a file that is gone, unreadable, of another type or too large (the message names the file), more than 8 images, or a total over 40 MB is answered with `-32602`; no session is created and no `run/event` is sent. A run with images uses `vision_model` (see Configuration) and fails with `-32000` when there is none. Pictures are sent to the model with that one question only and are never written to the session file: one placeholder line per image, `[图片：<file name>]`, is appended to the prompt, and that text is what the session keeps. A follow-up question therefore sees the placeholders and the model's earlier answer, not the pictures, and is answered by `model` again.

**`approval/request`** goes the other way (baiji → client, a request with its own `id`): `params` is `{runId, tool, summary, reason?, fileChange?}`. Answer with `{"id": <same id>, "result": {"decision": "allow" | "allow_all" | "deny"}}`; any other answer, including an `error` response, counts as a denial. When the run is cancelled, its pending requests are abandoned and a late answer is ignored.

For interactive file approvals, `fileChange` contains `kind` (`create`, `overwrite` or `edit`), `beforeBytes` (null for a new file), `afterBytes` and `replacements` (null for writes). The local before/after snapshot stays out of this payload. Existing clients can continue using `summary` and the same approval replies.

**Baseline `run/event`** notifications carry `{runId, event}`, where `event.type` is one of eight types: `turn_started`, `text_delta` (`text`), `text_reset` (the streamed text so far is discarded), `tool_started` (`callId`, `name`, `summary`), `tool_finished` (`callId`, `name`, `ok`, `summary`), `completed` (`answer`), `failed` (`error`) and `cancelled`. Every run ends with exactly one of `completed` / `failed` / `cancelled`, and that is its last line; the `run/start` response always comes before the run's first event. A run that cannot be prepared ends with an error response instead and sends no events. The one exception is a run abandoned at shutdown (see above), which gets no terminal event.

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

During active runs, task controls remain responsive. Commands that require exclusive session access, including switching specifications or expert mode, report that the session is busy.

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

Press **F7** or open [`/subagents`](docs/subagents.md) to inspect running tasks without interrupting the parent. Use 1–3 to switch between tasks, roles and results. Select a task and press Enter for its output, `x` to cancel just that task or `t` to retry a failed task after the parent finishes. Cancellation and retry require confirmation. A retry runs through the normal approval and hook pipeline. Its result stays in the panel and does not rewrite the parent conversation.

```text
/subagents jobs
/subagents show 3
/subagents summary
/subagents model reviewer code-model
/subagents limit 2
```

Session model overrides and the optional concurrency limit reset when you switch sessions. Use `inherit` to clear a model override or `auto` to clear the limit. An explicit global subagent route takes priority. JSON results include a separate `subagents` report when tasks ran. It contains status, timing, model and usage metadata. Prompts and answers are excluded from that report.

The [scheduler](crates/baiji-agent/src/runtime/scheduler.rs) runs adjacent independent calls concurrently, with a default limit of eight per runtime. A sequential tool or a call requiring confirmation waits for the preceding group to finish. The next group waits for that call. For example, two reads before an edit may overlap, and two reads after it can start only when the edit finishes. Results always follow the model's call order. Set `AgentRuntime::with_parallel_limit(1)` for serial execution.

An `AgentService` shares four subagent slots across its sessions by default. When slots are busy, a pending `task` can wait without occupying a worker in the same independent group. Cancellation or a new steering instruction wakes waiting tasks. Calls skipped before starting still have a matching result in history. Steering lets work already in progress finish.

The application builds subagents with `SubagentTool::from_runtime`. They inherit retry settings, the per-runtime tool concurrency limit and storage for elided results. Each subagent has its own history, read-only tool subset and turn budget. A role can select a different model. Concurrent requests for the same role model share provider initialization. Each parent model keeps at most 16 role providers and clears its cache on a model switch.

Direct external commands such as `/codex` use the registered tool in the active workspace. They pass through plan restrictions, tool hooks, confirmation and cancellation. A running task keeps its cancellation token if another command arrives. The tool output stays out of the model conversation. Embedded clients must register the tool before the TUI can offer its command.

### Streaming and retry behavior

Anthropic Messages, OpenAI Chat Completions and Responses share the [SSE reader](crates/baiji-ai/src/sse.rs). It accepts split UTF-8 characters, multiline data and a complete final frame without a trailing blank line. The buffer limit is 16 MiB per event. A clean EOF still flushes complete calls for gateways that omit the final marker. A transport error or a partial JSON frame at EOF discards the pending batch and can trigger a retry. A malformed complete frame ends the request.

The runtime joins tool arguments by call ID and preserves call order. Unknown IDs, duplicate starts and ambiguous fragments fail before scheduling. Responses can also supply complete arguments in a final event. If the model reaches its output limit after a tool header without arguments, the tool receives an error result and does not run.

Retries use the existing `retry` settings. The TUI and desktop stream reset the failed attempt and replay any confirmed prefix of a continued answer. Plain headless stdout is append-only and its reset notice goes to stderr. Use `--stream-json` for explicit reset events and a single final answer.

### CLI automation

```bash
baiji -e "Explain the test setup" --plan --json
baiji -e "Inspect the project" --plan --stream-json --output result.json
baiji -e "Summarize the project" --plan --model gpt-6.3-astra --output answer.txt
```

Choose a model supported by the configured vendor. The override applies only to this invocation. With `--json`, stdout contains one result object. With `--stream-json`, each line is an event. The last and only `result` is authoritative across retries, continuations and repairs. Use `text_reset` to discard provisional output. Check both `exit_code` and the process status. A missing result indicates an incomplete stream.

Results include task and session IDs, the final answer, status, error codes, token usage, elapsed time, tool outcomes, tracked changes and verification reports. Each process invocation gets a fresh task ID. Reuse the session ID with `--session`. Structured mode enables the built-in change journal and its UTF-8 file size checks. Raw tool arguments, tool output, reasoning blocks and provider error bodies are omitted.

`--output` requires a new file in an existing directory and never overwrites a destination. In plain mode it saves the final answer instead of printing provisional text. In either JSON mode the file receives just the final result, while stdout retains the requested format. See the [JSON Schema](docs/cli-output.schema.json), [Chinese CLI guide](docs/cli-automation.md) and [end-to-end tests](scripts/verify_automation.py).

### Staged delivery

Use [staged designs](docs/staged-delivery.md) for work with explicit prerequisites and distinct output files. Start with `/spec stages <feature>` or `--design --stages`. Check the proposed order and file ownership before approval. During implementation, Baiji reviews prepared changes locally and rechecks file contents at handoff. Use `baiji eval feature=result.json --require-delivery` to require completed stages, approved test cases and an additional successful project check.

### From requirements to verified changes

Use [structured designs](docs/autonomous-delivery.md) for changes that span modules. Start with `/spec design <feature>`, inspect the draft with `/spec show` and check requirement coverage with `/spec check`. Approve the design with `/spec approve` after reviewing the complete file. Existing plain Markdown specifications remain supported.

[Model reliability](docs/model-reliability.md) covers model wait times, stalled responses and resuming incomplete drafts. In global `policy`, `model_idle_timeout_secs` limits silent gaps and `model_response_timeout_secs` limits total model waiting per attempt. Both default to zero, leaving provider limits in place. Set `draft_thinking` to override the thinking level only for structured design work. Use `/progress` to see the current stream phase and `usage.model_timing` for completed CLI requests.

For CLI workflows, `--design` drafts a specification in a new session. If the draft has open questions, inspect them with `baiji spec check <slug>`. Use `baiji --session <id> --clarify -e "<reply>"` or `/spec answer <reply>` to revise the draft. Review and approve it separately. `baiji spec check <slug> --json` returns a digest for `--session <id> --approve-spec <digest> -e <instructions>`. A preconfigured `spec_runner` receives only the approved input array via stdin. The verifier compares the separate expected values against its stdout.

### Engineering tasks and regression checks

Use [engineering evaluations](docs/field-evaluation.md) to split open work, identify downstream Rust packages and compare historical runs. In the TUI, `/todo split 3 Review the contract | Update consumers` inserts two child tasks while keeping the original integration step. On a verification failure the repair prompt can point to a workspace source location.

```bash
baiji --verify-plan --changed crates/baiji-context/src/budget.rs --json
baiji eval capacity=before.json --json > baseline.json
baiji eval capacity=after.json --baseline baseline.json --fail-on-regression
```

The regression gate returns 4 for a quality decline or mismatched evidence. Add `--max-token-growth 15` or `--max-time-growth 25` to check percentage increases against the most recent baseline.

### Coding quality

[Decision and repair guidance](docs/adaptive-execution.md) covers clarification, adding prerequisites to a running plan, selecting a different repair strategy and checking changed paths against project rules. Enable `require_rule_coverage` in `.baiji/verify.json` to stop before checks when a tracked file has no matching rule. `baiji eval --min-runs N` checks repeated behavioral outcomes in local result files.

[Coding across modules](docs/coding-core.md) covers opt-in adaptive reasoning, multi-entry task selection and API migration checks. With `policy.adaptive_thinking` enabled, the current `thinking` level caps reasoning. An unset level still leaves the provider in control. Use `baiji index task "preview submit" --json` to see candidate code and tests. Save `baiji index migration 'domain/window.py#accepts' within_slot --json` before a rename. Repeat the query with `--baseline before.json` to check the same caller identities after editing.

Use [revision-bound edits](docs/coding-efficiency.md) for long or repeated blocks. `read` with `mode=versioned` gives the model a whole-file revision. An `edit` with `line_range` requires that revision. The terminal `/progress` view and CLI `usage.coding` show read and edit counts. The optional `--require-first-pass` gate requires a verified behavior change with a nonempty diff, no failed edits and no verification repairs in the measured invocation.

Use [behavioral checks and evaluation](docs/coding-quality.md) to compare saved CLI runs for the same tasks. `baiji eval` reads local JSON results or complete JSONL streams. It never replays model calls or shell commands.

```bash
baiji eval capacity=run-a.json capacity=run-b.json --json
baiji eval capacity=run-a.json capacity=run-b.json --require-behavior
baiji eval capacity=run-a.json --require-first-pass
baiji eval capacity=run-a.json capacity=run-b.json --min-runs 2
```

Project verification commands may use `{"command":"python3 -B cases.py","expect_json":{"ok":true}}` to check the complete stdout of a successful command. For independent reviews, supply the same `review_id` on multiple `task` calls in one turn. F7 shows disagreements and missing evidence. The optional behavior gate requires matching cases and plans, passing assertions, and no outstanding review flags.

### Usage, estimates and budgets

Press **F9** or run [`/usage`](docs/usage.md) to inspect this month's project usage. Switch between sessions, projects, vendors, models, UTC dates, sources and budgets. Use `c` for the current session, `p` for project scope and F5 to refresh.

```bash
baiji usage model --period week
baiji usage project --json
baiji usage date --from 2026-12-01 --to 2026-12-15
baiji usage budget --json
```

The local ledger records new usage metadata under `~/.baiji/usage/`. Set `BAIJI_USAGE=off` to pause recording. Use `/settings usage` to enter global prices per million tokens and daily or monthly budgets, then restart. Prices are empty by default. Missing rates stay unpriced, cache tokens are counted once and previous estimates retain their original rates. Budget warnings are advisory. Structured CLI output keeps main-task `usage` and adds `accounting` for the combined totals.

### Tracing a run

Set `BAIJI_TELEMETRY=file` or `BAIJI_TELEMETRY=jsonl` to enable local traces. Each prepared runtime creates a unique file under `~/.baiji/traces/`. A terminal session can contain several runs. Group records by file and `trace_id`, pair `span_start` and `span_end` by `span_id`, and use `parent_span_id` to follow nested work. The default backend records nothing.

- `harness.run` includes session persistence and records the number of messages before and after a successful or interrupted run.
- `agent.run` and `agent.turn` identify the model, protocol, turn budget and tool counts. `agent.tool` reports execution status, duration and compression savings. Child agents share the trace of the calling tool.
- `model.request` covers one attempt. It reports time to first text in milliseconds, token usage when available, HTTP status when present on failure, and retryability. A `model.retry` event records the reason, delay and whether streamed output was reset.
- The built-in instrumentation stores error categories such as `authentication`, `rate_limit`, `transport`, `turn_limit` and `storage`. It excludes prompts, tool arguments, response bodies and raw error details. It still includes model and tool names. Custom telemetry producers are responsible for their own attributes.

The file writer accepts up to 2,048 queued records. Under sustained overload, it drops excess records and reports their count in `telemetry.dropped` at flush or orderly shutdown. The last handle waits up to 250 ms for the queue to drain. Library users can call `JsonlTelemetry::try_flush` to wait explicitly and check for write errors. Traces are best-effort and separate from the session log.

### Inspect Git in the TUI

Use the system Git executable from Baiji's local views. These commands stay out of the conversation and prompt history.

| Command | Result |
|---|---|
| `/git` | Branch, upstream, staged, unstaged, untracked and conflicted paths. File-level labels distinguish changes already present on opening the workspace, tracked Baiji writes and later edits. |
| `/git diff [path]`, `/git staged [path]` | Compare working files to the index or the index to HEAD. Use ←/→ to switch unfiltered views and **r** to refresh. |
| `/history [path]`, `/history show <id>` | List up to 30 recent commits or inspect a local commit patch. |
| `/blame src/main.rs#L10-30` | Inspect line attribution for a file or range. |
| `/branch`, `/branch create <name>`, `/branch switch <name>` | List local branches, create one at HEAD without switching, or switch to an existing local branch. |

Branch changes require an idle task, a repository-root workspace, plan mode off and an explicit **y** after review. Switching requires a clean index and worktree, including untracked files. Baiji rechecks the branch and commit before applying. It does not force a switch, stash files, fetch or push. Reopen the application to load project instructions and settings from the new branch.

Use `@git:diff`, `@git:staged` or `@git:last` to attach a bounded patch to a prompt. For example, `baiji -e 'Inspect @git:staged' --preview-refs` shows the local snapshot. Check for secrets and omitted files before sharing. Git patches omit untracked content, protected paths, symlinks and submodules. Git runs with an isolated environment. Repositories with locally configured external filter drivers are unsupported. See the [Chinese Git guide](docs/git-integration.md).

### Review code and draft commits

In the TUI, use `/review` for tracked changes relative to HEAD, `/review diff` for unstaged edits, `/review staged` for the index, or `/review <commit>` for a local commit. Use ←/→ and Space to select files, then **y** to send the selected patches to the current model. Findings cite validated added or deleted lines, with severity, impact and a suggested fix. The request has no tools or conversation history. It can incur provider charges.

Use `/commit` for a bilingual Conventional Commits draft or `/commit split` for file groups by feature. Append `en` or `zh` to choose the preferred language. Review each group with **d**, switch languages with **l**, or edit the title and body with **e**. Enter saves a draft locally in memory. Without staged changes, working-tree drafts are suggestions only.

For an eligible staged group, press **c** to review the exact local commit, then **y** to authorize only that group. Baiji builds a temporary index from the selected staged blobs and checks the branch, parent, identity and index before publishing. Other staged files and subsequent working edits remain intact. Native commits are unsigned, require a repository-local identity and do not run hooks. Use your normal Git workflow for signed or hook-dependent commits. No push or rebase is performed. Recognized Git mutations via the Bash tool require separate interactive approvals even under `--yes`. See the [Chinese review and commit guide](docs/review-and-commit.md).

### Project knowledge and code index

Use [`/index`](docs/code-index.md) to explore module dependencies, declarations and possible call paths. Press **F6** on a draft to select relevant code. Review the suggested files and lines, then press Enter to inspect the actual snippets before confirming with **y**.

```bash
baiji index build
baiji index overview --json
baiji index related prepare_cancellable
baiji index flow prepare_cancellable
baiji index impact 'crates/baiji-harness/src/todo.rs#TodoStore'
baiji index impact --json
baiji index build in:crates/baiji-agent in:crates/baiji-app
baiji index impact in:crates/baiji-agent in:crates/baiji-app crates/baiji-agent/src/subagent.rs --json
baiji -e "Inspect prepare_cancellable" --auto-refs --preview-refs
```

The offline index supports Rust, Java, Python, JavaScript, TypeScript and Go. Building opts into a private snapshot under `~/.baiji/index/`. Subsequent queries check visible files and reuse unchanged parse results. Snapshots omit source bodies and task prompts. Optional `.baiji/flows.json` maps domain names to indexed entry points. Relations are static candidates and may miss dynamic dispatch. One-shot CLI requests attach suggested code only with `--auto-refs`.

### Skills and extensions

Open [`/skills`](docs/skills-and-extensions.md) in an idle session. Use Tab or 1–5 to browse skills, recent calls, registered plugins, MCP tools and diagnostics. Press Space to toggle a skill for this session, `/` to filter and `r` to rescan. After saving persistent changes in `/settings skills`, run `/skills reload`. Reloading preserves temporary disables. A configured disable takes precedence over a session toggle.

Place a `SKILL.md` file under `~/.baiji/skills/<folder>/` or `.baiji/skills/<folder>/`. Project entries override user entries with the same name. Active skill names and descriptions appear in the system prompt. The model may load instructions and supporting files through `skill`. Review project-provided skills before use.

```bash
baiji skills list --json
baiji skills show review-checklist
baiji skills doctor --json
```

These commands inspect local metadata without model credentials or server startup. MCP browsing in the TUI uses the tool list collected during registration. Review trust separately in `/permissions mcp`.

### Language servers

Use [`/lsp`](docs/lsp.md) to inspect Rust, Java, TypeScript and Python servers. Select a server and press Enter to start it, `r` to restart or `s` to stop. Query a symbol with `/lsp definition src/main.rs:12:8`. Select a location and press Enter for the source. Use `references`, `type`, `hover`, `signature` or `diagnostics` for related questions. Lines and Unicode character columns start at 1.

```bash
baiji lsp status --json
baiji lsp hover src/main.rs:12:8
baiji lsp diagnostics src/main.rs --json
```

Status is passive. Each CLI query launches a local server and closes it afterwards. No model credentials are required. Servers can execute project code. Use them only in trusted workspaces. A TUI confirmation authorizes that language for this process. To opt into automatic starts for a workspace, add its exact absolute root to `lsp.trusted_projects` in `~/.baiji/config.json`. Project configuration cannot grant trust. After an authorized `write` or `edit`, the agent receives a bounded diagnostic summary. Set `lsp.auto_diagnostics` to `false` to skip automatic checks, or `BAIJI_LSP=off` to disable the integration.

### Reference files and directories

In chat, type `Review @src/main.rs and @src/`. Start a reference at the beginning of the prompt or after a space. Use double quotes for paths containing spaces, as in `@"design notes.md"`. Use `@src/main.rs#L10-100` or `@"design notes.md"#L3` for inclusive, one-based line ranges. Press **Tab** to fuzzy-find files across directories. Bare `@` + Tab includes recent files. Move with **↑** or **↓**, mark one or more entries with **Space** and press **Tab** to insert. Add a directory name ending in `/` to keep browsing.

Press **Enter** to inspect the snapshot. Check the paths, contents, truncation markers and token estimate. Scroll with **PgUp/PgDn**. Press **y** to send the reviewed snapshot or **Esc** to return to the draft. Changes made on disk after preview do not change that snapshot. To pick up an edit, cancel and reopen the preview. This also works with prompts for `/plan`, `/goal` and `/spec`. Wait for an active run to end before sending another attachment.

In the preview, select with **←/→**, press **p** to toggle a pin, **d** to drop an attachment for this request or **x** to exclude the path. **c** toggles the token breakdown. Dropping an attachment leaves the original prompt and its path intact. Exclusions filter attachments and directory listings. Tools still follow their own access policy.

Use `/context` for the system prompt, project instructions, tool schemas, chat, results, attachments, remaining input budget and compaction estimates. During an active run only a limited snapshot is available. Manage paths with `/context pin @src/main.rs#L10-20`, `/context unpin @src/main.rs#L10-20`, `/context exclude @fixtures/` and `/context include @fixtures/`. Pins, exclusions and recents are in memory for this session only. See the [Chinese context guide](docs/context-management.md).

```bash
# Inspect the JSON locally without an API key, session or model request
baiji -e 'Review @src/main.rs and @"design notes.md"' --preview-refs

# Attach the current files to this request
baiji -e 'Review @src/main.rs and @src/' --refs --plan
```

Each CLI invocation reads the current files independently. Plain `-e` and the desktop protocol treat at signs as literal text. In chat, use inline code or double the at sign (`@@name`) to skip expansion. Email addresses and backtick-fenced examples are also skipped.

- Use project-relative paths. Absolute paths, parent traversal, symlinks, binary data and common credential filenames such as `.env` and `*.pem` are rejected. Additional tool roots do not extend the attachment scope.
- Directory references include up to 100 immediate names. They never include file contents. Completion and directory listings respect ignore rules and omit hidden files and common build directories. An explicitly named file may be ignored by Git.
- A request supports up to eight distinct path and range combinations. A range can skip at most 4 MiB before its first line. Each UTF-8 excerpt or listing is limited to 16 KiB, with 32 KiB of content in total and a 64 KiB encoded limit. Oversized excerpts are marked as truncated. If any path fails or no space remains for a later item, the request stops before sending.
- The model sees the snapshot through tool calls and retries within the same run. The session stores the original prompt with its paths. Subsequent manual prompts refresh pins and require another preview. Automatic follow-ups and resumed sessions do not inherit attachments. Review the preview for sensitive text. The provider receives what you send, and an assistant reply or tool call can repeat parts of it in saved history.

### Find and manage sessions

Use `baiji --continue` to reopen the most recently modified conversation in the current project. Empty sessions, archived sessions and old logs without a project identifier are skipped. Renaming or pinning does not change this order. Use `baiji --session <id>` to open a specific session, including an archived one. Either option works with `-e`. If no eligible conversation exists, Baiji exits without creating one.

```bash
baiji --sessions --search "retry limit" --json
baiji --sessions --favorites
baiji --sessions --archived
id="sess_REPLACE_ME"  # Set this to the ID shown by baiji --sessions
baiji session rename "$id" "Review retry policy"
baiji session favorite "$id"
baiji session pin "$id"
baiji session summary "$id" --json
baiji session export "$id" review.md
baiji session archive "$id"
baiji session unarchive "$id"
```

Listing and management commands run locally without an API key. Substitute an ID from `--sessions`. Combine filters to narrow the list. `--archived` shows only archived sessions. Use `unfavorite` and `unpin` to reverse the corresponding actions.

In chat, press `Ctrl+O` or type `/resume [text]`. The picker marks the active session with `▸` and shows pinned branches first without changing their stored parents.

| Keys | Action |
|---|---|
| `↑` / `↓`, `Enter` | Select and open a conversation |
| `/`, then `Enter` | Apply a search. Use `Ctrl+U` then `Enter` in the search field to clear it |
| `a`, `F`, `v` | Toggle project scope, favorites only, or archived view |
| `r`, `f`, `p` | Rename, toggle favorite, or pin/unpin |
| `x` | Archive or restore the selected conversation |
| `s`, `e` | Show a local summary or export to a new file |
| `b`, `Esc` | Fork the active conversation or cancel the current operation |

Search matches a case-insensitive substring in IDs, titles, project keys and original conversation text. Other projects match by metadata only. A summary shows the first question, latest reply and counts for questions, tools and tasks. Search and export read user and assistant text even from before compaction. They exclude system messages, reasoning, tool calls and tool results. Review the text for sensitive information before sharing. Choose a new `.md` or `.json` path outside the session store. Neither format is a restorable backup.

### Recover an unfinished task

Open a saved session with `baiji --continue`, `baiji --session <id>` or the TUI session picker. Baiji shows the task summary before any task execution. Use `/session` to see it again. Review the saved goal, spec phase, task counts, next open item, notes and last verification result. Use `/todos` for the full list. When the session has an implementation spec, progress counts only its associated task IDs.

| Action | Effect |
|---|---|
| `baiji --continue` | Open the latest eligible session in this workspace |
| `/continue` | Explicitly start another run on unfinished work in the open session |
| `baiji --session <id> -e /continue` | Explicitly continue one saved task from a script |
| `baiji session summary <id> --json` | Inspect the last saved state offline. The optional `task` object includes progress, reason codes and verification counts |
| `/verify scope`, `/verify affected` | Preview or run checks for tracked changes in this task |
| `/verify history`, `/verify compare` | Review the last 12 summaries or compare the latest two |
| `/verify budget` | Show the global attempt and turn limits for automatic repairs |
| `/verify last` | View the last report, or its saved summary after a restart |

Opening a session alone does not replay old tool calls, grant permissions, run verification or start automatic follow-ups. A normal question leaves the recovered workflow paused. A declined tool, an interrupted run or an exhausted turn budget stops automatic continuation. Inspect possible side effects before using `/continue`. The next run starts with fresh approvals and uses the current tool policy. A completed task with no outstanding work cannot be continued. Start a new task with a new prompt.

A draft still needs `/spec show` and explicit `/spec approve`. Keep the project's `.baiji/specs/` files with the project. For an approved specification Baiji checks its content against the approval digest and validates its associated task IDs. A missing, replaced or edited file can block continuation. Restore the reviewed contents or inspect and approve the new version. An unchanged approval remains idempotent.

An unfinished run marker is shown as interrupted on replay. The task record contains workflow settings and an aggregate verification result. It excludes temporary grants, undo snapshots, raw check commands and diagnostics. As before, prompts, goals, spec descriptions, notes and tool messages can contain sensitive text. Keep session logs private. Older sessions retain their existing history and todos. Missing workflow data cannot be inferred from old conversations.

### Task lifecycle and intervention

See the [resource and recovery results](docs/product-polish.md) for the 6,000-turn terminal workload, retry controls and task handoff checks. The next todo keeps its original ID. A no-op file write no longer counts as progress in a tracked chain.

The TUI shows retry timing and reasons in the status bar. Esc cancels a pending retry. If the final stream fails, a bounded local preview is separate from the saved conversation. For a session changed by another client, use `/resume <id>` and select the saved session before continuing.


- Use `/progress` to inspect the current state, next todo, blockers, turn limits and main-model token usage during a run. An estimate is marked with `~`. In a confirmation dialog type a slash command and press Enter. The letters inside that command do not grant permission.
- `/pause` cancels foreground work and saves a checkpoint after the running request releases the session. `/continue` starts fresh from that checkpoint. If you paused verification, the TUI restarts the full check plan with fresh approval decisions. `/stop` ends the task and prevents continuing it. Neither command reverses completed changes. Pending unsent steering returns to the draft. Background jobs have separate controls.
- Use `/todo add <text>`, `/todo edit <id> <text>`, `/todo next <id>`, `/todo done <id>` or `/todo remove <id>`. Valid edits during a run pause it first. `/goal edit <objective>` saves a revised goal for review. A new `/goal <objective>` during generation also pauses before applying the change.
- Global `policy.max_task_tokens` defaults to 0 (unlimited). A manual request or explicit continuation gets a fresh budget, shared with automatic follow-ups and verification repairs. Usage reports cover completed main-model calls, with a text estimate when unavailable. In-flight requests, provider-specific overhead, subagents and billing can differ.
- `policy.repeated_tool_limit` defaults to 3 identical batches including results. `policy.no_progress_limit` defaults to 4 successive previously seen or failed tool batches, or 4 automatic follow-ups without observed todo advancement or successful built-in writes. The two guards can be disabled individually with 0. Projects cannot override these three settings. Inspect the blocker before continuing.

See the [Chinese task control guide](docs/task-lifecycle.md) for state transitions and examples.

### Session storage and context

Baiji derives the initial title from the first prompt. It saves custom titles, favorites, pins and archive status in `~/.baiji/sessions/<id>.meta.json` alongside the original append-only log. Include both files in backups. Archiving hides a conversation from default lists and general `recall` searches. It keeps the log and does not close an active conversation.

Sessions with a project identifier can only resume in the original working directory. In the TUI, press `Ctrl+O`, then `a` to show all projects. Selecting another project's session opens a read-only preview. Press `Esc` or `q` to return to your draft. Older sessions without a project identifier can still resume in the current workspace.

Open [`/memory`](docs/project-memory.md) to search, categorize, edit and pin project notes. Use `/memory add decision` to record a decision. In the editor, Tab changes category, Ctrl+P toggles pinning and Ctrl+L makes a note local only. Review the expiry and press `y` to save. In the list, use `t` to renew a note, `m` to review duplicates and `x` to review expired unpinned entries for removal.

Project memory lives in `~/.baiji/memory/` as plain-text JSONL. Up to 20 valid shared notes enter the system prompt, pinned first. Local-only and expired notes stay out of the prompt, model-facing memory tool and exports. Use `/memory import notes.json` or `/memory export backup.jsonl` for reviewed transfers inside the workspace. Writers use a per-project lock and check the reviewed snapshot before atomic replacement. Invalid records and concurrent changes block updates.

The TUI, headless CLI and desktop client coordinate access to each session with a nonblocking file lock. Busy sessions reject competing writers. If another client has appended records since a session was loaded, reopen it with `/resume` or `--session` before sending another message. The check uses the length of the append-only log. It assumes all writers honor the lock and the filesystem supports it. On Windows the lock uses a separate `.lock` file beside the session.

After each tool batch, the assistant call, matching results and any changed todo snapshot are appended as ordinary JSONL records and synced together. Resuming restores the last saved tasks. Baiji never runs a command as part of loading a session. It matches calls and results by ID within each batch. Valid pairs stay in the model context even if a different call in the same batch has missing or ambiguous results. Those calls get an interruption notice. The original log stays intact. Check for side effects before repeating an interrupted action.

If an append or sync fails, Baiji compares the bytes written since the start of the batch with the expected records. It retries only the missing suffix or just the sync when all bytes match. A mismatch or a second failure stops the run. Reopen the session to load the records that reached disk before continuing.

Progress now flows through `EventSink` and `SessionManager::run_streaming`. The TUI queues up to 64 input and agent events and renders bursts of up to 32 events together. The desktop output writer allows up to 128 pending text deltas across runs. Approval requests, control replies and terminal events share the same FIFO and do not consume text slots. Cancellation can stop a blocked delta. At EOF the 1.5 second shutdown grace period also covers draining the writer.

Switching sessions restores the selected workflow and resets token estimates. Forks copy the current todo list and start with independent workflow and verification state. Compaction keeps at least the current turn, even if `keep_recent_turns` is set to zero.

[Compaction](crates/baiji-harness/src/compaction.rs) skips prefixes containing only previously generated summaries. Both summary modes keep file lists from recorded tool calls. For long summaries, Baiji retains the beginning and the latest progress and marks the omitted middle. Original messages remain available through `recall`.

The summary targets a quarter of the configured compaction budget, limited by the space left after the intact turns and clamped to 256–4,096 estimated tokens. The optional model receives up to 8,192 estimated transcript tokens and a request for at most 1,024 output tokens. A very small budget or a large current turn can still exceed the compaction threshold. Token reports cover the corresponding assistant response. Tool results and later replies without usage reports are estimated separately.

`/model` uses the same routing rules as startup. It preserves `base_url`, `protocol`, explicit compaction budgets and disabled compaction. A model switch also refreshes the provider used by new subagent tasks. When using a custom gateway, change `vendor` and `base_url` together in the global config before restarting to switch vendors.

---

The CLI and TUI use the same indexed session tree. Missing parents appear as roots. Cycles are broken in the display index only, leaving the underlying JSONL unchanged. Spec filenames preserve Unicode letters and digits. Approving a spec twice leaves task progress and the session log unchanged.

### Reading history and large outputs

`recall` with `scope: "current"` opens the active session directly, even if it falls outside the 300 most recently modified logs. The application limits model searches and direct session reads to the active project. Project searches examine up to 300 recent candidates. Legacy untagged conversations remain accessible when explicitly selected as the current session. Search and range reads count raw messages before compaction. A summary, todo snapshot or incomplete trailing JSON line does not consume a message number. Each scan stops at the file size observed when it opened the log.

`read` and `expand` use one-based line numbers. Supply `offset` and `limit` for a small page. The file-size policy still applies to `read`. If `expand` is truncated, page through the original `ctx:` handle. Repeated expansions reuse that handle. If a cached read points to a missing or truncated backing file, Baiji reads the source again.

`jobs output` snapshots the log at its current size. It streams large snapshots to the context store when configured and keeps a bounded preview in memory. Running jobs can still grow their log files on disk. A background command appears in the job list only after startup succeeds. The last owner of the registry releases running jobs and their log files on normal shutdown.

### Personalize the terminal

Press **F10** or type [`/ui`](docs/tui-personalization.md) to choose a palette, override colors and change the layout, composer height or floating todos. `/keys` shows active bindings. Edit `/ui shortcuts` to remap common actions. Mouse capture is opt-in through `/ui mouse`. With capture enabled, click a message to fold it, right-click to read it or click inside the composer to move the cursor.

When filtering, use the arrow keys to select a result and Enter to keep the selection. Use `n` and `N` to move between matching rows. F5 refreshes the reader while keeping the current message and position when available.

Press **F2** to browse messages and tool output, **F3** to search the conversation or **Ctrl+R** to search the project's input history. In the reader, Space folds the selected group, Enter opens the full view and `j` returns to the message in chat. **F5** from the composer opens code blocks. Press `c` and confirm with `y` to copy. `/ui clipboard` selects a system helper, an explicit OSC 52 request or disabled mode. Tool previews are bounded and stay in memory.

### Terminal rendering

The [long-session checks](docs/product-polish.md) cover a 6,000-turn transcript, task recovery and the resident process. The TUI retains a row index and budgets about 8 MiB for styled history rows. It rebuilds evicted rows on demand and stops periodic redraws while idle.

The TUI indexes the cumulative display rows of completed messages. Redrawing an unchanged viewport uses a binary search to find the first visible entry and copies only visible rows. Tool results inserted out of order invalidate the affected suffix. A change of width, theme or language rebuilds the layout. The streaming Markdown and reasoning rows are reused until their contents or layout change. See the [local performance measurements](docs/performance.md).

### Review plans and file changes

[Large-project collaboration](docs/large-project-collaboration.md) groups affected files by module and distance. Use `task.focus` to divide read-only reviews. F7 shows shared files. Set global `policy.max_subagent_tokens` to bound child requests across a task chain. The parent can guard edits with a revision from `read` mode `versioned`. Verification rules can declare `name` and `depends_on` to run downstream checks in order.

[Impact analysis and recovery](docs/engineering-execution.md) trace callers and candidate tests from a declaration, file or the current Git changes. Press **i** on an index result. Use `/todo next <id>` to prioritize an open step and `/progress` to inspect the saved order. A failed file operation can leave a run blocked even when the model returns a final answer. Check `task.quality` and `task.next_action` in structured output.

[Coordinated coding](docs/intelligent-coding.md) lets the model register ordered steps and a final check in one `todo` call. Consecutive `edit` calls targeting different files in the same response share a preflight. Files retain individual approvals. Baiji checks all snapshots again before publishing the first edit. A later I/O failure can still leave earlier files changed. Inspect `/changes` before continuing.

- Start a read-only run with `/plan Update Src/APIClient.rs`. A response with a top-level `## Plan` or `## 计划` heading and numbered steps can be approved. Review it and submit `/plan approve` to begin implementation. Empty Enter does nothing. Esc dismisses approval, and `/plan off` exits without executing. Normal tool confirmations still apply.
- Use `/spec <description>` outside plan mode. Review the draft before running `/spec approve`. Unchecked tasks merge into the existing list by trimmed, case-sensitive text. Existing IDs, progress and notes survive, and completed tasks stay complete. If all matching tasks are done, implementation does not start. Auto-continue waits for approval and only follows the approved spec's tasks until you leave spec mode.
- For interactive `write` and `edit` approvals the TUI shows creation, overwrite or edit, file sizes, changed line numbers and the final result of all replacements. Use the arrow keys, Page Up, Page Down, Home and End to review long changes. A new file and an existing empty file have distinct labels. Session replay can show proposed content only when the original file snapshot is unavailable.
- File previews require regular UTF-8 text without NUL bytes, within the file tool's size limit (1 MiB by default) before and after the change. A changed path or file content invalidates the approval. Read the file again before retrying. If the prepared write fails, the next attempt needs fresh approval. Headless `--yes` and tools excluded from the confirmation list follow the configured non-interactive policy.

### Review and undo a task

In the TUI, use `/changes` to review successful built-in `write` and `edit` operations from the latest task that changed files. A task includes its automatic follow-ups. A read-only question leaves the previous review available. To keep a recovery point across several tasks, run `/checkpoint before-refactor` **before** asking Baiji to edit.

| Command | Scope |
|---|---|
| `/changes`, `/diff` | List affected files and show the selected file's numbered changes |
| `/changes history`, `/changes 8` | Browse retained operations or inspect a specific task |
| `/changes op 10`, `/diff op 10` | List line blocks for operation 10 or inspect its effect |
| `/undo task 8`, `/undo op 10`, `/undo hunk 10 2` | Preview a task, operation or individual line block |
| `/redo` | Preview replaying the most recently undone batch |
| `/diff src/main.rs` | Review just this file |
| `/undo` | Preview reversing the last successful edit or write in the task |
| `/undo src/main.rs` | Preview reversing the task's edits to this file |
| `/undo all` | Preview reversing all tracked edits in the task |
| `/checkpoint [name]` | Mark this point in the local edit history. Omit the name for an automatic ID |
| `/checkpoint list`, `/restore` | List available checkpoints |
| `/restore before-refactor` | Preview reversing tracked edits since the named checkpoint |

Use **↑/↓** to select a file and **PgUp/PgDn** to scroll. In the review panel, **u** opens an undo preview for just the selected file. For a reverse operation, check the file count and removals. **y** applies the entire preview. **n** or **Esc** cancels. Enter never confirms. Wait for the run to finish before reviewing. Plan mode allows inspection and blocks undo and restore.

Baiji keeps the content from immediately before each edit, including any uncommitted work. Restoring a newly created file removes that file and leaves its parent directories in place. Restoring an existing empty file keeps it empty. Baiji checks all targets before publishing, including the original paths, file metadata and exact bytes. If you edit between two Baiji writes, the review shows separate changes and blocks a combined undo. Changes made after the preview also block restoration. Resolve conflicts manually. Each replacement is atomic on its own. On a late error Baiji attempts to roll back already published files in reverse order. If a file changed again, inspect the reported conflicts. Multi-file restoration cannot guarantee atomicity across a crash.

**Scope and lifetime.** The checkpoints cover only the built-in file tools. Shell commands, MCP, external agents, other clients and Git operations are outside the journal. The TUI uses the same regular UTF-8 file and size checks for automatically approved edits. By default snapshots stay in memory. Use `/checkpoint persist on` and confirm to save **plaintext snapshots** after the earliest checkpoint in the global data directory. Reopening the same session in the same project reloads them. Check `/checkpoint storage`, set `/checkpoint limit 16` (1–64 MiB), drop a named mark with `/checkpoint drop <name>` or confirm `/checkpoint persist off` to remove this session’s stored file. Redo stays in memory and new tool writes clear it. See the [Chinese guide](docs/changes-and-verification.md). Undoing past a checkpoint invalidates it. The journal keeps at most 512 operations, 64 MiB of snapshot text and 64 checkpoints. Affected checkpoints expire when older edits leave the journal, and incomplete tasks cannot be restored in bulk.

### Verify a task

Enabled repairs receive a bounded diagnostic with the failure category, passed checks and whether the previous fix left the same failure. The CLI and TUI share this feedback. Repair limits and approval policies still apply.

After a task changes files through `write` or `edit`, the TUI waits for the last automatic follow-up, then selects checks for the affected languages. A normal read-only question does not start checks. Pending tasks, a draft specification, denied tools, cancellation or plan mode prevent a verification pass. You can inspect the plan and the latest result locally.

| TUI command | Action |
|---|---|
| `/verify plan` | Show the full project plan without running it |
| `/verify` | Check the full project manually, without starting a model run |
| `/verify last` | Show the last report in the current session |
| `/verify on`, `/verify off` | Change automatic verification for this TUI instance |

The current task's result is cleared when another prompt starts or the TUI applies an undo, redo, checkpoint restore or branch switch. `/verify last` and `/verify history` retain past checks. Rerun verification after external edits.

The headless CLI requires an explicit opt-in. Preview the plan before running code from a repository.

```bash
baiji --verify-plan
baiji -e "Fix the failing parser test" --verify
```

`--verify-plan` needs no credentials and runs no commands. `--verify` requires `-e` and is incompatible with `--plan`. With no tracked writes it checks the full project. In default text mode, answers stream to stdout and verification progress goes to stderr. An exit status of **0** means the selected checks passed, **1** means failure or timeout, **2** means blocked, **3** means no applicable checks and **130** means interrupted. Without `--verify`, the existing exit codes apply.

#### How checks are selected

| Project or nested module | Detected checks |
|---|---|
| Rust | Cargo formatting check, workspace check, Clippy with warnings denied, workspace tests |
| Node.js | Declared `format:check`, `typecheck`, `lint`, `build` and `test` scripts via npm, pnpm or Yarn |
| Python | Ruff formatting and lint checks when configured, then pytest |
| Java or Kotlin | Maven or Gradle tests, preferring the local wrapper |

In a mixed project, Rust-only changes select Rust checks, for example. Unrecognized file types expand the scope to all detected stacks. Documentation-only changes (`.md`, `.mdx`, `.rst`) have no inferred checks. The planner selects the nearest matching module. Common Maven reactor and Gradle layouts use root commands scoped to the module. Use a project plan for nonstandard layouts or dependencies that span modules.

To replace detection, create `.baiji/verify.json` before starting Baiji. The file accepts 1–12 single-line shell commands in total. Optional `rules` entries each have a `paths` array of relative path prefixes and a `commands` array. The top-level commands always run. The full plan includes every rule. An invalid file blocks verification. Reopen Baiji after changing the list.

```json
{
  "commands": [
    "cargo fmt --all -- --check",
    "cargo test --offline --locked -p baiji-app"
  ]
}
```

**Permissions.** Checks run sequentially through the foreground Bash tool and stop on the first failure. Normal risk controls, tool hooks, cancellation and `policy.bash_timeout_secs` apply. Built-in checks can use global trusted command rules. Project-defined commands require a fresh decision per step, even if the previous task received “allow all”. In the TUI press **y** to approve one check, **n** to decline or **Esc** to cancel. Headless `--yes` with `--verify` authorizes both the agent's tools and the project's check commands. Use it only in a trusted workspace. Build scripts and tests can run arbitrary code and change files.

**Reports and repairs.** A report shows check results, elapsed times and bounded failure diagnostics. Automatic reports include net line counts for tracked file changes. A changed check plan or conflicting edits during verification block a pass. The journal covers built-in file tools only. A passing report covers the listed checks.

The global `policy.verify_full_workspace` option defaults to false. Enable it to require the complete plan. `policy.verify_repair_turns` limits total repair turns across attempts. Its default of 0 uses the existing task budget. Detected environment failures skip model repair. Session history retains compact results, durations, failure categories and a plan fingerprint. It omits raw verification commands and logs.

The global `~/.baiji/config.json` policy defaults to `"auto_verify": true` and `"verify_repair_attempts": 0`. Setting the latter to 1 or 2 allows extra model requests after ordinary command failures. Baiji sends the failed command and up to 2 KiB of diagnostic text to the configured provider. This can include sensitive data. The repair prompt is recorded, and diagnostics are attached only for the repair run. The model can quote them in its reply. Repairs share the task's turn budget and change history. Rechecking starts from the first check. A repair cannot drop a previously required check. The limit is two attempts even for larger settings. A project cannot enable repairs. Manual TUI checks, timeouts, denials and interruptions never trigger repair calls.

### Find commands and ask a side question

Press **F1**, submit `/` or use `/help [text]` in the TUI. Search in English or Chinese. Use ←/→ to cycle categories, ↑/↓ to select and Enter or Tab to fill the composer. Selecting a result never runs it. Esc closes the panel. Registered external agents and prompt templates appear alongside built-ins. Built-in names take priority. Tab can also complete subcommands, todo IDs, checkpoint names, changed file paths and running background job IDs.

Ask `/btw How does this retry work?` during a main task. Baiji sends a separate request to the current model with up to eight recent visible user or assistant text entries (16 KiB total), including any visible answer in progress. Use `/btw --no-context <question>` to omit that context. File references stay literal. The question is limited to 8 KiB, with a 90-second deadline and up to 1,024 output tokens. Close with Esc or `q` to discard the panel and cancel a pending side request. If the main task asks for approval, return to it before deciding.

Side questions have no tools. Their input and answer stay out of local conversation and prompt history, steering, verification and the main task's usage counters. Provider billing and retention can still apply. This behavior is specific to the TUI. Use the [Chinese command guide](docs/commands-and-btw.md) for examples.

The CLI rejects unknown, repeated, missing or conflicting options with exit code 1 on stderr before setup, logging or tool registration. The value immediately following `-e` is always a message, even if it looks like an option. A suggested spelling is never applied automatically.

## Keyboard & Commands

| Key         | Action                                        |
| ----------- | --------------------------------------------- |
| `Enter`     | Send a message or review attached references  |
| `F1`        | Open searchable help and preserve the draft  |
| `F2` / `F3` | Browse or search the current conversation |
| `F4`        | Manage image attachments |
| `F5`        | Preview assistant code blocks for copying |
| `F6`        | Select relevant code for the draft |
| `Ctrl+R`    | Find and restore a previous prompt |
| `F10`       | Open appearance and input settings |
| `F7`        | Inspect and manage live subagent tasks       |
| `F8`        | Switch projects or manage tool directories   |
| `F9`        | View usage, cost estimates and budgets        |
| `Tab`       | Complete a command, argument or `@path`        |
| `y`         | Send the reviewed reference snapshot          |
| `Esc`       | Cancel current run / stop auto-continue chain |
| `Ctrl+O`    | Search, manage, switch or fork sessions       |
| `Ctrl+C`    | Quit                                          |
| `PgUp/PgDn` | Scroll chat history                           |

55 slash commands include `/chat` `/prompts` `/copy` `/keys` `/ui` `/projects` `/skills` `/lsp` `/index` `/memory` `/route` `/image` `/models` `/settings` `/review` `/commit` `/git` `/branch` `/history` `/blame` `/permissions` `/context` `/btw` `/pause` `/stop` `/progress` `/todo` `/continue` `/verify` `/changes` `/diff` `/undo` `/redo` `/checkpoint` `/restore` `/help` `/config` `/model` `/thinking` `/plan` `/goal` `/spec` `/experts` `/subagents` `/todos` `/tasks` `/kill` `/compact` `/usage` `/status` `/session` `/fork` `/new` `/resume` `/quit` — plus dynamic `/codex`-style commands for configured external agents. Tab accepts command suggestions or opens argument choices.

---

## Development

The [product acceptance record](docs/product-acceptance.md) covers all 29 development stages. Use `python3 -B scripts/acceptance.py --list` to inspect the groups. Running the suite starts isolated loopback and stdio fixtures. Real language servers, the Pet Host, Gradle and billable GLM tests are opt-in.

Before preparing a release, run `bash scripts/preflight.sh` with the locked dependencies cached. It checks local file paths in Git and Cargo source inventories, runs the workspace checks, builds the optimized `baiji` binary and runs the CLI smoke tests against that build. See the [release checklist](docs/release-preflight.md) for scope and remaining integration work.

The [live integration guide](docs/live-integration.md) covers local HTTP and MCP fixtures, opt-in ChatGPT subscription tests and the desktop protocol. Live tests consume subscription quota. Both the standard workspace suite and the release checklist leave them disabled.

The [daily-use exercise](docs/daily-use.md) runs the CLI, a Rust module's real checks and the terminal against a disposable copy of this workspace. Run `python3 -B scripts/verify_daily.py` after a release build or add `--daily` to the acceptance suite. The local model fixture requires no credentials.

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
