//! 每次 poll 时绑定父级标识。并行 future 互相隔离，不能用线程 ID 关联异步任务。
use crate::{AttrValue, Span, Telemetry};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy)]
pub(crate) struct Context {
    pub trace_id: u64,
    pub span_id: u64,
    pub parent_span_id: Option<u64>,
}

tokio::task_local! {static CURRENT: Context;}

impl Context {
    pub fn next() -> Self {
        let span_id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let parent = CURRENT.try_with(|context| *context).ok();
        Self {
            trace_id: parent.map_or(span_id, |p| p.trace_id),
            span_id,
            parent_span_id: parent.map(|p| p.span_id),
        }
    }

    pub fn attributes(self, attrs: &mut Vec<(String, AttrValue)>) {
        attrs.push(("trace_id".into(), self.trace_id.into()));
        attrs.push(("span_id".into(), self.span_id.into()));
        if let Some(id) = self.parent_span_id {
            attrs.push(("parent_span_id".into(), id.into()));
        }
    }
}

/// 对运行、轮次、模型请求和工具统一收尾。提前丢弃 future 也能产生对应的结束记录。
pub struct TraceSpan {
    span: Option<Box<dyn Span>>,
    context: Option<Context>,
}

impl TraceSpan {
    pub fn start(
        telemetry: &dyn Telemetry,
        name: &str,
        attributes: impl FnOnce() -> Vec<(String, AttrValue)>,
    ) -> Self {
        if !telemetry.enabled() {
            return Self {
                span: None,
                context: None,
            };
        }
        let context = Context::next();
        let mut attributes = attributes();
        context.attributes(&mut attributes);
        Self {
            span: Some(telemetry.span(name, attributes)),
            context: Some(context),
        }
    }

    pub async fn scope<T>(&self, future: impl Future<Output = T>) -> T {
        match self.context {
            Some(context) => CURRENT.scope(context, future).await,
            None => future.await,
        }
    }

    pub fn event(
        &self,
        telemetry: &dyn Telemetry,
        name: &str,
        attributes: impl FnOnce() -> Vec<(String, AttrValue)>,
    ) {
        if let Some(context) = self.context {
            let mut values = attributes();
            context.attributes(&mut values);
            telemetry.event(name, values);
        }
    }

    pub fn set_attribute(&self, key: &str, value: AttrValue) {
        if let Some(span) = &self.span {
            span.set_attribute(key, value);
        }
    }

    pub fn finish(mut self, status: &str) {
        if let Some(span) = self.span.take() {
            span.set_attribute("status", status.into());
            span.end();
        }
    }

    /// 只接受稳定的错误分类，避免把请求正文或认证信息写进轨迹。
    pub fn fail(mut self, kind: &'static str) {
        if let Some(span) = self.span.take() {
            span.set_attribute("status", "failed".into());
            span.set_attribute("error.kind", kind.into());
            span.end_with_error(kind);
        }
    }
}

impl Drop for TraceSpan {
    fn drop(&mut self) {
        if let Some(span) = self.span.take() {
            if std::thread::panicking() {
                span.set_attribute("status", "panic".into());
                span.end_with_error("panic");
            } else {
                span.set_attribute("status", "abandoned".into());
                span.end();
            }
        }
    }
}
