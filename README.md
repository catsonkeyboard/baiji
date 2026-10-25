# baiji

> A terminal AI coding agent built in Rust — a multi-crate workspace with a streaming ReAct runtime, multi-vendor providers (API-key-only setup), built-in coding tools, and sessions with JSONL persistence and context compaction.

![Rust](https://img.shields.io/badge/Rust-2024_Edition-orange?logo=rust)

![License](https://img.shields.io/badge/License-MIT-blue)

![Build](https://img.shields.io/badge/build-cargo-green)



![Tests](https://img.shields.io/badge/tests-779_passing-brightgreen)

---

## Features

- 🤖 **Streaming ReAct loop** — reasoning + native tool calling, with steering (inject new instructions mid-run) and instant cancellation (`Esc`)
- 🔌 **Multi-vendor providers** — Anthropic Messages + OpenAI Chat Completions + OpenAI Responses protocols; 12 vendor presets (OpenAI, Anthropic, DeepSeek, GLM, Kimi, MiniMax, MiMo, Bailian, OpenRouter, xAI Grok, OpenCode Zen, TokenHub) with model auto-discovery
- 🧠 **Thinking/reasoning support** — hot-swappable reasoning level (`/thinking high`), cross-protocol replay of thinking blocks within the current tool loop
- 🛠️ **Built-in coding tools** — read / write / edit (multi-edit, mismatch hints, post-edit snippet) / bash / grep (grouped by enclosing symbol) / find / ls / search (BM25) / imports (tree-sitter index) / expand / recall (search past sessions) / webfetch / websearch (DuckDuckGo, no API key), plus external agent delegation (`/codex`, `/claude`, …)
- 🧵 **Context engineering** — reversible tool-output compression (content-addressed store + `expand` to recover), tiered compaction (deterministic or LLM-generated summaries), usage-anchored token estimation (cache-aware), Anthropic prompt-caching breakpoints, per-provider tool-schema normalization (MCP schemas never 400 a provider)
- 🩹 **Robust loop** — recovers tool calls leaked as text markup (DSML / `to=functions.*`), retries empty responses, auto-continues truncated answers, repairs tool names and argument types
- 💾 **Sessions** — tree-structured (fork/branch), JSONL persistence, `--session <id>` resume, cross-session project memory
- 📋 **Todo & goal & spec modes** — long-horizon task state externalized; auto-continue chains runs until todos complete; spec-driven drafting → approve → implement
- 👥 **Subagents** — `task` tool spawns isolated-context read-only subagents with role files (`agents/*.md`), optional per-role model/thinking config
- 🛡️ **Guardrails** — blast-radius command-risk classifier (catastrophic commands blocked, irreversible ones must be justified and always confirmed, read-only ones skip the prompt), path whitelisting (lexical + realpath), HITL confirmation gates, plan mode (read-only tool gate), hook system (`exit 2` on `tool_call` blocks the call), AGENTS.md / CLAUDE.md project instructions, output truncation
- 🖥️ **TUI** — Ratatui UI with streaming Markdown render, inline edit/write diffs, concise tool summaries, multi-line composer (Shift/Alt+Enter, cursor editing, paste preserved), prompt history, 19 slash commands, fish-style ghost completion, bilingual (en/zh) interface
- 📊 **Observability** — per-run JSONL telemetry (`BAIJI_TELEMETRY=file`), daily-rotated logs, compression savings accounting

---

## Quick Start

### Prerequisites

- Rust toolchain (`rustup` recommended, edition 2024)
- An API key for any supported vendor

### Build & Run

```bash
git clone https://github.com/catsonkeyboard/baiji.git
cd baiji
cargo build --release

baiji                 # interactive TUI (config wizard on first run)
baiji -e "msg" --yes  # headless one-shot run (streams to stdout)
baiji -e "msg" --plan # read-only planning run (plan mode)
baiji --sessions      # list sessions (no API key needed)
baiji serve           # resident mode for the desktop pet (JSON lines on stdin/stdout)
baiji --version       # print the version (also -V)
```

### Configuration

Global config lives at `~/.baiji/config.json` (a template is auto-generated on first run). A project may override a whitelisted subset via `./.baiji/config.json` (deep-merged; security-sensitive fields like `api_key` / `vendor` / `allowed_paths` are global-only).

```json
{
  "vendor": "glm",
  "api_key": "$ZHIPU_API_KEY",
  "model": null,
  "vision_model": null,
  "endpoint": null,
  "max_tokens": 4096,
  "thinking": null,
  "llm_compaction": false,
  "max_turns": 24,
  "compaction": { "enabled": true, "max_estimated_tokens": null, "keep_recent_turns": 6 },
  "retry": { "max_retries": 2, "base_delay_ms": 500, "max_delay_ms": 30000 },
  "external_agents": [
    { "name": "codex", "command": "codex exec {prompt}", "timeout_secs": 300 }
  ],
  "policy": {
    "allowed_paths": [],
    "require_confirmation_tools": ["bash", "write", "edit"],
    "max_tool_output_bytes": 32768,
    "bash_timeout_secs": 30,
    "compression_enabled": true,
    "auto_approve_readonly": true,
    "trusted_commands": []
  },
  "web": { "enabled": true, "search_engines": ["duckduckgo", "searxng"], "searxng_url": null },
  "ui": { "theme": "dark", "language": "en" }
}
```

- Only `vendor` + API key are required; `model` is auto-discovered from the vendor's models API when omitted (`/model` to change).
- `vision_model` (optional) names a model of the same vendor that accepts images (e.g. GLM `"glm-4.6v"`). It only matters for `baiji serve`: a run that carries images uses it for the whole run, tool loop included, while runs without images keep using `model` (so a follow-up question goes back to `model`). With images but no `vision_model` the run does not start (`-32000`). Like `model`, a project may override it in `./.baiji/config.json`, but `status` — which is what the desktop pet checks before it sends an image — reads only the global `~/.baiji/config.json`, so a `vision_model` set only in a project config is not reported and the pet will not send images for it.
- `api_key` supports `$ENV_VAR` / `${ENV_VAR}` syntax; if omitted, the vendor's recommended env var is read.
- `endpoint` selects vendor endpoint variants — Coding Plan subscriptions use dedicated endpoints (e.g. GLM `"anthropic"` / `"coding"` / `"responses"`; deepseek/kimi/minimax/mimo/bailian expose verified `"anthropic"`-compatible endpoints).
- `thinking` sets the reasoning level: `"minimal"` / `"low"` / `"medium"` / `"high"` (null = off), mapped per protocol and hot-swappable via `/thinking`.
- `require_confirmation_tools` (HITL): listed tools prompt a y/a/n dialog before executing; empty list = auto-approve.
- `hooks` (global-only): user shell hooks on `run_start` / `turn_start` / `tool_call` / `tool_result` / `run_end`. Convention: **exit code 2 on `tool_call` blocks the call**; all other hook failures fail open. `BAIJI_HOOKS=off` disables.

### MCP Tools

Drop an `mcporter.json` in the project root; servers are spawned as resident stdio processes speaking native MCP (JSON-RPC), initialized once and reused for every call — millisecond round-trips instead of per-call CLI cold starts. Config format is identical to Claude Code's `.mcp.json` (`mcpServers: {command, args, env}`); tools are exposed to the model as `mcp__<server>__<tool>`. Crashed servers restart lazily on the next call.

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

**Images** (`run/start`'s `images`) is an array of `{path, mimeType}`: `path` is an existing absolute file and `mimeType` is one of `image/png`, `image/jpeg`, `image/gif` or `image/webp`; at most 8 images per question, each file at most 20 MB and all of them together at most 40 MB (by file size). baiji reads the files when `run/start` arrives, before the run is assembled, so a file that is gone, unreadable, of another type or too large (the message names the file), more than 8 images, or a total over 40 MB is answered with `-32602`; no session is created and no `run/event` is sent. A run with images uses `vision_model` (see Configuration) and fails with `-32000` when there is none. Pictures are sent to the model with that one question only and are never written to the session file: one placeholder line per image, `[图片：<file name>]`, is appended to the prompt, and that text is what the session keeps. A follow-up question therefore sees the placeholders and the model's earlier answer, not the pictures, and is answered by `model` again.

**`approval/request`** goes the other way (baiji → client, a request with its own `id`): `params` is `{runId, tool, summary, reason?}`. Answer with `{"id": <same id>, "result": {"decision": "allow" | "allow_all" | "deny"}}`; any other answer, including an `error` response, counts as a denial. When the run is cancelled, its pending requests are abandoned and a late answer is ignored.

**`run/event`** notifications carry `{runId, event}`, where `event.type` is one of eight types: `turn_started`, `text_delta` (`text`), `text_reset` (the streamed text so far is discarded), `tool_started` (`callId`, `name`, `summary`), `tool_finished` (`callId`, `name`, `ok`, `summary`), `completed` (`answer`), `failed` (`error`) and `cancelled`. Every run ends with exactly one of `completed` / `failed` / `cancelled`, and that is its last line; the `run/start` response always comes before the run's first event. A run that cannot be prepared ends with an error response instead and sends no events. The one exception is a run abandoned at shutdown (see above), which gets no terminal event.

**Summaries** (`summary` in `tool_started`, `tool_finished` and `approval/request`) are a single line: the first non-empty line of the tool's main argument (or of its output for `tool_finished`), cut at 120 characters. When anything was left out — later non-empty lines, or the rest of an over-long first line — the summary ends with `…`, so it is at most 121 characters.

**Error codes:** `-32601` unknown method, `-32602` invalid params (including an image that is missing, unreadable, of an unsupported type or over 20 MB, more than 8 images, or images over 40 MB in total), `-32000` the run could not start (config or assembly failure, or images without a `vision_model`; the message says why, in plain words), `-32004` the session does not exist.

**Differences from the terminal:**

- Background jobs are off: `bash` has no `run_in_background` parameter and the `jobs` tool is not registered (a background request is still refused with a message telling the model to run in the foreground). Processes started with `&` inside a command are killed when the command returns: the whole process group gets `SIGKILL`. A command that moves itself out of the group (for example with `setsid`) can still escape.
- No plan mode and no auto-continue: a run ends when the model answers.
- The config is read fresh every time. `status` and every `run/start` re-read `~/.baiji/config.json` (and, for runs, `<cwd>/.baiji/config.json`), so changes made in the terminal apply to the next run without a restart. A missing or broken config is reported as an error; `serve` never generates a template file. Only model discovery results are cached in the process (at most four, so text runs and image runs do not push each other out), keyed by vendor, endpoint, base URL, protocol, model and a hash of the API key.
- `cwd/mcporter.json`, if present, starts its MCP servers for every run, same as launching baiji in that directory.

---

## Architecture

```
crates/
  baiji-telemetry/   Span/event contracts (noop default, in-memory recorder, JSONL backend)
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
  baiji-tui/         Ratatui terminal UI (streaming, steering, ghost completion,
                     wizard, i18n en/zh)
src/                 Root bin crate `baiji`: config resolution + composition root
                     (assemble.rs: shared runtime assembly; serve/: `baiji serve`)
```

Dependency direction: `telemetry ← ai ← agent ← tools ← harness ← {tui, bin}`; `extensions ← agent`.

### Agent run loop

```
AgentRuntime::run()
  ├─ drain steering queue (mid-run user instructions)
  └─ loop (≤ max_turns):
       ├─ ChatRequest(system + history + tool definitions)   # plan mode filters to read-only tools
       ├─ chat_stream (transient errors retried w/ backoff)  # status-code-based classification
       ├─ no tool calls → final answer, done
       └─ tool calls → per call:
            hooks.on_tool_call (Deny/Modify/Proceed)
            ConfirmationGate (HITL y/a/n) → execute → hooks.on_tool_result
            # all-parallel batches run concurrently
       └─ context near window → elide old tool results (reversible, ctx-store handles)
```

Between runs, `AgentHarness` handles compaction (keep recent N turns intact, fold older turns into a summary), session persistence, and system-prompt assembly (skills, memory, todos, subagent roles, spec state).

---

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

```bash
cargo build                # Build the whole workspace
cargo test --workspace     # Run all tests (779 total, zero warnings)
cargo test -p baiji-agent  # Test a single crate
RUST_LOG=debug cargo run   # Debug logs → ~/.baiji/logs/ (never pollutes the project dir)
cargo build --release      # Optimized build
```

Tests live inline (`#[cfg(test)]` modules): stream state machines are pure and exhaustively unit-tested against raw SSE frames; the TUI has a full-layout `TestBackend` render smoke test; bash tool tests verify process-group kill of grandchildren.

---

## License

[MIT](./LICENSE) © [catsonkeyboard](https://github.com/catsonkeyboard)
