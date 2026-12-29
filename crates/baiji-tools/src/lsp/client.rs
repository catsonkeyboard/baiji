use super::*;
use document::{Document, Encoding};
use serde_json::{Value, json};
use std::{collections::VecDeque, process::Stdio};
use tokio::{
    process::{Child, Command},
    time::{Instant, sleep, timeout},
};
use wire::{Reports, Wire};

fn paths(root: &Path) -> Vec<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .filter(|p| p.is_absolute() && p.canonicalize().is_ok_and(|v| !v.starts_with(root)))
        .collect()
}
fn executable(root: &Path, p: &Path) -> bool {
    if !p.is_absolute()
        || p.starts_with(root)
        || !p.canonicalize().is_ok_and(|v| !v.starts_with(root))
    {
        return false;
    }
    let Ok(meta) = p.metadata() else { return false };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    meta.is_file()
}
pub(super) fn resolve(root: &Path, cfg: &Settings, language: Language) -> Result<CommandSpec> {
    if let Some(spec) = cfg.servers.get(&language) {
        return executable(root, &spec.command)
            .then(|| spec.clone())
            .ok_or(Error::Unavailable);
    }
    let dirs = paths(root);
    for &name in language.presets() {
        for dir in &dirs {
            let command = dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
            // rustup dispatches by argv[0], so keep the original filename.
            if executable(root, &command) {
                // Native TypeScript ships an LSP under tsc. Older tsc
                // distributions use tsserver.js and need the Node adapter.
                if name == "tsc"
                    && !command.canonicalize().is_ok_and(|exe| {
                        exe.parent().and_then(Path::parent).is_some_and(|pkg| {
                            pkg.join("lib/getExePath.js").is_file()
                                && !pkg.join("lib/tsserver.js").is_file()
                        })
                    })
                {
                    continue;
                }
                let args = if matches!(name, "tsgo" | "tsc") {
                    vec!["--lsp".into(), "--stdio".into()]
                } else if name.ends_with("-langserver") || name == "typescript-language-server" {
                    vec!["--stdio".into()]
                } else {
                    vec![]
                };
                return Ok(CommandSpec { command, args });
            }
        }
    }
    Err(Error::Unavailable)
}

