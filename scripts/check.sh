#!/usr/bin/env bash
# 常规检查只使用本机已缓存的 Cargo 依赖，不启动 HTTP 监听或 MCP 服务进程。
set -euo pipefail
cd "$(dirname "$0")/.."

# 保留 cargo test --workspace 的默认语义，只在此入口排除需要额外环境的测试。
excluded=(
  test_chat_stream_end_to_end
  test_chat_stream_without_done_marker_flushes_on_end
  test_assemble_checks_the_session_before_starting_any_mcp_server
  test_handshake_list_and_call_roundtrip
  managed_mcp_rechecks_trust_on_every_call_and_restart
  test_stdout_noise_is_skipped
  test_server_crash_then_lazy_restart
  test_slow_tool_completes_and_process_survives
  test_spawn_failure_is_clean_error
  fetches_html_as_markdown_text_and_raw
  json_body_is_compacted
  follows_redirect_chain_and_reports_final_url
  preflight_refuses_metadata_hostnames_behind_proxy
  preflight_checks_redirect_hops_behind_proxy
  preflight_checks_redirect_hops_without_proxy
  guarded_redirects_follow_reqwest_method_rules
  preflight_passes_clean_and_unresolvable_hosts_to_proxy
  oversized_output_spills_and_is_recoverable_with_expand
  refuses_binary_and_oversized_bodies
  http_errors_charsets_and_empty_bodies
  ddg_post_form_results_end_to_end
  anomaly_page_is_an_error_not_zero_results
  falls_back_to_searxng_when_ddg_is_blocked
  searxng_first_when_configured_and_errors_aggregate
  oversized_engine_response_is_an_error
  empty_results_and_bad_args
)

common=(--offline --locked --workspace)
cargo fmt --all -- --check
git diff --check
cargo clippy "${common[@]}" --all-targets -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc "${common[@]}" --no-deps
cargo build "${common[@]}"

# --skip 是子串匹配，测试重命名或出现同名子串时先报错，避免多跑或漏跑。
inventory=$(cargo test "${common[@]}" --quiet -- --list)
skip=()
for name in "${excluded[@]}"; do
  count=$(grep -Fc "$name" <<< "$inventory" || true)
  if [[ $count != 1 ]] || ! grep -Eq "(^|::)$name: test$" <<< "$inventory"; then
    printf '请复核测试过滤项 %s（匹配 %s 项）\n' "$name" "$count" >&2
    exit 1
  fi
  skip+=(--skip "$name")
done

printf '排除 %s 项需要本地监听或 MCP 进程的测试\n' "${#excluded[@]}"
cargo test "${common[@]}" --quiet --no-fail-fast -- --test-threads=4 "${skip[@]}"
