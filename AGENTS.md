# baiji

A terminal AI coding agent built on a multi-crate Rust workspace: async streaming runtime, multi-vendor providers with API-key-only setup, built-in coding tools, sessions with JSONL persistence and compaction.

## Common Commands

```bash
cargo build                # Build the whole workspace
cargo run                  # Run the TUI app (default)
cargo test --workspace     # Run all tests (833 total)
baiji -e "msg" --yes      # Headless one-shot run (streams to stdout)
baiji -e "msg" --plan     # Read-only planning run (plan mode)
baiji --sessions          # List sessions (no API key needed)
baiji serve               # Resident mode for the desktop pet (JSON lines on stdin/stdout)
baiji --version           # Print the version (also -V)
cargo test -p baiji-agent  # Test a single crate
cargo build --release      # Optimized build
RUST_LOG=debug cargo run   # Debug logs (written to ./logs/)
```

## Workspace Layout

```
crates/
  baiji-telemetry/   Span/event contracts (noop default, in-memory recorder for tests)
  baiji-command-risk/ Zero-dep shell-command risk classifier (blast-radius levels,
                     reflection gate, read-only allowlist)
  baiji-ai/          Provider layer: types, Provider trait, Anthropic Messages,
                     OpenAI Chat Completions + Responses, vendor registry, model discovery
  baiji-agent/       Agent runtime: AgentTool trait, ToolRegistry, AgentEvent,
                     HookRegistry (HookDecision::Deny), SteeringQueue, streaming ReAct loop
  baiji-tools/       Coding tools (read/write/edit/bash/grep/find/ls, webfetch/websearch) + ExecutionEnv
                     (path whitelist, output truncation, timeouts)
  baiji-harness/     AgentHarness: session tree, JSONL persistence, compaction,
                     skills loading, prompt templates, run loop
  baiji-extensions/  Plugin layer (Plugin/PluginManager) + built-ins: clock, safety
  baiji-tui/         Ratatui terminal UI (header / chat / input / status, streaming,
                     steering, floating todo panel)
src/                 Root bin crate `baiji`: config resolution + composition
                     (assemble.rs: shared runtime assembly; serve/: `baiji serve` resident mode)
```

Dependency direction: telemetry ← ai ← agent ← tools ← harness ← {tui, bin}; extensions ← {agent, command-risk}. (agent never depends on command-risk: assemble.rs injects the risk checks into `ConfirmationGate` as closures built in baiji-extensions.) (harness depends on tools only for the shared CCR `spill_to_store` primitive — handle format must stay single-sourced so `expand` round-trips.)

## Configuration (two-scope, pi-style layered settings)

**Global**: `~/.baiji/config.json` (auto-generated template on first run). **Project** (optional): `./.baiji/config.json` — deep-merged over global (objects merge recursively, arrays/scalars replace, project wins), then env-var overrides apply. Project scope is whitelist-limited for security: only `model` / `vision_model` / `max_tokens` / `max_turns` / `llm_compaction` / `compaction` / `retry` / `ui` / `policy.{max_tool_output_bytes, bash_timeout_secs, compression_enabled, verbosity_steer}` are honored; `api_key` / `vendor` / `endpoint` / `base_url` / `protocol` (a hostile repo could redirect the global key to an arbitrary server) and `policy.{allowed_paths, require_confirmation_tools}` (a hostile repo could open the sandbox / drop HITL) are global-only — violations are dropped with a warning. Unknown fields warn and are ignored.

```json
{
  "vendor": "glm",
  "api_key": "$ZHIPU_API_KEY",
  "model": null,
  "vision_model": null,
  "protocol": null,
  "base_url": null,
  "max_tokens": 4096,
  "thinking": null,
  "llm_compaction": false,
  "max_turns": 24,
  "compaction": {
    "enabled": true,
    "max_estimated_tokens": null,
    "keep_recent_turns": 6
  },
  "retry": {
    "max_retries": 2,
    "base_delay_ms": 500,
    "max_delay_ms": 30000
  },
  "external_agents": [
    {"name": "codex", "command": "codex exec {prompt}", "timeout_secs": 300},
    {"name": "claude", "command": "claude -p {prompt}", "timeout_secs": 300},
    {"name": "pi", "command": "pi -p {prompt}", "timeout_secs": 300}
  ],
  "policy": {
    "allowed_paths": [],
    "require_confirmation_tools": ["bash", "write", "edit"],
    "max_tool_output_bytes": 32768,
    "bash_timeout_secs": 30,
    "compression_enabled": true,
    "verbosity_steer": false,
    "auto_approve_readonly": true,
    "trusted_commands": []
  },
  "web": { "enabled": true, "search_engines": ["duckduckgo", "searxng"], "searxng_url": null },
  "ui": { "theme": "dark", "language": "en" }
}
```

