//! Credential-free inspection of local files, before runtime construction.
use crate::cli::SkillsCommand;
use anyhow::{Context, Result};
use baiji_app::{AppConfig, skills};
use std::process::ExitCode;

pub fn run(command: SkillsCommand, json: bool, root: &std::path::Path) -> Result<ExitCode> {
    let path = AppConfig::default_path()?;
    let home = path.parent().context("missing data directory")?;
    let report = match skills::inspect(home, root) {
        Ok(report) => report,
        Err(_) if json => {
            println!("{}", serde_json::json!({"error":"invalid_settings"}));
            return Ok(ExitCode::FAILURE);
        }
        Err(e) => return Err(e),
    };
    let list = &report.skills;
    let show = |item: &skills::Summary| {
        println!(
            "{} · {:?} · {:?} · {}/SKILL.md",
            item.name, item.status, item.source, item.directory
        );
        if !item.description.is_empty() {
            println!("  {}", item.description);
        }
    };
    match command {
        SkillsCommand::Show(name) => {
            let Some(item) = list.items.iter().find(|i| i.name == name) else {
                if json {
                    println!("{}", serde_json::json!({"error":"unknown_skill"}));
                } else {
                    eprintln!("Unknown skill. Use baiji skills list.");
                }
                return Ok(ExitCode::FAILURE);
            };
            if json {
                println!("{}", serde_json::to_string_pretty(item)?);
            } else {
                show(item);
            }
        }
        SkillsCommand::List if json => println!("{}", serde_json::to_string_pretty(list)?),
        SkillsCommand::Doctor if json => println!("{}", serde_json::to_string_pretty(&report)?),
        _ => {
            println!(
                "Skills {} · {} active / {} installed · {} diagnostics",
                if list.enabled { "on" } else { "off" },
                list.items
                    .iter()
                    .filter(|i| i.status == skills::Status::Active)
                    .count(),
                list.items.len(),
                list.issues.len()
            );
            if matches!(command, SkillsCommand::List) {
                for item in &list.items {
                    show(item)
                }
            } else {
                for issue in &list.issues {
                    println!(
                        "{:?} · {} · {:?}",
                        issue.source, issue.directory, issue.problem
                    );
                }
                println!(
                    "MCP · {:?} · {}",
                    report.mcp.state,
                    report.mcp.servers.join(", ")
                );
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}
