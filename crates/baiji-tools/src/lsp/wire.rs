//! Single-flight JSON-RPC. A dedicated reader services server requests even
//! while idle, and never forwards arbitrary logs or stderr to the model.
use super::*;
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Mutex as SyncMutex};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, ChildStdout},
    sync::{mpsc, watch},
    task::JoinHandle,
};

pub(super) async fn read(reader: &mut (impl AsyncBufRead + Unpin)) -> Result<Value> {
    let mut headers = Vec::new();
    let mut size = None;
    let mut start = 0;
    loop {
        let buf = reader.fill_buf().await.map_err(|_| Error::Stopped)?;
        if buf.is_empty() {
            return Err(Error::Stopped);
        }
        let n = buf
            .iter()
            .position(|&c| c == b'\n')
            .map_or(buf.len(), |i| i + 1);
        if headers.len() + n > 8192 {
            return Err(Error::Protocol);
        }
        headers.extend_from_slice(&buf[..n]);
        reader.consume(n);
        if !headers.ends_with(b"\n") {
            continue;
        }
        let line = std::str::from_utf8(&headers[start..])
            .map_err(|_| Error::Protocol)?
            .trim();
        if line.is_empty() {
            break;
        }
        let (key, value) = line.split_once(':').ok_or(Error::Protocol)?;
        if key.eq_ignore_ascii_case("content-length") {
            if size.is_some() {
                return Err(Error::Protocol);
            }
            size = Some(value.trim().parse::<usize>().map_err(|_| Error::Protocol)?);
        }
        start = headers.len();
    }
    let mut body = vec![
        0;
        size.filter(|n| (1..=8 * 1024 * 1024).contains(n))
            .ok_or(Error::Protocol)?
    ];
    reader
        .read_exact(&mut body)
        .await
        .map_err(|_| Error::Stopped)?;
    serde_json::from_slice(&body).map_err(|_| Error::Protocol)
}

type Writer = Arc<Mutex<ChildStdin>>;
async fn send(writer: &Writer, v: Value) -> Result<()> {
    let body = serde_json::to_vec(&v).map_err(|_| Error::Protocol)?;
    let mut out = writer.lock().await;
    out.write_all(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes())
        .await
        .map_err(|_| Error::Stopped)?;
    out.write_all(&body).await.map_err(|_| Error::Stopped)?;
    out.flush().await.map_err(|_| Error::Stopped)
}

pub(super) struct Publication {
    pub items: Value,
    pub versioned: bool,
    pub omitted: usize,
}
pub(super) type Reports = watch::Receiver<Option<Arc<Publication>>>;
type Publisher = watch::Sender<Option<Arc<Publication>>>;
#[derive(Default)]
pub(super) struct Inbox(SyncMutex<HashMap<String, (i64, Publisher)>>);
impl Inbox {
    pub fn open(&self, uri: &str, v: i64) -> Reports {
        let (tx, rx) = watch::channel(None);
        self.0.lock().unwrap().insert(uri.to_owned(), (v, tx));
        rx
    }
    pub fn close(&self, uri: &str) {
        self.0.lock().unwrap().remove(uri);
    }
    pub fn publish(&self, params: &Value) {
        let Some(uri) = params["uri"].as_str() else {
            return;
        };
        let guard = self.0.lock().unwrap();
        let Some((expected, tx)) = guard.get(uri) else {
            return;
        };
        let version = &params["version"];
        if !version.is_null() && version.as_i64() != Some(*expected) {
            return;
        }
        let Some(items) = params["diagnostics"].as_array() else {
            return;
        };
        let _ = tx.send(Some(Arc::new(Publication {
            items: Value::Array(items.iter().take(100).cloned().collect()),
            omitted: items.len().saturating_sub(100),
            versioned: !version.is_null(),
        })));
    }
}