- Only `vendor` + API key are required; `model` is auto-discovered from the vendor's models API when omitted (first entry is used; set it explicitly to pin).
- `vision_model` (optional, same vendor as `model`, e.g. GLM `"glm-4.6v"`; blank counts as unset) is used by `baiji serve` only: a `run/start` that carries `images` swaps `model` for it for the whole run, tool loop included (`serve/backend.rs::config_for_run`), and fails with `-32000` (`NO_VISION_MODEL`) when it is unset; runs without images keep `model`, so a follow-up question is back on `model`. Project-scope-allowed like `model`, with one catch: `status` (what the desktop pet reads to decide whether to send images) looks at the global `~/.baiji/config.json` only, so a `vision_model` set only in a project `.baiji/config.json` is not reported in `visionModel` and the pet will not send images for it.
- `run/start` images (`serve/images.rs`): `images: [{path, mimeType}]` is validated in `wire::parse_run_start` (existing absolute file, `image/png|jpeg|gif|webp`), then read in the run task **before** `prepare` (`load_images` on a blocking thread; ≤ 20 MB by file size, also enforced while reading) — a failure answers `-32602` with no session and no `run/event`. Images go to the model via `AgentHarness::run_with_images` for that turn only; the user text that is persisted is the prompt plus one `[图片：<file name>]` line per image (`input_with_placeholders`), and `Message.images` is `#[serde(skip)]` and cleared after the run, so no image data reaches the session file or later runs.
- `thinking` sets the reasoning level: `"minimal"` / `"low"` / `"medium"` / `"high"` (null/absent = off). Request-level field mapped per protocol — Anthropic `thinking: {type: enabled, budget_tokens}` (1024/4096/8192/16384, max_tokens auto-raised to budget+1024 when needed), OpenAI Chat `reasoning_effort`, OpenAI Responses `reasoning.effort`. Hot-swappable in the TUI via `/thinking <level|off>` (persisted to the config, next request生效); project-scope-allowed like `max_tokens`.
- `api_key` supports `$ENV_VAR` / `${ENV_VAR}`; if omitted, the vendor's recommended env var is read (see below). Undefined vars are kept literally.
- `endpoint` selects a vendor endpoint variant (default `"api"` = pay-per-use). Coding Plan subscriptions must use their dedicated endpoints — GLM: `"anthropic"` (`/api/anthropic`, Anthropic protocol) / `"coding"` (`/api/coding/paas/v4`, OpenAI Chat) / `"responses"` (`/api/v1`, OpenAI Responses); deepseek/kimi/minimax/mimo/bailian: `"anthropic"` (verified Anthropic-compatible endpoints). Unknown endpoint names fail fast with the available list.
- `protocol` override: `"anthropic"` / `"chat"` / `"responses"`; `base_url` override accepts root, `/v1`-suffixed, versioned (`/v4`), or full endpoint paths. Explicit `base_url`/`protocol` take precedence over the selected endpoint variant.
- `policy.allowed_paths` extends the path whitelist (default: current directory only).
- `policy.require_confirmation_tools` (HITL): listed tools prompt a y/a/n confirmation dialog before executing; `a` (AllowAll) suppresses re-prompts for that tool for the rest of the run. Empty list = auto-approve everything. Two risk-aware refinements for `bash` (see `baiji-command-risk`): **irreversible commands always prompt** (Confirm level — `git reset --hard`, force-push, `curl … | sh`, unbounded `rm`/`find -delete` targets …) even after AllowAll, with the reason (+ the model's justification) on the request (`ConfirmationRequest.reason`); and **read-only commands skip the prompt** when `policy.auto_approve_readonly` (default true) — every segment is a known inspection program (`ls`, `cat`, `grep`/`rg`, `sort`/`uniq`, `git status|diff|log|show|grep|blame|reflog [show]…`, `find` without actions, `sed -n 'N,Mp' files`, …) with no per-program dangerous flag (`git -O<pager>`/`--config`/`--ext-diff`, `sort -o`/`--compress-program`, `rg --pre`/`--hostname-bin`, `tree -o/-R`, `file -C`, `date -s`, `--files0-from`, flags after a sed script; a long option also matches by any prefix getopt would accept — `sort --outp=x` is `--output` — except for `rg`, which matches exactly), every path stays inside the allowed roots (including values attached to short options, `grep -f/etc/x`), and there is no substitution/variable/heredoc/write redirect/background `&`, brace expansion, `~otheruser`, or dot-glob that could expand to `..` (`.*/`). Deliberately excluded: `jq` (env leak), `xxd`, `less`, `env`/`printenv`, and `cargo` beyond `--version` (a repo `.cargo/config.toml` can set `build.rustc-wrapper`); git config-driven programs (`core.fsmonitor`, pager, textconv) remain a documented caveat for untrusted repos. This also lets unattended headless runs (no `--yes`) inspect the repo. `policy.trusted_commands` (e.g. `["cargo test", "npm run lint"]`) adds user-trusted prefixes under the same global rules. Both fields are global-only (a hostile repo cannot widen auto-approval).
- `llm_compaction: true` switches context compaction to provider-generated summaries (falls back to the deterministic summary on API error).
- `max_turns` caps LLM turns per run (default 24).
- `compaction`: `enabled: false` disables both context-reduction tiers (tool-result stubbing + summary; the in-run anti-overflow trim stays); `max_estimated_tokens` overrides the window-derived budget (70% of the context window minus the output reserve, floor 16k); `keep_recent_turns` (default 6) is the intact-turn window. The in-run anti-overflow trim (`elide_old_tool_results`, triggered at 85% of the window) is reversible too when a spill closure is injected: elided content goes to the ctx store with a `ctx:<handle>` marker (assemble.rs wires `baiji_tools::spill_to_store` via `AgentRuntime::with_spill` — a closure, because a direct agent→tools dependency would cycle).
- `auto_continue: true` enables auto-continue (T4): when a run finishes normally with open todos and the turn budget is not exhausted, the next run starts automatically with the fixed `baiji_harness::AUTO_CONTINUE_PROMPT` input (visible in history). The budget (`auto_continue_max_turns`, default 96) counts per user-initiated chain (reset on manual submit); Esc interrupts the chain. headless opt-in: `baiji -e "..." --continue-until-done`.
- `web` (global-only — a hostile repo cannot redirect queries): `{"enabled": true, "search_engines": ["duckduckgo", "searxng"], "searxng_url": null}`; `enabled: false` or `BAIJI_WEB=off` skips registering `webfetch`/`websearch`; `/status` shows `web: on (duckduckgo→searxng)`.
- `retry`: transient-error retries with exponential backoff (`base_delay_ms × 2^attempt`, capped at `max_delay_ms`; server `Retry-After` honored but also capped). Defaults 2 / 500ms / 30s.
- `ui.theme`: `"dark"` (default) or `"light"` palettes. `ui.language`: `"en"` (default) or `"zh"` — every TUI string lives in `baiji-tui/src/i18n.rs` (`Strings::en/zh`, positional `{}` templates filled via `i18n::fill` since `format!` requires literals); slash-command usages are bilingual triples in `SLASH_COMMANDS`. English is the default UI language.
- `hooks` (global-only): user command hooks fired on lifecycle events — `run_start` / `turn_start` / `tool_call` / `tool_result` / `run_end`, each a list of `{ "command": "...", "timeout_secs": 10 }` (`command_hook.rs` in baiji-extensions). Context is JSON on the hook's stdin (`{"event", ...}` with tool/args/input/turn/output-preview) plus the `BAIJI_HOOK_EVENT` env var. Convention: **exit code 2 on `tool_call` blocks the call** (stderr becomes the deny reason the LLM sees); any other failure or timeout is logged and fails open. `tool_result` is observe-only. Security: hooks run arbitrary shell — the section is NOT project-whitelisted (project-level `hooks` is dropped with a warning) and `BAIJI_HOOKS=off` is the global kill switch; the /status summary shows the count.
- MCP: place a `mcporter.json` in the project root; servers are spawned as resident stdio processes (native JSON-RPC client — no Node/npx dependency) at startup. Tool names use `server.tool` internally and `mcp__server__tool` for the LLM. Crashed servers restart lazily.

### Vendor presets (`baiji-ai::vendors`)

| id | provider | base_url | api key env |
|----|----------|----------|-------------|
| `openai` | OpenAI | `https://api.openai.com` | `OPENAI_API_KEY` |
| `anthropic` (`claude`) | Anthropic | `https://api.anthropic.com` | `ANTHROPIC_API_KEY` |
| `openrouter` (`router`) | OpenRouter | `https://openrouter.ai/api/v1` | `OPENROUTER_API_KEY` |
| `bailian` (`dashscope`, `qwen`) | 阿里云百炼 | `https://dashscope.aliyuncs.com/compatible-mode/v1` · `anthropic`=`/apps/anthropic` | `DASHSCOPE_API_KEY` |
| `tencent` (`tokenhub`, `hunyuan`) | 腾讯 TokenHub | `https://tokenhub-intl.tencentmaas.com/v1` | `TOKENHUB_API_KEY` |
| `glm` (`zhipu`, `bigmodel`) | 智谱 | `https://open.bigmodel.cn/api/paas/v4` · Coding Plan: `anthropic`=`/api/anthropic`, `coding`=`/api/coding/paas/v4`, `responses`=`/api/v1` | `ZHIPU_API_KEY` |
| `kimi` (`moonshot`) | Kimi | `https://api.moonshot.cn/v1` · Coding Plan: `anthropic`=`/anthropic` | `MOONSHOT_API_KEY` |
| `deepseek` | DeepSeek | `https://api.deepseek.com` · `anthropic`=`/anthropic` | `DEEPSEEK_API_KEY` |
| `minimax` | MiniMax | `https://api.minimaxi.com/v1` · Coding Plan: `anthropic`=`/anthropic` | `MINIMAX_API_KEY` |
| `mimo` (`xiaomi`) | 小米 MiMo | `https://api.xiaomimimo.com/v1` · Token Plan: `anthropic`=`/anthropic` | `MIMO_API_KEY` |
| `opencode` (`zen`) | OpenCode Zen | `https://opencode.ai/zen/v1` | `OPENCODE_API_KEY` |
| `xai` (`grok`) | xAI | `https://api.x.ai` | `XAI_API_KEY` |

TokenHub has regional endpoints (default here is the international one) — override `base_url` per the TokenHub docs. OpenCode Zen does not expose a models API: set `model` explicitly.

## Architecture

For provider, runtime, harness, tool, extension, CLI or TUI changes, see the relevant section of the [architecture reference](AGENT-REFERENCE.md#architecture).
## Key Data Paths

```
Enter → App::spawn_run → harness.run
  → JsonlStore append(user)
  → compact (maybe)
  → AgentRuntime::run(system + history)
       provider.chat_stream ─ mpsc AgentEvent ─→ TUI forward task → UiEvent::Agent
  → JsonlStore append(new messages)
```

## Important Conventions

- Tool names are plain (`read`, `bash`, …) — no prefixes.
- `StreamChunk::Content` always means assistant text; tool arguments flow only via `ToolCallArguments` (providers must not smuggle args through Content).
- Tool failures are reported as `ToolOutput { is_error: true }` (returned to the LLM), not as `Err` (which aborts the run).
- Session history excludes the system prompt; the runtime prepends it per run. Multiple System messages may appear after compaction.
- Anthropic tool results must use `tool_use_id`; OpenAI function outputs go through `function_call_output` (Responses) or `role:"tool"` + `tool_call_id` (Chat Completions).
- Logging goes to `./logs/` (never stdout — the TUI owns the terminal).
