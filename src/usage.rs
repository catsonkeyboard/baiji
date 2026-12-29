//! Read-only usage reports. Never prepare models, sessions or servers here.
use anyhow::{Context, Result};
use baiji_app::{
    AppConfig,
    usage::{self, Budget, Group, Period, Query, Totals},
};
use std::{collections::BTreeSet, path::Path, process::ExitCode};

pub fn parse(args: &[String]) -> Result<(Query, bool), String> {
    let mut q = Query::default();
    let mut json = false;
    let mut flags = BTreeSet::new();
    let mut args = args.iter().peekable();
    if let Some(s) = args.peek()
        && !s.starts_with('-')
    {
        q.group = Group::parse(s).ok_or("未知用量分组，请查看 baiji usage --help")?;
        q.all_projects = q.group == Group::Project;
        args.next();
    }
    while let Some(flag) = args.next() {
        if !flags.insert(flag.as_str()) {
            return Err("用量查询选项重复".into());
        }
        let mut value = || {
            args.next()
                .filter(|s| {
                    !s.trim().is_empty() && !s.starts_with('-') && !s.chars().any(char::is_control)
                })
                .cloned()
                .ok_or("用量查询缺少有效参数")
        };
        match flag.as_str() {
            "--json" => json = true,
            "--all-projects" => q.all_projects = true,
            "--period" => {
                q.period = Period::parse(&value()?).ok_or("周期仅支持 today、week、month、all")?
            }
            "--from" => q.from = Some(value()?),
            "--to" => q.to = Some(value()?),
            "--model" => q.model = Some(value()?),
            "--session" => q.session = Some(value()?),
            "--vendor" => {
                q.vendor = Some(
                    baiji_ai::find_vendor(&value()?)
                        .ok_or("未知供应商")?
                        .id
                        .to_owned(),
                )
            }
            _ => return Err("用量查询选项错误，请查看 baiji usage --help".into()),
        }
    }
    if flags.contains("--period") && (q.from.is_some() || q.to.is_some()) {
        return Err("日期范围与 --period 不能同时使用".into());
    }
    q.validate().map_err(|e| e.to_string())?;
    Ok((q, json))
}

pub fn budget_line(b: &Budget, currency: &str) -> String {
    let unit = if b.metric == "cost" {
        currency
    } else {
        "tokens"
    };
    format!(
        "{} · {} / {} {} ({:.1}%) · {:?}{}",
        b.period,
        b.used,
        b.limit,
        unit,
        b.percent,
        b.level,
        if b.incomplete { " · incomplete" } else { "" }
    )
}

fn line(t: &Totals, currency: &str) -> String {
    format!(
        "{} requests · {} tokens ({} in / {} out) · {} tools · {} saved · {} · {} unpriced",
        t.requests,
        t.total_tokens,
        t.input_tokens,
        t.output_tokens,
        t.tool_calls,
        t.tool_tokens_saved.saturating_add(t.context_tokens_saved),
        t.cost_text(currency),
        t.unpriced_requests
    )
}

pub fn run(q: &Query, json: bool, root: &Path) -> Result<ExitCode> {
    let path = AppConfig::default_path()?;
    let home = path.parent().context("missing data directory")?;
    let report = match usage::inspect(home, root, q) {
        Ok(report) => report,
        Err(e) if json => {
            println!("{}", serde_json::json!({"error":e.to_string()}));
            return Ok(ExitCode::FAILURE);
        }
        Err(e) => return Err(e.into()),
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(ExitCode::SUCCESS);
    }
    let scope = if report.all_projects {
        "all projects"
    } else {
        "current project"
    };
    println!(
        "Usage · {scope} · {} – {} UTC",
        report.from.as_deref().unwrap_or("all"),
        report.to
    );
    if !report.enabled {
        println!("Recording disabled");
    }
    let t = &report.totals;
    println!("{}", line(t, &report.currency));
    println!(
        "Cache {} read / {} write · {} estimated requests · {} failed tools",
        t.cache_read_tokens, t.cache_write_tokens, t.estimated_requests, t.failed_tools
    );
    println!(
        "Saved ~{} tool tokens ({} bytes) · ~{} context tokens",
        t.tool_tokens_saved, t.bytes_saved, t.context_tokens_saved
    );
    for row in &report.rows {
        println!("{}  {}", row.key, line(&row.totals, &report.currency));
    }
    if !report.budgets.is_empty() {
        println!(
            "Current budgets · {:?} · warn at {}%",
            report.budget_scope, report.warn_percent
        );
        for budget in &report.budgets {
            println!("{}", budget_line(budget, &report.currency));
        }
    } else if q.group == Group::Budget {
        println!("No budgets configured.");
    }
    if report.omitted > 0 || report.skipped > 0 {
        println!(
            "{} groups omitted · {} invalid records skipped",
            report.omitted, report.skipped
        );
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn usage_rejects_ambiguous_ranges_and_duplicate_flags() {
        for raw in [
            "date --from 2027-02-29",
            "--from 2027-04-01 --to 2027-03-01",
            "vendor --period week --to 2027-01-01",
            "--json --json",
            "session --session",
            "--model --json",
            "currency",
            "--yes",
        ] {
            assert!(
                parse(
                    &raw.split_whitespace()
                        .map(str::to_owned)
                        .collect::<Vec<_>>()
                )
                .is_err(),
                "{raw}"
            );
        }
    }
}
