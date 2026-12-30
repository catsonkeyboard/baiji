//! Only synthetic text reaches the provider. The oracle compares every byte
//! (including legacy consumers), never invokes a compiler or runs generated code.
use super::LiveCli;
use anyhow::{Result, ensure};
use baiji_agent::{AgentRuntime, Message, RunOptions, SteeringQueue, TaskBudget, ToolRegistry};
use baiji_tools::{
    ExecutionEnv,
    tools::{EditTool, ReadTool},
};
use std::{fs, sync::Arc, time::Duration};

struct Scenario {
    name: &'static str,
    prompt: &'static str,
    // Each file contains a decoy or a legacy path. Require exactly one localized change.
    files: [(&'static str, &'static str, &'static str, &'static str); 3],
}

const RUST: Scenario = Scenario {
    name: "rust-reservations",
    prompt: "仓库容量规则升级。修改 src/policy.rs、src/api.rs、src/retry.rs 的新版接口，保留旧接口、估算值和注释不变。新版 policy 函数用 used + held <= limit 判断，两个调用方都把已有的 held 而非 0 传给 policy::reserve。保持原格式，仅修改三个函数的表达式，各一行。",
    files: [
        (
            "src/policy.rs",
            "pub fn preview(used: u32, limit: u32) -> bool {\n    used < limit\n}\n\npub fn reserve(used: u32, held: u32, limit: u32) -> bool {\n    used < limit\n}\n",
            "    used < limit\n}\n",
            "    used + held <= limit\n}\n",
        ),
        (
            "src/api.rs",
            "use crate::policy;\n\npub fn legacy(used: u32, limit: u32) -> bool {\n    policy::reserve(used, 0, limit)\n}\n\npub fn apply(used: u32, held: u32, limit: u32) -> bool {\n    policy::reserve(used, 0, limit)\n}\n",
            "    policy::reserve(used, 0, limit)",
            "    policy::reserve(used, held, limit)",
        ),
        (
            "src/retry.rs",
            "use crate::policy;\n\n// Keep estimates unchanged.\npub fn estimate(used: u32, limit: u32) -> bool {\n    policy::reserve(used, 0, limit)\n}\n\npub fn retry(used: u32, held: u32, limit: u32) -> bool {\n    policy::reserve(used, 0, limit)\n}\n",
            "    policy::reserve(used, 0, limit)",
            "    policy::reserve(used, held, limit)",
        ),
    ],
};

const TYPESCRIPT: Scenario = Scenario {
    name: "typescript-pagination",
    prompt: "迁移新版分页契约。涉及 src/query.ts、src/list.ts、src/export.ts。旧版 Legacy 接口及调用方的 page 保持不变。新版 Query 用 cursor: string 代替 page: number，两个新版调用方都将返回对象中的 page: 1 替换为简写属性 cursor。保留导入、缩进、分号、换行及其他字段。每个文件只改一行。",
    files: [
        (
            "src/query.ts",
            "export interface Legacy {\n  page: number;\n  size: number;\n}\n\nexport interface Query {\n  page: number;\n  size: number;\n}\n",
            "  page: number;",
            "  cursor: string;",
        ),
        (
            "src/list.ts",
            "import type { Legacy, Query } from './query';\n\nexport function legacyList(size: number): Legacy {\n  return { page: 1, size };\n}\n\nexport function list(cursor: string, size: number): Query {\n  return { page: 1, size };\n}\n",
            "  return { page: 1, size };",
            "  return { cursor, size };",
        ),
        (
            "src/export.ts",
            "import type { Legacy, Query } from './query';\n\nexport function legacyExport(size: number): Legacy {\n  return { size, page: 1 };\n}\n\nexport function startExport(size: number, cursor: string): Query {\n  return { size, page: 1 };\n}\n",
            "  return { size, page: 1 };",
            "  return { size, cursor };",
        ),
    ],
};

async fn run(case: Scenario) -> Result<()> {
    let cli = LiveCli::new()?;
    let provider = cli.provider()?;
    let root = cli.work.path();
    fs::create_dir(root.join("src"))?;
    for (path, text, _, _) in case.files {
        fs::write(root.join(path), text)?;
    }
    let env = Arc::new(ExecutionEnv::new(root));
    let mut tools = ToolRegistry::new();
    tools.register(Arc::new(ReadTool::new(env.clone())));
    tools.register(Arc::new(EditTool::new(env)));
    let runtime = AgentRuntime::new(provider)
        .with_tools(tools)
        .with_limits(10, 2048);
    let mut messages = vec![Message::user(format!(
        "{} 同一文件有重复行。请先用 read 的 versioned 模式读取，再用 edit 的 line_range 和对应 expected_revision 实施，尽量同轮批量处理三个文件。不要执行命令，完成后简短回答。",
        case.prompt
    ))];
    let budget = TaskBudget::default();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let result = tokio::time::timeout(
        Duration::from_secs(150),
        runtime.run_with_options(
            "Edit only the three supplied synthetic source files.",
            &mut messages,
            &tx,
            &Default::default(),
            &SteeringQueue::new(),
            RunOptions {
                task: Some(&budget),
                ..Default::default()
            },
        ),
    )
    .await;
    let stats = budget.usage();
    let ranges = messages
        .iter()
        .filter_map(|m| m.tool_calls.as_ref())
        .flatten()
        .filter(|t| t.name == "edit" && t.arguments.get("line_range").is_some())
        .count();
    let mut matched = 0;
    for (path, text, old, new) in case.files {
        ensure!(text.matches(old).count() == 2, "invalid fixture");
        let mut expected = text.to_owned();
        let pos = text.rfind(old).unwrap();
        expected.replace_range(pos..pos + old.len(), new);
        matched += usize::from(fs::read(root.join(path))? == expected.as_bytes());
    }
    println!(
        "Migration {} matched={matched}/3 range_calls={ranges} turns={} tokens={} estimated={} coding={:?}",
        case.name, stats.turns, stats.tokens, stats.estimated, stats.coding
    );
    ensure!(
        matches!(result, Ok(Ok(_)))
            && matched == 3
            && ranges >= 3
            && stats.coding.successful_edits == 3,
        "incomplete guarded migration"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "uses ChatGPT subscription in a synthetic Rust tree"]
async fn guarded_rust_migration() -> Result<()> {
    run(RUST).await
}

#[tokio::test]
#[ignore = "uses ChatGPT subscription in a synthetic TypeScript tree"]
async fn guarded_typescript_migration() -> Result<()> {
    run(TYPESCRIPT).await
}
