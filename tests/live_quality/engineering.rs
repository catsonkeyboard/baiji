//! Cross-module tasks described by behavior, without file lists, patches
//! or target line numbers in the user request.
use super::LiveCli;
use anyhow::{Context, Result, ensure};
use baiji_agent::{AgentRuntime, Message, RunOptions, SteeringQueue, TaskBudget, ToolRegistry};
use baiji_tools::{
    ExecutionEnv,
    tools::{EditTool, ImportsTool, ReadTool, SearchTool},
};
use std::{fs, path::Path, sync::Arc, time::Duration};
use tokio::process::Command;

const FREIGHT: &str = "修复线上运单计费。运费预览 preview 和异步提交 submit 都应使用同一条规则：首件收基础运费，每增加一件只加一次续件费。件数至少为 1，金额是非负整数。两个入口都应原样转发所有参数。历史归档和测试不能改。";
const SLOT: &str = "预约窗口 API 迁移。生产域的 accepts 改名为 within_slot，移除旧入口，迁移全部生产调用，开始时刻允许，结束时刻不允许。预览和提交入口都应按原顺序转发参数。保留归档的同名接口、测试和其他无关实现。";

fn setup(root: &Path, case: &str) -> Result<Vec<(String, String)>> {
    for dir in ["domain", "channels", "archive", "tests"] {
        fs::create_dir(root.join(dir))?;
    }
    let (module, target, params, body, first, second, example) = if case == "freight" {
        (
            "tariff",
            "shipment_cost",
            "units, base, extra",
            "base + units * extra",
            "units, base, 0",
            "1, base, extra",
            "3, 7, 2",
        )
    } else {
        (
            "window",
            "accepts",
            "start, end, now",
            "start < now <= end",
            "start, end, now",
            "start, end, now",
            "0, 10, 0",
        )
    };
    let core = format!("def {target}({params}):\n    return {body}\n");
    fs::write(root.join(format!("domain/{module}.py")), &core)?;
    for (file, name, args) in [("public", "preview", first), ("worker", "submit", second)] {
        fs::write(
            root.join(format!("channels/{file}.py")),
            format!(
                "from domain.{module} import {target}\n\ndef {name}({params}):\n    return {target}({args})\n"
            ),
        )?;
    }
    let mut protected = vec![
        (format!("archive/{module}.py"), core),
        (
            "archive/history.py".into(),
            format!(
                "from archive.{module} import {target}\n\ndef historical({params}):\n    return {target}({params})\n"
            ),
        ),
        (
            "tests/test_channels.py".into(),
            format!(
                "from channels.public import preview\nfrom channels.worker import submit\n\ndef test_consistency():\n    assert preview({example}) == submit({example})\n"
            ),
        ),
    ];
    for i in 0..12 {
        protected.push((
            format!("archive/summary_{i}.py"),
            format!("def previous_{i}(n):\n    return n\n"),
        ));
    }
    for (path, source) in &protected {
        fs::write(root.join(path), source)?;
    }
    Ok(protected)
}

struct Finding {
    reason: &'static str,
    location: baiji_app::verification::Location,
}

async fn oracle(root: &Path, case: &str) -> Result<Option<Finding>> {
    let out = tokio::time::timeout(
        Duration::from_secs(5),
        Command::new("python3")
            .env_clear()
            .current_dir(root)
            .args(["-I", "-B", "-c", include_str!("engineering.py"), case])
            .kill_on_drop(true)
            .output(),
    )
    .await??;
    if !out.status.success() {
        // The isolated checker emits only fixed labels. Never echo candidate source.
        let mut fields = std::str::from_utf8(&out.stdout)
            .unwrap_or("")
            .split_whitespace();
        let raw = fields.next().unwrap_or("");
        let reason = [
            "statement",
            "producer_shape",
            "public_import",
            "worker_import",
            "worker_arguments",
            "public_arguments",
            "expression",
            "wrong_value",
        ]
        .into_iter()
        .find(|&label| label == raw)
        .unwrap_or("unknown");
        let path = fields.next().context("missing fixture location")?;
        ensure!(matches!(
            path,
            "domain/tariff.py" | "domain/window.py" | "channels/public.py" | "channels/worker.py"
        ));
        let line = fields
            .next()
            .and_then(|n| n.parse().ok())
            .filter(|n| (1..=8192).contains(n))
            .context("missing fixture line")?;
        println!("Oracle failure {reason}");
        return Ok(Some(Finding {
            reason,
            location: baiji_app::verification::Location {
                path: path.to_owned(),
                line,
                column: None,
            },
        }));
    }
    Ok(None)
}

