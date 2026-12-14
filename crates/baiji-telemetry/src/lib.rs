//! baiji-telemetry — 遥测契约层
//!
//! 定义 Span / Event 的最小契约，默认提供 Noop 实现（零开销）。
//! 上层 crate（agent / harness / tools）只依赖本契约，
//! 具体的导出后端（OTel、日志、JSONL）可在外部替换注入。

use std::sync::{Arc, Mutex};

mod jsonl;
mod trace;
pub use jsonl::JsonlTelemetry;
pub use trace::TraceSpan;

/// 属性值
#[derive(Debug, Clone, PartialEq)]
pub enum AttrValue {
    Str(String),
    Int(i64),
    Uint(u64),
    Float(f64),
    Bool(bool),
}

impl From<&str> for AttrValue {
    fn from(v: &str) -> Self {
        AttrValue::Str(v.to_string())
    }
}

impl From<String> for AttrValue {
    fn from(v: String) -> Self {
        AttrValue::Str(v)
    }
}

impl From<u64> for AttrValue {
    fn from(v: u64) -> Self {
        AttrValue::Uint(v)
    }
}

impl From<i64> for AttrValue {
    fn from(v: i64) -> Self {
        AttrValue::Int(v)
    }
}

impl From<bool> for AttrValue {
    fn from(v: bool) -> Self {
        AttrValue::Bool(v)
    }
}

/// 属性集合的简写构造
pub fn attrs(pairs: &[(&str, AttrValue)]) -> Vec<(String, AttrValue)> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect()
}

/// 一个 Span 的生命周期句柄。`end` 消费自身并结束 span。
pub trait Span: Send + Sync {
    /// 追加/覆盖属性
    fn set_attribute(&self, key: &str, value: AttrValue);
    /// 结束 span
    fn end(self: Box<Self>);
    /// 标记失败并结束 span
    fn end_with_error(self: Box<Self>, message: &str) {
        self.set_attribute("error", AttrValue::Bool(true));
        self.set_attribute("error.message", AttrValue::Str(message.to_string()));
        self.end();
    }
}

/// 遥测契约
pub trait Telemetry: Send + Sync {
    fn enabled(&self) -> bool {
        true
    }

    /// 开始一个 span
    fn span(&self, name: &str, attributes: Vec<(String, AttrValue)>) -> Box<dyn Span>;
    /// 记录一个瞬时事件
    fn event(&self, name: &str, attributes: Vec<(String, AttrValue)>);
}

/// 空实现（默认）
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopTelemetry;

impl Telemetry for NoopTelemetry {
    fn enabled(&self) -> bool {
        false
    }

    fn span(&self, _name: &str, _attributes: Vec<(String, AttrValue)>) -> Box<dyn Span> {
        Box::new(NoopSpan)
    }

    fn event(&self, _name: &str, _attributes: Vec<(String, AttrValue)>) {}
}

struct NoopSpan;

impl Span for NoopSpan {
    fn set_attribute(&self, _key: &str, _value: AttrValue) {}
    fn end(self: Box<Self>) {}
}

/// 记录型实现：把 span/event 收进内存，用于测试与调试。
#[derive(Debug, Default)]
pub struct RecordingTelemetry {
    inner: Arc<Mutex<RecordLog>>,
}

#[derive(Debug, Default)]
pub struct RecordLog {
    pub spans: Vec<SpanRecord>,
    pub events: Vec<EventRecord>,
}

#[derive(Debug, Clone)]
pub struct SpanRecord {
    pub name: String,
    pub attributes: Vec<(String, AttrValue)>,
    pub ended: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct EventRecord {
    pub name: String,
    pub attributes: Vec<(String, AttrValue)>,
}

impl RecordingTelemetry {
    pub fn new() -> Self {
        Self::default()
    }

    /// 共享同一份日志（跨模块注入同一实例）
    pub fn shared(&self) -> Arc<Self> {
        let log = Arc::clone(&self.inner);
        Arc::new(RecordingTelemetry { inner: log })
    }

    pub fn log(&self) -> std::sync::MutexGuard<'_, RecordLog> {
        self.inner.lock().unwrap()
    }

