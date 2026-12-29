//! Workspace-scoped LSP over stdio. Nothing is spawned by discovery. Only a
//! local command or explicit global workspace trust can start a server.
mod client;
mod document;
mod protocol;
#[cfg(test)]
mod tests;
mod tool;
mod wire;

use client::Client;
pub use document::excerpt;
pub use protocol::{Diagnostic, Location, Report};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
    time::Duration,
};
use tokio::sync::Mutex;
pub use tool::LspTool;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    Rust,
    Java,
    TypeScript,
    Python,
}
impl Language {
    pub const ALL: [Self; 4] = [Self::Rust, Self::Java, Self::TypeScript, Self::Python];
    pub fn name(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Java => "java",
            Self::TypeScript => "typescript",
            Self::Python => "python",
        }
    }
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "rs" | "rust" => Some(Self::Rust),
            "java" => Some(Self::Java),
            "ts" | "tsx" | "typescript" => Some(Self::TypeScript),
            "py" | "python" => Some(Self::Python),
            _ => None,
        }
    }
    pub fn detect(path: &str) -> Option<Self> {
        match Path::new(path).extension()?.to_str()? {
            "rs" => Some(Self::Rust),
            "java" => Some(Self::Java),
            "ts" | "tsx" | "mts" | "cts" => Some(Self::TypeScript),
            "py" | "pyi" => Some(Self::Python),
            _ => None,
        }
    }
    fn presets(self) -> &'static [&'static str] {
        match self {
            Self::Rust => &["rust-analyzer"],
            Self::Java => &["jdtls"],
            Self::TypeScript => &["tsgo", "tsc", "typescript-language-server"],
            Self::Python => &["pyright-langserver", "basedpyright-langserver", "pylsp"],
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CommandSpec {
    pub command: PathBuf,
    #[serde(default)]
    pub args: Vec<String>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub enabled: bool,
    pub auto_diagnostics: bool,
    pub trusted_projects: Vec<PathBuf>,
    pub timeout_secs: u64,
    pub diagnostics_wait_ms: u64,
    pub servers: BTreeMap<Language, CommandSpec>,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            auto_diagnostics: true,
            trusted_projects: vec![],
            timeout_secs: 45,
            diagnostics_wait_ms: 3000,
            servers: BTreeMap::new(),
        }
    }
}
impl Settings {
    pub fn validate(&self) -> Result<()> {
        if !(1..=120).contains(&self.timeout_secs)
            || !(100..=30000).contains(&self.diagnostics_wait_ms)
            || self.trusted_projects.iter().any(|p| !p.is_absolute())
            || self.servers.values().any(|s| {
                !s.command.is_absolute()
                    || s.args.len() > 64
                    || s.args.iter().any(|a| a.len() > 4096 || a.contains('\0'))
            })
        {
            return Err(Error::Config);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Definition,
    References,
    Type,
    Hover,
    Signature,
    Diagnostics,
}
impl Action {
    pub fn parse(action: &str) -> Option<Self> {
        Some(match action {
            "definition" | "def" => Self::Definition,
            "references" | "refs" => Self::References,
            "type" | "typeDefinition" => Self::Type,
            "hover" | "doc" => Self::Hover,
            "signature" => Self::Signature,
            "diagnostics" | "check" => Self::Diagnostics,
            _ => return None,
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Definition => "definition",
            Self::References => "references",
            Self::Type => "type",
            Self::Hover => "hover",
            Self::Signature => "signature",
            Self::Diagnostics => "diagnostics",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Query {
    pub action: Action,
    pub path: String,
    pub line: usize,
    pub column: usize,
}
impl Query {
    pub fn new(action: Action, path: &str, line: usize, column: usize) -> Result<Self> {
        let path = path.trim().strip_prefix('@').unwrap_or(path.trim());
        let path = path
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(path);
        if path.is_empty() || line == 0 || column == 0 {
            return Err(Error::Arguments);
        }
        if Language::detect(path).is_none() {
            return Err(Error::Language);
        }
        Ok(Self {
            action,
            path: path.into(),
            line,
            column,
        })
    }
    pub fn parse(action: &str, tail: &str) -> Result<Self> {
        let action = Action::parse(action).ok_or(Error::Arguments)?;
        if action == Action::Diagnostics {
            return Self::new(action, tail, 1, 1);
        }
        let mut parts = tail.rsplitn(3, ':');
        let col = parts
            .next()
            .and_then(|s| s.parse().ok())
            .ok_or(Error::Arguments)?;
        let line = parts
            .next()
            .and_then(|s| s.parse().ok())
            .ok_or(Error::Arguments)?;
        Self::new(action, parts.next().ok_or(Error::Arguments)?, line, col)
    }
    pub fn language(&self) -> Result<Language> {
        Language::detect(&self.path).ok_or(Error::Language)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Error {
    Arguments,
    Config,
    Disabled,
    Untrusted,
    Language,
    Unavailable,
    Path,
    Position,
    Unsupported,
    Timeout,
    Protocol,
    Stopped,
    Request,
    Changed,
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Arguments => {
                "Expected an LSP action and file:line:column, or diagnostics <file>."
            }
            Self::Config => "Invalid global LSP settings.",
            Self::Disabled => "Language servers are disabled.",
            Self::Untrusted => {
                "Start the server locally or explicitly trust the workspace in global LSP settings."
            }
            Self::Language => "Supported files are Rust, Java, TypeScript/TSX and Python.",
            Self::Unavailable => "Language server not found or could not start.",
            Self::Path => "Use a regular UTF-8 source file inside this workspace (up to 1 MiB).",
            Self::Position => "Line or column falls outside this document.",
            Self::Unsupported => "This language server does not support the requested action.",
            Self::Timeout => "Language server timed out.",
            Self::Protocol => "Invalid response from language server.",
            Self::Stopped => "Language server exited. Retry to start a fresh instance.",
            Self::Request => "Language server rejected the request.",
            Self::Changed => "File changed while querying. Refresh to try again.",
        })
    }
}
impl std::error::Error for Error {}
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Serialize, Debug)]
pub struct Status {
    pub language: Language,
    pub server: String,
    pub installed: bool,
    pub running: bool,
    pub automatic: bool,
    pub enabled: bool,
    pub busy: bool,
    pub documents: usize,
}

#[derive(Default)]
struct Slot {
    client: Mutex<Option<Client>>,
    // 0 inherits the global allowlist, 1 was started explicitly, 2 was stopped.
    permission: AtomicU8,
}
#[derive(Clone)]
pub struct Manager(Arc<Inner>);
struct Inner {
    root: PathBuf,
    settings: Settings,
    slots: BTreeMap<Language, Slot>,
    trusted: bool,
}
impl std::fmt::Debug for Manager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LspManager").finish_non_exhaustive()
    }
}
impl Manager {
    pub fn new(root: &Path, mut settings: Settings) -> Result<Self> {
        settings.validate()?;
        if std::env::var("BAIJI_LSP").is_ok_and(|s| {
            matches!(
                s.to_ascii_lowercase().as_str(),
                "off" | "0" | "false" | "no"
            )
        }) {
            settings.enabled = false;
        }
        let root = root.canonicalize().map_err(|_| Error::Path)?;
        if !root.is_dir() {
            return Err(Error::Path);
        }
        let trusted = settings
            .trusted_projects
            .iter()
            .any(|p| p.canonicalize().is_ok_and(|v| v == root));
        let slots = Language::ALL
            .into_iter()
            .map(|l| (l, Slot::default()))
            .collect();
        Ok(Self(Arc::new(Inner {
            root,
            settings,
            slots,
            trusted,
        })))
    }
    pub fn enabled(&self) -> bool {
        self.0.settings.enabled
    }
    pub fn automatic(&self, lang: Language) -> bool {
        self.enabled()
            && match self.0.slots[&lang].permission.load(Ordering::Acquire) {
                1 => true,
                2 => false,
                _ => self.0.trusted,
            }
    }
    pub fn status(&self, lang: Language) -> Status {
        let slot = &self.0.slots[&lang];
        let cmd = client::resolve(&self.0.root, &self.0.settings, lang);
        let mut state = slot.client.try_lock().ok();
        let busy = state.is_none();
        let client = state.as_deref_mut().and_then(Option::as_mut);
        let documents = client.as_ref().map_or(0, |c| c.documents());
        let running = client.is_some_and(|c| c.alive());
        let server = cmd
            .as_ref()
            .ok()
            .and_then(|s| s.command.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or(if lang == Language::TypeScript {
                "typescript-language-server"
            } else {
                lang.presets()[0]
            })
            .chars()
            .filter(|c| !c.is_control())
            .take(100)
            .collect();
        Status {
            language: lang,
            server,
            installed: cmd.is_ok(),
            running,
            automatic: self.automatic(lang),
            enabled: self.enabled(),
            busy,
            documents,
        }
    }
    pub fn statuses(&self) -> Vec<Status> {
        Language::ALL
            .into_iter()
            .map(|lang| self.status(lang))
            .collect()
    }
    pub async fn start(&self, lang: Language, restart: bool) -> Result<()> {
        if !self.enabled() {
            return Err(Error::Disabled);
        }
        let slot = &self.0.slots[&lang];
        let mut active = slot.client.lock().await;
        if !restart && active.as_mut().is_some_and(|c| c.alive()) {
            slot.permission.store(1, Ordering::Release);
            return Ok(());
        }
        if let Some(mut client) = active.take() {
            client.shutdown().await;
        }
        *active = Some(Client::start(&self.0.root, &self.0.settings, lang).await?);
        slot.permission.store(1, Ordering::Release);
        Ok(())
    }
    pub async fn stop(&self, lang: Language) {
        let slot = &self.0.slots[&lang];
        slot.permission.store(2, Ordering::Release);
        if let Some(mut client) = slot.client.lock().await.take() {
            client.shutdown().await;
        }
    }
    pub async fn shutdown(&self) {
        futures::future::join_all(Language::ALL.into_iter().map(|lang| self.stop(lang))).await;
    }
    pub async fn query(&self, request: &Query, explicit: bool) -> Result<Report> {
        let language = request.language()?;
        if !self.enabled() {
            return Err(Error::Disabled);
        }
        if !explicit && !self.automatic(language) {
            return Err(Error::Untrusted);
        }
        let slot = &self.0.slots[&language];
        let mut active = slot.client.lock().await;
        if !explicit && !self.automatic(language) {
            return Err(Error::Untrusted);
        }
        let root = &self.0.root;
        let doc = document::load(root, &request.path)?;
        doc.position(request.line, request.column, document::Encoding::Utf16)?;
        // A cancelled or timed-out exchange drops its owned client. No late
        // response can satisfy a subsequent request on a different process.
        let mut client = if active.as_mut().is_some_and(Client::alive) {
            active.take().unwrap()
        } else {
            active.take();
            Client::start(root, &self.0.settings, language).await?
        };
        if explicit {
            slot.permission.store(1, Ordering::Release);
        }
        let result = tokio::time::timeout(
            Duration::from_secs(self.0.settings.timeout_secs),
            client.query(request, &doc),
        )
        .await
        .map_err(|_| Error::Timeout)?;
        if !matches!(
            result,
            Err(Error::Protocol | Error::Stopped | Error::Timeout)
        ) {
            *active = Some(client);
        }
        if result.is_ok() && document::load(root, &request.path)?.text != doc.text {
            return Err(Error::Changed);
        }
        result
    }
    pub async fn after_edit(&self, path: &str) -> Option<String> {
        let lang = Language::detect(path)?;
        if !self.0.settings.auto_diagnostics || !self.automatic(lang) {
            return None;
        }
        let request = Query::new(Action::Diagnostics, path, 1, 1).ok()?;
        Some(match self.query(&request, false).await {
            Ok(report) => report.feedback(),
            Err(e) => format!("[LSP] Diagnostics unavailable: {e}"),
        })
    }
}
