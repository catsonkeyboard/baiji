//! 有界后台写入器。入队不等待磁盘，最后一个句柄释放时给写线程留出排空时间。
use crate::{AttrValue, Span, Telemetry, trace::Context};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};

const CAPACITY: usize = 2048;
enum Message {
    Line(String),
    Flush(mpsc::Sender<io::Result<()>>),
}

#[derive(Default)]
struct Health {
    dropped: AtomicU64,
    failed: AtomicBool,
}

struct Writer {
    tx: Option<mpsc::SyncSender<Message>>,
    done: Mutex<mpsc::Receiver<()>>,
    health: Arc<Health>,
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.tx.take();
        if let Ok(done) = self.done.get_mut() {
            let _ = done.recv_timeout(Duration::from_millis(250));
        }
    }
}

impl Writer {
    fn start(mut sink: impl Write + Send + 'static, capacity: usize) -> io::Result<Arc<Self>> {
        let (tx, rx) = mpsc::sync_channel::<Message>(capacity);
        let (done_tx, done) = mpsc::channel();
        let health = Arc::new(Health::default());
        let worker = health.clone();
        std::thread::Builder::new()
            .name("baiji-telemetry-jsonl".into())
            .spawn(move || {
                let mut reported = 0;
                for msg in rx {
                    match msg {
                        Message::Line(line) => {
                            if sink.write_all(line.as_bytes()).is_err() {
                                worker.failed.store(true, Ordering::Relaxed);
                            }
                        }
                        Message::Flush(ack) => {
                            let result = report_dropped(&mut sink, &worker, &mut reported)
                                .and_then(|_| sink.flush());
                            if result.is_err() {
                                worker.failed.store(true, Ordering::Relaxed);
                            }
                            let _ = ack.send(result);
                        }
                    }
                }
                let _ = report_dropped(&mut sink, &worker, &mut reported);
                let _ = sink.flush();
                let _ = done_tx.send(());
            })?;
        Ok(Arc::new(Self {
            tx: Some(tx),
            done: Mutex::new(done),
            health,
        }))
    }

    fn enqueue(&self, mut record: serde_json::Value) {
        record["ts_ms"] = serde_json::json!(now_ms());
        let mut line = record.to_string();
        line.push('\n');
        if let Some(tx) = self.tx.as_ref()
            && let Err(error) = tx.try_send(Message::Line(line))
        {
            self.health.dropped.fetch_add(1, Ordering::Relaxed);
            if matches!(error, mpsc::TrySendError::Disconnected(_)) {
                self.health.failed.store(true, Ordering::Relaxed);
            }
        }
    }
}

fn report_dropped(sink: &mut impl Write, health: &Health, reported: &mut u64) -> io::Result<()> {
    let total = health.dropped.load(Ordering::Relaxed);
    if total > *reported {
        writeln!(
            sink,
            "{}",
            serde_json::json!({"kind":"event","name":"telemetry.dropped","ts_ms":now_ms(),"attrs":{"count":total-*reported}})
        )?;
        *reported = total;
    }
    Ok(())
}

/// 每份 JSONL 文件独立排队；按 trace_id、span_id 关联并发记录。
pub struct JsonlTelemetry {
    writer: Arc<Writer>,
}