struct Open {
    doc: Document,
    version: i64,
    reports: Reports,
}
pub(super) struct Client {
    child: Child,
    #[cfg(unix)]
    group: Option<u32>,
    _data: Option<tempfile::TempDir>,
    wire: Wire,
    root: PathBuf,
    capabilities: Value,
    encoding: Encoding,
    wait: Duration,
    opened: VecDeque<Open>,
    version: i64,
}
impl Drop for Client {
    fn drop(&mut self) {
        self.stop_group();
    }
}
impl Client {
    fn stop_group(&mut self) {
        #[cfg(unix)]
        if let Some(group) = self.group.take() {
            // SAFETY: the process group was created exclusively for this client.
            unsafe {
                libc::killpg(group as libc::pid_t, libc::SIGKILL);
            }
        }
    }
    pub fn alive(&mut self) -> bool {
        match self.child.try_wait() {
            Ok(None) => self.wire.alive(),
            Ok(Some(_)) => {
                // Do not retain a reaped process ID for a future group signal.
                self.stop_group();
                false
            }
            Err(_) => false,
        }
    }
    pub fn documents(&self) -> usize {
        self.opened.len()
    }
    pub async fn start(root: &Path, cfg: &Settings, language: Language) -> Result<Self> {
        let spec = resolve(root, cfg, language)?;
        let mut cmd = Command::new(&spec.command);
        cmd.args(&spec.args).current_dir(root).env_clear();
        for name in [
            "HOME",
            "USER",
            "LANG",
            "LC_ALL",
            "TMPDIR",
            "TEMP",
            "TMP",
            "SystemRoot",
            "USERPROFILE",
            "LOCALAPPDATA",
            "JAVA_HOME",
            "CARGO_HOME",
            "RUSTUP_HOME",
            "RUSTUP_TOOLCHAIN",
            "CARGO_NET_OFFLINE",
        ] {
            if let Some(v) = std::env::var_os(name) {
                cmd.env(name, v);
            }
        }
        cmd.env(
            "PATH",
            std::env::join_paths(paths(root)).map_err(|_| Error::Config)?,
        );
        let data = if language == Language::Java && !cfg.servers.contains_key(&language) {
            let dir = tempfile::tempdir().map_err(|_| Error::Unavailable)?;
            cmd.arg("-data").arg(dir.path());
            Some(dir)
        } else {
            None
        };
        let uri = reqwest::Url::from_directory_path(root)
            .map_err(|_| Error::Path)?
            .to_string();
        let folder = json!({"uri":uri,"name":root.file_name().and_then(|s|s.to_str()).unwrap_or("workspace")});
        let settings = json!({"rust-analyzer":{"cargo":{"buildScripts":{"enable":false}},"procMacro":{"enable":false}},
            "java":{"import":{"maven":{"enabled":false},"gradle":{"enabled":false}}}});
        #[cfg(unix)]
        cmd.process_group(0);
        let mut child = cmd
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| Error::Unavailable)?;
        let wire = Wire::new(
            child.stdin.take().unwrap(),
            child.stdout.take().unwrap(),
            folder.clone(),
            settings.clone(),
        );
        let mut client = Self {
            #[cfg(unix)]
            group: child.id(),
            child,
            _data: data,
            wire,
            root: root.to_owned(),
            capabilities: Value::Null,
            encoding: Encoding::Utf16,
            wait: Duration::from_millis(cfg.diagnostics_wait_ms),
            opened: VecDeque::new(),
            version: 0,
        };
        let params = json!({
            "processId":std::process::id(),"rootUri":uri,"rootPath":root,"workspaceFolders":[folder],
            "clientInfo":{"name":"baiji"},
            "initializationOptions":{"settings":settings},
            "capabilities":{
                "window":{"workDoneProgress":true},
                "general":{"positionEncodings":["utf-16","utf-8","utf-32"]},
                "workspace":{"diagnostics":{"refreshSupport":true},"configuration":true,"workspaceFolders":true,"applyEdit":false},
                "textDocument":{"synchronization":{"didSave":true},"definition":{"linkSupport":true},"typeDefinition":{"linkSupport":true},
                    "references":{},"hover":{"contentFormat":["plaintext","markdown"]},"signatureHelp":{},
                    "publishDiagnostics":{"versionSupport":true},"diagnostic":{}}
            }
        });
        timeout(Duration::from_secs(cfg.timeout_secs), async {
            let mut answer = client.wire.call("initialize", params).await?;
            if !answer["capabilities"].is_object() {
                return Err(Error::Protocol);
            }
            client.capabilities = answer["capabilities"].take();
            client.encoding = match client.capabilities["positionEncoding"].as_str() {
                Some("utf-8") => Encoding::Utf8,
                Some("utf-32") => Encoding::Utf32,
                Some("utf-16") | None => Encoding::Utf16,
                _ => return Err(Error::Unsupported),
            };
            client.wire.notify("initialized", json!({})).await?;
            client
                .wire
                .notify(
                    "workspace/didChangeConfiguration",
                    json!({"settings":settings}),
                )
                .await
        })
        .await
        .map_err(|_| Error::Timeout)??;
        Ok(client)
    }
    pub async fn shutdown(&mut self) {
        let _ = timeout(Duration::from_secs(2), async {
            let _ = self.wire.call("shutdown", Value::Null).await;
            let _ = self.wire.notify("exit", Value::Null).await;
            let _ = self.child.wait().await;
            self.stop_group();
        })
        .await;
    }

    async fn close(&mut self, uri: &str) -> Result<()> {
        self.wire.inbox.close(uri);
        self.wire
            .notify("textDocument/didClose", json!({"textDocument":{"uri":uri}}))
            .await
    }
    async fn sync(&mut self, doc: Document) -> Result<()> {
        let mut old = self
            .opened
            .iter()
            .position(|d| d.doc.uri == doc.uri)
            .and_then(|i| self.opened.remove(i));
        if old.as_ref().is_some_and(|o| o.doc.text == doc.text) {
            self.opened.push_back(old.unwrap());
            return Ok(());
        }
        if self.opened.len() >= 16 {
            let first = self.opened.pop_front().unwrap();
            self.close(&first.doc.uri).await?;
        }
        let sync = &self.capabilities["textDocumentSync"];
        let kind = sync
            .as_u64()
            .or_else(|| sync["change"].as_u64())
            .unwrap_or(1);
        let save = sync["save"].clone();
        if kind == 0
            && let Some(previous) = old.take()
        {
            self.close(&previous.doc.uri).await?;
        }
        self.version += 1;
        let version = self.version;
        let reports = self.wire.inbox.open(&doc.uri, version);
        if let Some(prev) = old {
            let mut patch = json!({"text":doc.text});
            if kind == 2 {
                patch["range"] = full_range(&prev.doc.text, self.encoding);
            }
            self.wire.notify("textDocument/didChange",json!({"textDocument":{"uri":doc.uri,"version":version},"contentChanges":[patch]})).await?;
            if save == true || save.is_object() {
                let mut params = json!({"textDocument":{"uri":doc.uri}});
                if save["includeText"] == true {
                    params["text"] = json!(doc.text);
                }
                self.wire.notify("textDocument/didSave", params).await?;
            }
        } else {
            self.wire.notify("textDocument/didOpen",json!({"textDocument":{"uri":doc.uri,"languageId":doc.language_id,"version":version,"text":doc.text}})).await?;
        }
        self.opened.push_back(Open {
            doc,
            version,
            reports,
        });
        Ok(())
    }

    async fn diagnostics(&mut self, doc: &Document, report: &mut Report) -> Result<()> {
        let provider = &self.capabilities["diagnosticProvider"];
        if provider.is_object() || provider == true {
            let mut params = json!({"textDocument":{"uri":doc.uri}});
            if let Some(id) = provider.get("identifier") {
                params["identifier"] = id.clone();
            }
            // In particular rust-analyzer can answer with an empty report
            // before cargo check. Wait for active indexing/check progress
            // within the configured budget before asking for a snapshot.
            let deadline = Instant::now() + self.wait;
            let mut quiet = 0;
            while quiet < 4 && Instant::now() < deadline {
                sleep(Duration::from_millis(100)).await;
                if !self.wire.alive() {
                    return Err(Error::Stopped);
                }
                if self.wire.busy() {
                    quiet = 0
                } else {
                    quiet += 1
                }
            }
            if self.wire.busy() {
                report.pending = true;
                return Ok(());
            }
            match self.wire.call("textDocument/diagnostic", params).await {
                Ok(value) if value["items"].is_array() => {
                    report.pulled = true;
                    return report.parse(&self.root, doc, &value["items"], self.encoding);
                }
                Ok(_) | Err(Error::Unsupported | Error::Changed) => {}
                Err(e) => return Err(e),
            }
        }
        let mut rx = self.opened.back().unwrap().reports.clone();
        let deadline = Instant::now() + self.wait;
        loop {
            let available = rx.borrow_and_update().clone();
            let remaining = deadline.saturating_duration_since(Instant::now());
            let pause = if available.is_some() {
                remaining.min(Duration::from_millis(350))
            } else {
                remaining.min(Duration::from_millis(100))
            };
            if !self.alive() {
                return Err(Error::Stopped);
            }
            if !remaining.is_zero() && timeout(pause, rx.changed()).await.is_ok() {
                continue;
            }
            if let Some(p) = available {
                report.versioned = p.versioned;
                report.parse(&self.root, doc, &p.items, self.encoding)?;
                report.omitted += p.omitted;
                return Ok(());
            }
            if Instant::now() >= deadline {
                report.pending = true;
                return Ok(());
            }
        }
    }
    pub async fn query(&mut self, q: &Query, doc: &Document) -> Result<Report> {
        let cold = self.opened.is_empty();
        // Refresh previously opened files too: a change to a dependency can
        // invalidate navigation even if the current source hasn't changed.
        let others: Vec<_> = self
            .opened
            .iter()
            .filter(|o| o.doc.uri != doc.uri)
            .map(|o| o.doc.path.clone())
            .collect();
        for path in others {
            if let Ok(other) = document::load(&self.root, &path) {
                self.sync(other).await?;
            } else if let Some(i) = self.opened.iter().position(|o| o.doc.path == path) {
                let old = self.opened.remove(i).unwrap();
                self.close(&old.doc.uri).await?;
            }
        }
        self.sync(doc.clone()).await?;
        let mut report = Report::new(q, doc, self.opened.back().unwrap().version)?;
        let (method, capability) = match q.action {
            Action::Definition => ("textDocument/definition", "definitionProvider"),
            Action::References => ("textDocument/references", "referencesProvider"),
            Action::Hover => ("textDocument/hover", "hoverProvider"),
            Action::Type => ("textDocument/typeDefinition", "typeDefinitionProvider"),
            Action::Signature => ("textDocument/signatureHelp", "signatureHelpProvider"),
            Action::Diagnostics => {
                self.diagnostics(doc, &mut report).await?;
                if report.language == Language::Python
                    && report.diagnostics.is_empty()
                    && !report.pending
                {
                    report.python_syntax(doc);
                }
                return Ok(report);
            }
        };
        if self.capabilities[capability] == false {
            return Err(Error::Unsupported);
        }
        let mut params = json!({"textDocument":{"uri":doc.uri},"position":doc.position(q.line,q.column,self.encoding)?});
        if q.action == Action::References {
            params["context"] = json!({"includeDeclaration":true});
        }
        let start = Instant::now();
        loop {
            let retry = start.elapsed() < Duration::from_secs(if cold { 4 } else { 1 });
            match self.wire.call(method, params.clone()).await {
                Ok(v)
                    if cold
                        && retry
                        && (v.is_null() || v.as_array().is_some_and(Vec::is_empty)) => {}
                Ok(v) => {
                    report.parse(&self.root, doc, &v, self.encoding)?;
                    return Ok(report);
                }
                Err(Error::Changed) if retry => {}
                Err(e) => return Err(e),
            }
            sleep(Duration::from_millis(250)).await;
        }
    }
}

pub(super) fn full_range(previous: &str, encoding: Encoding) -> Value {
    let mut lines = previous.split('\n');
    let last = lines.next_back().unwrap_or("");
    json!({"start":{"line":0,"character":0},"end":{"line":lines.count(),"character":encoding.units(last)}})
}