    pub fn span_names(&self) -> Vec<String> {
        self.log().spans.iter().map(|s| s.name.clone()).collect()
    }

    pub fn event_names(&self) -> Vec<String> {
        self.log().events.iter().map(|e| e.name.clone()).collect()
    }
}

impl Telemetry for RecordingTelemetry {
    fn span(&self, name: &str, attributes: Vec<(String, AttrValue)>) -> Box<dyn Span> {
        // push 与取索引必须在同一次持锁内完成：分两次加锁的话，
        // 两个并发 span() 会互相抢末尾位置，索引错配会把属性写到别人的 span 上
        let index = {
            let mut log = self.inner.lock().unwrap();
            log.spans.push(SpanRecord {
                name: name.to_string(),
                attributes,
                ended: false,
                error: None,
            });
            log.spans.len() - 1
        };
        Box::new(RecordingSpan {
            log: Arc::clone(&self.inner),
            index,
        })
    }

    fn event(&self, name: &str, attributes: Vec<(String, AttrValue)>) {
        self.inner.lock().unwrap().events.push(EventRecord {
            name: name.to_string(),
            attributes,
        });
    }
}

struct RecordingSpan {
    log: Arc<Mutex<RecordLog>>,
    index: usize,
}

impl Span for RecordingSpan {
    fn set_attribute(&self, key: &str, value: AttrValue) {
        let mut log = self.log.lock().unwrap();
        if let Some(span) = log.spans.get_mut(self.index) {
            span.attributes.push((key.to_string(), value));
        }
    }

    fn end(self: Box<Self>) {
        let mut log = self.log.lock().unwrap();
        if let Some(span) = log.spans.get_mut(self.index) {
            span.ended = true;
        }
    }

