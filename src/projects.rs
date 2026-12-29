//! Local project list. These commands never prepare a provider or start MCP.
use crate::cli::ProjectsCommand;
use anyhow::{Context, Result};
use baiji_app::{
    AppConfig,
    projects::{self, Edit, Store},
};
use std::{path::Path, process::ExitCode};

pub fn run(command: ProjectsCommand, json: bool, root: &Path) -> Result<ExitCode> {
    let config = AppConfig::default_path()?;
    let store = Store::new(config.parent().context("missing data directory")?);
    let inspect = || -> Result<Vec<projects::Project>> {
        if let ProjectsCommand::Edit(op, input) = command {
            let raw = root.join(&input);
            // An unavailable entry can still be forgotten. Never silently
            // follow a replacement link to remove a different entry.
            let path = if matches!(op, Edit::Forget | Edit::Pin(false))
                && store.list(root)?.iter().any(|p| p.path == raw)
            {
                raw
            } else {
                projects::directory(root, input.as_ref())?
            };
            store.edit(&path, op)?;
        }
        store.list(root).map_err(Into::into)
    };
    match inspect() {
        Ok(rows) if json => println!("{}", serde_json::to_string_pretty(&rows)?),
        Ok(rows) => {
            if rows.is_empty() {
                println!("No recent projects.");
            }
            for p in rows {
                println!(
                    "{} {} {}{}",
                    if p.current { "›" } else { " " },
                    if p.pinned { "★" } else { " " },
                    p.path.display(),
                    if p.available { "" } else { " (unavailable)" }
                );
            }
        }
        Err(_) if json => {
            println!("{}", serde_json::json!({"error":"project_unavailable"}));
            return Ok(ExitCode::FAILURE);
        }
        Err(e) => return Err(e),
    }
    Ok(ExitCode::SUCCESS)
}