fn options() -> std::fs::OpenOptions {
    let mut options = std::fs::OpenOptions::new();
    options.append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

impl JsonlTelemetry {
    /// 保留显式追加到指定路径的接口。
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        if let Some(parent) = path.as_ref().parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = options().create(true).open(path)?;
        Ok(Self {
            writer: Writer::start(file, CAPACITY)?,
        })
    }

    /// 每次装配独占创建一个轨迹文件，即使多个进程同毫秒启动也不互相追加。
    pub fn create_in(dir: &Path) -> io::Result<(Self, PathBuf)> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        std::fs::create_dir_all(dir)?;
        loop {
            let path = dir.join(format!(
                "trace_{}_{}_{}.jsonl",
                now_ms(),
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            match options().create_new(true).open(&path) {
                Ok(file) => {
                    return Ok((
                        Self {
                            writer: Writer::start(file, CAPACITY)?,
                        },
                        path,
                    ));
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
    }

    pub fn dropped_records(&self) -> u64 {
        self.writer.health.dropped.load(Ordering::Relaxed)
    }

    /// 等待已接受的记录写出，返回底层 I/O 错误。仅供显式同步，正常事件发送不阻塞。
    pub fn try_flush(&self) -> io::Result<()> {
        let (tx, rx) = mpsc::channel();
        let closed = || io::Error::new(io::ErrorKind::BrokenPipe, "telemetry writer stopped");
        self.writer
            .tx
            .as_ref()
            .ok_or_else(closed)?
            .send(Message::Flush(tx))
            .map_err(|_| closed())?;
        rx.recv().map_err(|_| closed())??;
        if self.writer.health.failed.load(Ordering::Relaxed) {
            return Err(io::Error::other("telemetry write failed"));
        }
        Ok(())
    }

    pub fn flush(&self) {
        let _ = self.try_flush();
    }
}

fn now_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn attrs_to_json(attributes: &[(String, AttrValue)]) -> serde_json::Value {
    serde_json::Map::from_iter(attributes.iter().map(|(k, v)| (k.clone(), attr_to_json(v)))).into()
}

fn attr_to_json(value: &AttrValue) -> serde_json::Value {
    match value {
        AttrValue::Str(s) => serde_json::json!(s),
        AttrValue::Int(i) => serde_json::json!(i),
        AttrValue::Uint(u) => serde_json::json!(u),
        AttrValue::Float(f) => serde_json::json!(f),
        AttrValue::Bool(b) => serde_json::json!(b),
    }
}

struct JsonlSpan {
    writer: Arc<Writer>,
    name: String,
    started: Instant,
    ids: serde_json::Value,
    attrs: Mutex<Vec<(String, AttrValue)>>,
}

impl Span for JsonlSpan {
    fn set_attribute(&self, key: &str, value: AttrValue) {
        self.attrs.lock().unwrap().push((key.to_owned(), value));
    }
    fn end(self: Box<Self>) {
        self.finish(None);
    }
    fn end_with_error(self: Box<Self>, message: &str) {
        self.finish(Some(message));
    }
}

impl JsonlSpan {
    fn finish(self, error: Option<&str>) {
        let mut record = self.ids;
        record["kind"] = "span_end".into();
        record["name"] = self.name.into();
        record["duration_ms"] = serde_json::json!(self.started.elapsed().as_millis());
        record["attrs"] = attrs_to_json(&self.attrs.into_inner().unwrap());
        record["error"] = serde_json::json!(error);
        self.writer.enqueue(record);
    }
}

fn record_ids(attrs: &mut serde_json::Value) -> serde_json::Value {
    let mut ids = serde_json::json!({});
    for key in ["trace_id", "span_id", "parent_span_id"] {
        if let Some(value) = attrs.as_object_mut().and_then(|m| m.remove(key)) {
            ids[key] = value;
        }
    }
    ids
}

impl Telemetry for JsonlTelemetry {
    fn span(&self, name: &str, mut attributes: Vec<(String, AttrValue)>) -> Box<dyn Span> {
        if !attributes.iter().any(|(k, _)| k == "span_id") {
            Context::next().attributes(&mut attributes);
        }
        let mut attrs = attrs_to_json(&attributes);
        let ids = record_ids(&mut attrs);
        let mut record = ids.clone();
        record["kind"] = "span_start".into();
        record["name"] = name.into();
        record["attrs"] = attrs;
        self.writer.enqueue(record);
        Box::new(JsonlSpan {
            writer: self.writer.clone(),
            name: name.into(),
            started: Instant::now(),
            ids,
            attrs: Default::default(),
        })
    }

    fn event(&self, name: &str, attributes: Vec<(String, AttrValue)>) {
        let mut attrs = attrs_to_json(&attributes);
        let mut record = record_ids(&mut attrs);
        record["kind"] = "event".into();
        record["name"] = name.into();
        record["attrs"] = attrs;
        self.writer.enqueue(record);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TraceSpan;

    #[test]
    fn full_queue_is_nonblocking_and_reports_loss() {
        struct Paused {
            started: Option<mpsc::Sender<()>>,
            resume: mpsc::Receiver<()>,
            output: Arc<Mutex<Vec<u8>>>,
        }
        impl Write for Paused {
            fn write(&mut self, data: &[u8]) -> io::Result<usize> {
                if let Some(ready) = self.started.take() {
                    ready.send(()).unwrap();
                    self.resume.recv().unwrap();
                }
                self.output.lock().unwrap().extend_from_slice(data);
                Ok(data.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let output = Arc::new(Mutex::new(Vec::new()));
        let (started, rx) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        let tel = JsonlTelemetry {
            writer: Writer::start(
                Paused {
                    started: Some(started),
                    resume: wait,
                    output: output.clone(),
                },
                1,
            )
            .unwrap(),
        };
        tel.event("first", vec![]);
        rx.recv_timeout(Duration::from_secs(3)).unwrap();
        tel.event("second", vec![]);
        tel.event("third", vec![]);
        assert_eq!(tel.dropped_records(), 1);
        resume.send(()).unwrap();
        tel.try_flush().unwrap();
        drop(tel);
        let data = String::from_utf8(output.lock().unwrap().clone()).unwrap();
        assert!(data.contains("second") && !data.contains("third"));
        assert_eq!(data.matches("telemetry.dropped").count(), 1);
    }

    #[test]
    fn write_failure_is_observable_at_flush() {
        struct Broken;
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::other("write failure"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let tel = JsonlTelemetry {
            writer: Writer::start(Broken, 2).unwrap(),
        };
        tel.event("event", vec![]);
        assert!(tel.try_flush().is_err());
    }

    #[tokio::test]
    async fn parallel_spans_are_paired_and_last_drop_drains_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let (tel, path) = JsonlTelemetry::create_in(dir.path()).unwrap();
        let (other, second) = JsonlTelemetry::create_in(dir.path()).unwrap();
        assert_ne!(path, second);
        drop(other);
        let run = TraceSpan::start(&tel, "run", Vec::new);
        run.scope(async {
            let make = || async {
                let turn = TraceSpan::start(&tel, "turn", Vec::new);
                turn.scope(async {
                    tokio::task::yield_now().await;
                    let _dropped = TraceSpan::start(&tel, "tool", Vec::new);
                })
                .await;
                turn.finish("completed");
            };
            tokio::join!(make(), make());
        })
        .await;
        run.finish("completed");
        drop(tel);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o077, 0);
        }
        let text = std::fs::read_to_string(path).unwrap();
        let rows: Vec<serde_json::Value> = text
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        assert_eq!(rows.len(), 10);
        let mut parents = Vec::new();
        for start in rows.iter().filter(|r| r["kind"] == "span_start") {
            assert_eq!(start["trace_id"], rows[0]["span_id"]);
            let ends: Vec<_> = rows
                .iter()
                .filter(|r| r["kind"] == "span_end" && r["span_id"] == start["span_id"])
                .collect();
            assert_eq!(ends.len(), 1);
            assert_eq!(ends[0]["name"], start["name"]);
            assert_eq!(ends[0]["parent_span_id"], start["parent_span_id"]);
            if start["name"] == "tool" {
                parents.push(start["parent_span_id"].as_u64().unwrap());
                assert_eq!(ends[0]["attrs"]["status"], "abandoned");
            }
        }
        assert_eq!(parents.len(), 2);
        assert_ne!(parents[0], parents[1]);
    }
}