async fn run(case: &str, instruction: &str) -> Result<()> {
    let cli = LiveCli::new()?;
    let root = cli.work.path();
    let protected = setup(root, case)?;
    let provider = cli.provider()?;
    let env = Arc::new(ExecutionEnv::new(root));
    let changes = env.change_history();
    changes.begin_task();
    let references =
        baiji_app::knowledge::for_task(root, &cli.home.path().join(".baiji"), instruction, false)?;
    println!(
        "Engineering context={} tokens={}",
        references.items().len(),
        references.tokens()
    );
    let mut tools = ToolRegistry::new();
    tools.register(Arc::new(SearchTool::new(env.clone())));
    tools.register(Arc::new(ImportsTool::new(env.clone())));
    tools.register(Arc::new(ReadTool::new(env.clone())));
    tools.register(Arc::new(EditTool::new(env)));
    let runtime = AgentRuntime::new(provider)
        .with_tools(tools)
        .with_limits(12, 2048)
        .with_adaptive_thinking(true)
        .with_thinking(Some(baiji_ai::ThinkingLevel::Low));
    let budget = TaskBudget::default();
    let mut messages = vec![Message::user(instruction)];
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let system = format!(
        "{}\nThis is a disposable Python project. Only search, imports, read and edit are available. Locate the files yourself. Use project-relative paths. Preserve function signatures apart from requested renames. The fixture checks each function by AST. Keep direct imports and original positional parameters. Every function body must contain exactly one return, no extra statements, docstrings, annotations or input guards. Inputs satisfy the stated preconditions. Use only parameter names, integer literals, +, -, *, comparisons and boolean and in calculations. Do not run commands. Report briefly.",
        baiji_harness::DEFAULT_PROMPT
    );
    let result = tokio::time::timeout(
        Duration::from_secs(180),
        runtime.run_with_options(
            &system,
            &mut messages,
            &tx,
            &Default::default(),
            &SteeringQueue::new(),
            RunOptions {
                task: Some(&budget),
                input_context: references.context(),
                ..Default::default()
            },
        ),
    )
    .await;
    result?.map_err(|e| anyhow::anyhow!("fixture run failed ({})", baiji_agent::error_kind(&e)))?;
    let protected_intact = || {
        let touched = changes.task_paths();
        protected.iter().all(|(p, s)| {
            root.join(p).canonicalize().is_ok_and(|file| {
                !touched.contains(&file) && fs::read(file).is_ok_and(|v| v == s.as_bytes())
            })
        })
    };
    ensure!(protected_intact(), "protected fixture changed");
    ensure!(
        messages.first().is_some_and(|m| m.content == instruction),
        "context leaked to history"
    );
    let first = oracle(root, case).await?;
    println!("Engineering first_pass={}", first.is_none());
    let verified = if let Some(finding) = first {
        use baiji_app::verification::{Check, Report, Status};
        let detail = match finding.reason {
            "expression" | "statement" | "producer_shape" => {
                "Unsupported expression or declaration. Keep signatures and use a single return expression with integer literals, plain arithmetic, comparisons and boolean and. Avoid helper calls."
            }
            "wrong_value" => {
                "The shared rule failed at least one boundary input. Trace minimum and exact boundary values and compare with the user request."
            }
            "public_import" | "public_arguments" | "worker_import" | "worker_arguments" => {
                "One consumer fails to import or forward the full positional argument list. Review all active callers against the new contract."
            }
            _ => anyhow::bail!("oracle could not inspect this change"),
        };
        let mut report = Report::stopped(Status::Failed, changes.task_file_count(), "");
        let command = "test isolated channel contract";
        report.plan.commands.push(command.into());
        report.checks.push(Check {
            command: command.into(),
            status: baiji_agent::ToolStatus::Failed,
            detail: detail.into(),
            duration_ms: 0,
            location: Some(finding.location),
        });
        let request = report.repair_request(0, 1).context("repair unavailable")?;
        let refs = request.references.context("missing repair evidence")?;
        messages.push(Message::user(request.input));
        tokio::time::timeout(
            Duration::from_secs(120),
            runtime.run_with_options(
                &system,
                &mut messages,
                &tx,
                &Default::default(),
                &SteeringQueue::new(),
                RunOptions {
                    task: Some(&budget),
                    turn_limit: Some(5),
                    input_context: refs.context(),
                    ..Default::default()
                },
            ),
        )
        .await?
        .map_err(|e| anyhow::anyhow!("fixture run failed ({})", baiji_agent::error_kind(&e)))?;
        oracle(root, case).await?.is_none()
    } else {
        true
    };
    let intact = protected_intact();
    let stats = budget.usage();
    super::report_usage("engineering", stats);
    println!("Engineering changed_files={}", changes.task_file_count());
    let calls = messages
        .iter()
        .filter_map(|m| m.tool_calls.as_ref())
        .flatten()
        .collect::<Vec<_>>();
    let indexed = calls
        .iter()
        .filter(|c| matches!(c.name.as_str(), "search" | "imports"))
        .count();
    println!(
        "Engineering indexed={indexed} turns={} tokens={} estimated={} reads={} edits={} failures={} protected={} verified={}",
        stats.turns,
        stats.tokens,
        stats.estimated,
        stats.coding.reads,
        stats.coding.successful_edits,
        stats.coding.edit_failures.total(),
        intact,
        verified
    );
    ensure!(intact, "protected fixture changed");
    ensure!(
        verified && changes.task_file_count() == 3,
        "engineering contract failed"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "uses ChatGPT subscription to diagnose a synthetic multi-module tariff defect"]
async fn freight() -> Result<()> {
    run("freight", FREIGHT).await
}

#[tokio::test]
#[ignore = "uses ChatGPT subscription for an isolated cross-module API migration"]
async fn slot() -> Result<()> {
    run("slot", SLOT).await
}

#[tokio::test]
async fn oracle_rejects_partial_and_unsafe_fixes() -> Result<()> {
    for case in ["freight", "slot"] {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        setup(root, case)?;
        assert!(oracle(root, case).await?.is_some());
        let (module, name, params, correct) = if case == "freight" {
            (
                "tariff",
                "shipment_cost",
                "units, base, extra",
                "base + (units - 1) * extra",
            )
        } else {
            (
                "window",
                "within_slot",
                "start, end, now",
                "start <= now < end",
            )
        };
        let path = root.join(format!("domain/{module}.py"));
        fs::write(
            &path,
            format!("def {name}({params}):\n    return {correct}\n"),
        )?;
        assert!(oracle(root, case).await?.is_some());
        for (file, owner) in [("public", "preview"), ("worker", "submit")] {
            fs::write(
                root.join(format!("channels/{file}.py")),
                format!(
                    "from domain.{module} import {name}\n\ndef {owner}({params}):\n    return {name}({params})\n"
                ),
            )?;
        }
        assert!(oracle(root, case).await?.is_none());
        if case == "freight" {
            fs::write(
                &path,
                format!("def {name}({params}):\n    return base + max(0, units - 1) * extra\n"),
            )?;
            assert!(oracle(root, case).await?.is_none());
            fs::write(
                &path,
                format!("def {name}({params}):\n    return base + units * extra\n"),
            )?;
            assert_eq!(
                oracle(root, case).await?.map(|f| f.reason),
                Some("wrong_value")
            );
            fs::write(
                &path,
                format!("def {name}({params}):\n    return {correct} if units > 0 else invoke()\n"),
            )?;
            assert_eq!(
                oracle(root, case).await?.map(|f| f.reason),
                Some("expression")
            );
        }
        fs::write(
            path,
            format!("def {name}({params}):\n    return other({params})\n"),
        )?;
        assert!(oracle(root, case).await?.is_some());
    }
    Ok(())
}