    fn end_with_error(self: Box<Self>, message: &str) {
        let mut log = self.log.lock().unwrap();
        if let Some(span) = log.spans.get_mut(self.index) {
            span.ended = true;
            span.error = Some(message.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noop_telemetry_is_silent() {
        let tel = NoopTelemetry;
        let span = tel.span("test", attrs(&[("k", AttrValue::from(1u64))]));
        span.end();
        tel.event("e", vec![]);
    }

    #[test]
    fn recording_telemetry_captures() {
        let tel = RecordingTelemetry::new();
        {
            let span = tel.span("agent.turn", attrs(&[("turn", AttrValue::Uint(1))]));
            span.set_attribute("extra", AttrValue::from(true));
            span.end();
        }
        tel.event("tool.call", attrs(&[("name", AttrValue::from("bash"))]));

        let log = tel.log();
        assert_eq!(log.spans.len(), 1);
        assert!(log.spans[0].ended);
        assert_eq!(log.spans[0].attributes.len(), 2);
        assert_eq!(log.events.len(), 1);
        assert_eq!(log.events[0].name, "tool.call");
    }

    #[test]
    fn recording_span_error() {
        let tel = RecordingTelemetry::new();
        let span = tel.span("op", vec![]);
        Box::new(span).end_with_error("boom");
        let log = tel.log();
        assert_eq!(log.spans[0].error.as_deref(), Some("boom"));
        assert!(log.spans[0].ended);
    }

    #[test]
    fn shared_instances_share_log() {
        let tel = RecordingTelemetry::new();
        let other = tel.shared();
        Telemetry::event(&*other, "ping", vec![]);
        assert_eq!(tel.event_names(), vec!["ping".to_string()]);
    }

    #[test]
    fn concurrent_span_creation_no_index_misplacement() {
        // 回归：push 与取索引曾分两次加锁，并发创建 span 时索引互相
        // 错配——线程 A 的 span 拿到线程 B 的索引，属性写错对象。
        // 修复后每个 span 的构造属性必须与其名字一一对应。
        let tel = RecordingTelemetry::new();
        let shared = std::sync::Arc::new(tel);
        let handles: Vec<_> = (0..8u64)
            .map(|i| {
                let t = std::sync::Arc::clone(&shared);
                std::thread::spawn(move || {
                    for n in 0..100 {
                        let name = format!("span-{i}");
                        let marker = format!("{i}:{n}");
                        let span = t.span(&name, attrs(&[("marker", AttrValue::from(marker))]));
                        span.end();
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        let log = shared.log();
        assert_eq!(log.spans.len(), 800, "8 threads x 100 spans");
        for record in &log.spans {
            // 构造属性里的 marker 前缀必须与 span 名字的编号一致
            let expected_prefix = record.name.trim_start_matches("span-");
            let marker = record
                .attributes
                .iter()
                .find(|(k, _)| k == "marker")
                .map(|(_, v)| match v {
                    AttrValue::Str(s) => s.clone(),
                    other => format!("{other:?}"),
                })
                .unwrap_or_default();
            assert!(
                marker.starts_with(&format!("{expected_prefix}:")),
                "span '{}' got misplaced marker '{}'",
                record.name,
                marker
            );
        }
    }

    #[test]
    fn jsonl_backend_writes_records() {
        let dir = std::env::temp_dir().join(format!(
            "baiji-telemetry-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = dir.join("trace.jsonl");
        {
            let tel = JsonlTelemetry::open(&path).expect("open");
            let span = tel.span("agent.tool", attrs(&[("name", AttrValue::from("bash"))]));
            span.set_attribute("duration_ms", AttrValue::Uint(42));
            span.set_attribute("is_error", AttrValue::Bool(false));
            span.end();
            tel.event("agent.event", attrs(&[("turn", AttrValue::Uint(1))]));

            let failed = tel.span("agent.run", vec![]);
            Box::new(failed).end_with_error("boom");
            tel.flush();
        }

        let content = std::fs::read_to_string(&path).expect("read back");
        let records: Vec<serde_json::Value> = content
            .lines()
            .map(|l| serde_json::from_str(l).expect("valid json line"))
            .collect();
        let _ = std::fs::remove_dir_all(&dir);

        // span_start + span_end + event + span_start + span_end(error)
        assert_eq!(records.len(), 5);
        assert_eq!(records[0]["kind"], "span_start");
        assert_eq!(records[0]["name"], "agent.tool");
        assert_eq!(records[0]["attrs"]["name"], "bash");
        assert!(records[0]["ts_ms"].as_u64().is_some());

        assert_eq!(records[1]["kind"], "span_end");
        assert_eq!(records[1]["attrs"]["duration_ms"], 42);
        assert_eq!(records[1]["attrs"]["is_error"], false);
        assert!(records[1]["error"].is_null());

        assert_eq!(records[2]["kind"], "event");
        assert_eq!(records[4]["kind"], "span_end");
        assert_eq!(records[4]["error"], "boom");
    }

    #[test]
    fn jsonl_backend_creates_parent_dirs() {
        let dir = std::env::temp_dir().join(format!(
            "baiji-telemetry-nested-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = dir.join("a/b/trace.jsonl");
        let tel = JsonlTelemetry::open(&path).expect("open with nested dirs");
        tel.event("boot", vec![]);
        tel.flush();
        assert!(path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn jsonl_backend_writer_survives_clones() {
        // Telemetry 以 Arc<dyn Telemetry> 共享：克隆句柄写入的记录
        // 也要落盘，且 flush 排空后文件内容完整、逐行可解析
        let dir = std::env::temp_dir().join(format!(
            "baiji-telemetry-clones-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = dir.join("trace.jsonl");
        {
            let tel = std::sync::Arc::new(JsonlTelemetry::open(&path).expect("open"));
            let clones: Vec<_> = (0..4u64)
                .map(|i| {
                    let t = std::sync::Arc::clone(&tel);
                    std::thread::spawn(move || {
                        for n in 0..50 {
                            t.event("concurrent", attrs(&[("i", AttrValue::Uint(i * 100 + n))]));
                        }
                    })
                })
                .collect();
            for handle in clones {
                handle.join().unwrap();
            }
            tel.flush();
        }
        let content = std::fs::read_to_string(&path).expect("read back");
        let count = content
            .lines()
            .filter(|l| !l.trim().is_empty())
            .filter(|l| serde_json::from_str::<serde_json::Value>(l).is_ok())
            .count();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(count, 200, "4 threads x 50 events, all persisted");
    }
}
