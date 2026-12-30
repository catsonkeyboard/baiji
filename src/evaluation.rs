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
    delivery: bool,
    first_pass: bool,
    minimum_runs: Option<usize>,
    baselines: Vec<PathBuf>,
    fail_regression: bool,
    limits: baiji_app::evaluation::Limits,
}

pub fn parse(args: &[String]) -> Result<Options, String> {
    let mut options = Options::default();
    let usage = "用法 baiji eval <用例>=<文件> ... [--require-behavior] [--require-delivery] [--require-first-pass] [--min-runs N] [--json]";
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let mut next = || {
            args.next()
                .filter(|s| !s.starts_with('-') && !s.trim().is_empty())
                .ok_or(usage)
        };
        match arg.as_str() {
            "--baseline" if options.baselines.len() < 12 => options.baselines.push(next()?.into()),
            "--fail-on-regression" if !options.fail_regression => options.fail_regression = true,
            "--max-token-growth" if options.limits.token_growth_pct.is_none() => {
                options.limits.token_growth_pct = Some(next()?.parse().map_err(|_| usage)?)
            }
            "--max-time-growth" if options.limits.time_growth_pct.is_none() => {
                options.limits.time_growth_pct = Some(next()?.parse().map_err(|_| usage)?)
            }
            "--min-runs" if options.minimum_runs.is_none() => {
                let n = next()?.parse().map_err(|_| usage)?;
                if !(2..=128).contains(&n) {
                    return Err("--min-runs 要求每个用例提供 2 到 128 份结果".into());
                }
                options.minimum_runs = Some(n);
            }
            "--require-first-pass" if !options.first_pass => options.first_pass = true,
            "--require-delivery" if !options.delivery => options.delivery = true,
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
    if options.baselines.is_empty()
        && (options.fail_regression
            || options.limits.token_growth_pct.is_some()
            || options.limits.time_growth_pct.is_some())
    {
        return Err("退化检查需要 --baseline 指定历史评测报告".into());
    }
    Ok(options)
}

pub fn run(options: Options, root: &Path) -> Result<ExitCode> {
    let mut report = baiji_app::evaluation::evaluate_repeated(
        root,
        &options.inputs,
        options.minimum_runs.unwrap_or(2),
    )?;
    if !options.baselines.is_empty() {
        report.history = Some(baiji_app::evaluation::history(
            root,
            &options.baselines,
            &report,
            options.limits,
        )?);
    }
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
            let timing = &m.model_timing;
            if timing.measured > 0 {
                println!(
                    "  有计时记录 {}/{} · 模型等待 {} ms · 推理阶段 {} ms · 最长间隔 {} ms",
                    timing.measured, m.runs, timing.wait_ms, timing.reasoning_ms, timing.max_gap_ms
                );
                if !timing.timeout_inputs.is_empty() {
                    println!("    发生过超时的输入序号 {:?}", timing.timeout_inputs);
                }
            }
            let stats = &m.implementation;
            if stats.measured > 0 {
                println!(
                    "  首次实施通过 {}/{} · 读取 {} 次，重复 {} 次 · 编辑成功 {} 次，失败 {} 次 · 请求约省去 {} Token",
                    stats.clean_first_pass,
                    stats.measured,
                    stats.reads,
                    stats.repeated_reads,
                    stats.successful_edits,
                    stats.failed_edits,
                    stats.read_tokens_saved
                );
            }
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
                if let Some(c) = s.coding
                    && c.edit_failures.total() != 0
                {
                    let f = c.edit_failures;
                    let details = [
                        ("参数", f.arguments),
                        ("未匹配", f.not_found),
                        ("多处匹配", f.ambiguous),
                        ("冲突", f.conflict),
                        ("审查", f.review),
                        ("同组中止", f.group_aborted),
                        ("拒绝", f.denied),
                        ("中断", f.interrupted),
                        ("其他", f.other),
                    ]
                    .into_iter()
                    .filter(|(_, n)| *n > 0)
                    .map(|(label, n)| format!("{label} {n}"))
                    .collect::<Vec<_>>()
                    .join(" · ");
                    println!("    编辑失败 · {details}");
                }
            }
        }
        if let Some(n) = options.minimum_runs {
            println!("重复验收 · 每项至少 {n} 次");
            for r in &report.repetitions {
                let state = match r.outcome {
                    "passed" => "全部通过",
                    "mixed" => "结果不一致",
                    "insufficient" => "样本不足",
                    "incomparable" => "无法比较",
                    _ => "未通过",
                };
                println!(
                    "  {}/{} {} · {}/{} · {state}",
                    r.vendor, r.model, r.case, r.passed, r.runs
                );
                if !r.failed_inputs.is_empty() {
                    println!("    待复查的输入序号 {:?}", r.failed_inputs);
                }
            }
        }
        if let Some(history) = &report.history {
            println!("历史趋势（从早到晚，最后一项为本次）");
            for row in &history.cases {
                let values = row
                    .points
                    .iter()
                    .map(|p| {
                        p.as_ref().map_or("—".to_owned(), |p| {
                            format!(
                                "{}/{} · {} Token · {} ms",
                                p.verified, p.runs, p.total_tokens, p.median_ms
                            )
                        })
                    })
                    .collect::<Vec<_>>()
                    .join(" → ");
                println!("  {}/{} {}  {values}", row.vendor, row.model, row.case);
                if let Some(reason) = row.mismatch {
                    println!("    无法比较 · {reason}");
                }
                if !row.regressions.is_empty() {
                    println!("    退化 · {}", row.regressions.join(", "));
                }
            }
        }
        if options.first_pass {
            println!(
                "首次实施验收 {}",
                if report.meets_first_pass_gate {
                    "通过"
                } else {
                    "未通过"
                }
            );
        }
        if options.delivery || report.models.iter().any(|m| m.delivery_verified > 0) {
            println!(
                "分阶段交付验收 {}",
                if report.meets_delivery_gate {
                    "通过"
                } else {
                    "未通过"
                }
            );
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
    Ok(
        if options.fail_regression
            && report
                .history
                .as_ref()
                .is_some_and(|h| h.regressed || !h.comparable)
        {
            ExitCode::from(4)
        } else if (options.gate && !report.meets_behavior_gate)
            || (options.minimum_runs.is_some() && !report.meets_repeat_gate)
            || (options.first_pass && !report.meets_first_pass_gate)
            || (options.delivery && !report.meets_delivery_gate)
        {
            ExitCode::from(3)
        } else {
            ExitCode::SUCCESS
        },
    )
}