pub(super) fn reply(packet: &Value, folder: &Value, settings: &Value) -> Value {
    let id = &packet["id"];
    let result = match packet["method"].as_str().unwrap_or_default() {
        "workspace/configuration" => Value::Array(
            packet["params"]["items"]
                .as_array()
                .into_iter()
                .flatten()
                .take(128)
                .map(|item| {
                    item["section"]
                        .as_str()
                        .map_or(settings, |s| s.split('.').fold(settings, |v, k| &v[k]))
                        .clone()
                })
                .collect(),
        ),
        "workspace/workspaceFolders" => json!([folder]),
        "workspace/applyEdit" => json!({"applied":false,"failureReason":"Read-only client"}),
        "window/showMessageRequest"
        | "window/workDoneProgress/create"
        | "workspace/diagnostic/refresh"
        | "client/registerCapability"
        | "client/unregisterCapability" => Value::Null,
        _ => {
            return json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Unsupported client method"}});
        }
    };
    json!({"jsonrpc":"2.0","id":id,"result":result})
}
type Progress = Arc<SyncMutex<std::collections::HashSet<String>>>;
pub(super) struct Wire {
    progress: Progress,
    writer: Writer,
    reader: JoinHandle<()>,
    responses: mpsc::Receiver<Result<Value>>,
    id: u64,
    pub inbox: Arc<Inbox>,
}
impl Drop for Wire {
    fn drop(&mut self) {
        self.reader.abort();
    }
}
impl Wire {
    pub fn new(input: ChildStdin, output: ChildStdout, folder: Value, settings: Value) -> Self {
        let writer = Arc::new(Mutex::new(input));
        let inbox = Arc::new(Inbox::default());
        let (tx, responses) = mpsc::channel(2);
        let (out, push) = (writer.clone(), inbox.clone());
        let progress = Progress::default();
        let work = progress.clone();
        let reader = tokio::spawn(async move {
            let mut source = BufReader::new(output);
            loop {
                let packet = match read(&mut source).await {
                    Ok(p) => p,
                    Err(e) => {
                        let _ = tx.send(Err(e)).await;
                        break;
                    }
                };
                if let Some(method) = packet["method"].as_str() {
                    if packet.get("id").is_some() {
                        if send(&out, reply(&packet, &folder, &settings))
                            .await
                            .is_err()
                        {
                            break;
                        }
                    } else if method == "$/progress" {
                        let token = packet["params"]["token"].to_string();
                        let mut active = work.lock().unwrap();
                        match packet["params"]["value"]["kind"].as_str() {
                            Some("begin") if token.len() < 512 && active.len() < 256 => {
                                active.insert(token);
                            }
                            Some("end") => {
                                active.remove(&token);
                            }
                            _ => {}
                        }
                    } else if method == "textDocument/publishDiagnostics" {
                        push.publish(&packet["params"]);
                    }
                } else if tx.send(Ok(packet)).await.is_err() {
                    break;
                }
            }
        });
        Self {
            progress,
            writer,
            reader,
            responses,
            id: 0,
            inbox,
        }
    }
    pub fn busy(&self) -> bool {
        !self.progress.lock().unwrap().is_empty()
    }
    pub fn alive(&self) -> bool {
        !self.reader.is_finished()
    }
    pub async fn notify(&self, method: &str, params: Value) -> Result<()> {
        send(
            &self.writer,
            json!({"jsonrpc":"2.0","method":method,"params":params}),
        )
        .await
    }
    pub async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.id += 1;
        send(
            &self.writer,
            json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params}),
        )
        .await?;
        let mut reply = self.responses.recv().await.ok_or(Error::Stopped)??;
        if reply["id"].as_u64() != Some(self.id) {
            return Err(Error::Protocol);
        }
        if let Some(err) = reply.get("error") {
            return Err(match err["code"].as_i64() {
                Some(-32601) => Error::Unsupported,
                Some(-32802..=-32800 | -32002) => Error::Changed,
                _ => Error::Request,
            });
        }
        reply
            .get_mut("result")
            .map(Value::take)
            .ok_or(Error::Protocol)
    }
}
