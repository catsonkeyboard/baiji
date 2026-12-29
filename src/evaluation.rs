//! No runtime, provider or session is opened by this command.
use anyhow::Result;
use std::{
    path::{Path, PathBuf},
    process::ExitCode,
};

#[derive(Debug, Default)]
pub struct Options {
    inputs: Vec<(String, PathBuf)>,
    json: bool,
    gate: bool,
}

pub fn parse(args: &[String]) -> Result<Options, String> {
    let mut options = Options::default();
    let usage = "用法 baiji eval <用例>=<文件> ... [--require-behavior] [--json]";
    for arg in args {
        match arg.as_str() {
            "--json" if !options.json => options.json = true,
            "--require-behavior" if !options.gate => options.gate = true,
            other if !other.starts_with('-') => {
                let (name, file) = other
                    .split_once('=')
                    .filter(|(n, f)| !n.is_empty() && !f.is_empty())
                    .ok_or(usage)?;
                options.inputs.push((name.to_string(), PathBuf::from(file)));
            }
            _ => return Err(usage.into()),
        }
    }
    if !(1..=128).contains(&options.inputs.len()) {
        return Err(usage.into());
    }
    Ok(options)
}

pub fn run(options: Options, root: &Path) -> Result<ExitCode> {
    let report = baiji_app::evaluation::evaluate(root, &options.inputs)?;
    if options.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        if !report.comparable {
            println!(
                "以下用例的次数或计划不一致，或缺少计划标识。请先核对样本。\n  {}",
                report.incomparable_cases.join(", ")
            );
        }
        for m in &report.models {
            let cost = m.cost.as_ref().map_or_else(
                || "未知".into(),
                |v| format!("{:.6} {}", v.estimated, v.currency),
            );
            println!(
                "{}/{}  验证 {}/{} ({:.1}%)  首次 {}  修复后 {}  行为通过 {}  待复核 {}",
                m.vendor,
                m.model,
                m.verified,
                m.runs,
                m.pass_rate * 100.,
                m.first_pass,
                m.repaired,
                m.behavior_verified,
                m.review_required
            );
            println!(
                "  P50 {} ms  P95 {} ms  Token {}  估算费用 {}  仅主模型用量 {} 次  估算用量 {} 次",
                m.median_ms, m.p95_ms, m.total_tokens, cost, m.main_only_runs, m.estimated_runs
            );
            for s in &m.samples {
                let result = if s.behavior_verified {
                    "行为通过"
                } else if s.verified {
                    "检查通过"
                } else if s.outcome == "completed" {
                    "缺少验证证据"
                } else {
                    s.outcome
                };
                println!(
                    "  {}  {}  {}/{}  {} ms  {} Token{}{}",
                    s.case,
                    result,
                    s.passed,
                    s.planned,
                    s.duration_ms,
                    s.tokens,
                    if s.review_required { "  待复核" } else { "" },
                    s.failure_kind.map_or(String::new(), |f| format!("  {f}"))
                );
            }
        }
        println!(
            "行为验收 {}",
            if report.meets_behavior_gate {
                "通过"
            } else {
                "未通过"
            }
        );
    }
    Ok(if options.gate && !report.meets_behavior_gate {
        ExitCode::from(3)
    } else {
        ExitCode::SUCCESS
    })
}
