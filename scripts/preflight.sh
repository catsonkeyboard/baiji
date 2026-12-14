#!/usr/bin/env bash
# 只检查本地候选版本。既不执行发布操作，也不安装到用户目录。
set -euo pipefail
cd "$(dirname "$0")/.."

# 先检查 Git 索引和 Cargo 的源码清单。允许检查尚未提交的内容，不生成 .crate 文件。
git ls-files --error-unmatch Cargo.lock config.sample.json LICENSE README.md >/dev/null
git diff --cached --check
if [[ -n $(git status --porcelain) ]]; then
  printf '工作区有未提交改动，检查结果仅适用于当前工作区。\n' >&2
fi

check_paths() {
  local file
  while IFS= read -r file; do
    case "/$file" in
      */.env.sample|*/.env.example) continue ;;
      */config.json|*/mcporter.json|*/.env|*/.env.*|*/.baiji/config.json.lock|*/.baiji/sessions/*|*/.baiji/memory/*|*/.baiji/ctx-store/*|*/.baiji/traces/*|*/.baiji/mcp-trust/*|*/.baiji/prompt-history.jsonl*|*/logs/*|*/target/*|*/.workbuddy/*|*/.pi/*|*.pem|*.key|*.p12|*.pfx|*.log|*.jsonl)
        printf '发现可能属于本机的文件，请检查 %s 中的路径 %s\n' "$1" "$file" >&2
        return 1 ;;
    esac
  done
}

git -c core.quotePath=false ls-files | check_paths Git
manifest=$(cargo package --workspace --offline --locked --list --allow-dirty)
check_paths Cargo <<< "$manifest"
for file in config.sample.json README.md LICENSE; do
  grep -Fxq "$file" <<< "$manifest" || { printf '打包清单缺少 %s\n' "$file" >&2; exit 1; }
done

bash scripts/check.sh
# 只构建产品二进制，工作区另有测试用的 mock-mcp-server。
cargo build --offline --locked --release -p baiji --bin baiji
cargo test --offline --locked --release -p baiji --test preflight --test doctor
