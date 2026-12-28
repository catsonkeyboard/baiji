use super::*;
use baiji_ai::{
    ChatRequest, ChatResponse, Message, Protocol, ProviderConfig, ProviderErrorKind,
    ProviderFailure, StreamChunk, ThinkingLevel,
};
use chain::Candidate;
use futures::{
    StreamExt,
    stream::{self, BoxStream},
};
use serde_json::json;
use std::sync::Mutex;

#[derive(Clone, Copy)]
enum Behavior {
    Ok,
    Throttled,
    Early,
    Partial,
    Auth,
    Wait,
}
type CallLog = Arc<Mutex<Vec<(&'static str, u32, bool)>>>;
struct Mock {
    model: &'static str,
    behavior: Behavior,
    log: CallLog,
}
fn fail(kind: ProviderErrorKind) -> anyhow::Error {
    ProviderFailure {
        kind,
        http_status: None,
        retry_after: None,
    }
    .into()
}

#[async_trait::async_trait]
impl Provider for Mock {
    fn model(&self) -> &str {
        self.model
    }
    fn provider_name(&self) -> &str {
        "synthetic"
    }
    fn protocol(&self) -> Protocol {
        Protocol::Anthropic
    }
    async fn chat(&self, r: ChatRequest) -> Result<ChatResponse> {
        self.log
            .lock()
            .unwrap()
            .push((self.model, r.max_tokens.unwrap(), r.thinking.is_some()));
        match self.behavior {
            Behavior::Throttled => Err(fail(ProviderErrorKind::RateLimit)),
            Behavior::Auth => Err(fail(ProviderErrorKind::Authentication)),
            Behavior::Wait => std::future::pending().await,
            _ => Ok(ChatResponse {
                content: "ok".into(),
                usage: None,
                tool_calls: None,
            }),
        }
    }
    async fn chat_stream(&self, r: ChatRequest) -> Result<BoxStream<'static, Result<StreamChunk>>> {
        self.chat(r).await?;
        let err = Err(fail(ProviderErrorKind::Transport));
        let frames = match self.behavior {
            Behavior::Early => vec![Ok(StreamChunk::Content(String::new())), err],
            Behavior::Partial => vec![Ok(StreamChunk::Content("visible".into())), err],
            _ => vec![
                Ok(StreamChunk::Content("ok test-".into())),
                Ok(StreamChunk::Content("secret".into())),
                Ok(StreamChunk::Done),
            ],
        };
        Ok(stream::iter(frames).boxed())
    }
}

#[derive(Default)]
struct Fixture {
    log: CallLog,
    health: Health,
}
impl Fixture {
    fn candidate(&self, model: &'static str, behavior: Behavior) -> Candidate {
        let vendor = baiji_ai::find_vendor("anthropic").unwrap();
        let provider = Arc::new(Mock {
            model,
            behavior,
            log: self.log.clone(),
        });
        let config = ProviderConfig::new(
            Protocol::Anthropic,
            "https://example.invalid",
            "test-secret",
            model,
        );
        Candidate::new(ModelSetup {
            vendor,
            provider,
            provider_config: config,
            limits: baiji_ai::model_limits(model, None),
        })
    }
    fn chain(&self, b: Behavior, meter: Meter) -> Chain {
        Chain::new(
            Purpose::Coding,
            vec![
                self.candidate("preferred", b),
                self.candidate("spare", Behavior::Ok),
            ],
            self.health.clone(),
            meter,
            &Settings::default(),
            Some(55),
        )
    }
}
fn request() -> ChatRequest {
    let mut r = ChatRequest::new(vec![Message::user("test")]).with_max_tokens(512);
    r.thinking = Some(ThinkingLevel::High);
    r
}

#[tokio::test]
async fn non_streaming_summary_switches_and_cooldown_skips_unhealthy_primary() {
    let fx = Fixture::default();
    let meter = Meter::new(Purpose::Coding, 3);
    let chain = fx.chain(Behavior::Throttled, meter.clone());
    assert_eq!(chain.chat(request()).await.unwrap().content, "ok");
    assert_eq!(chain.chat(request()).await.unwrap().content, "ok");
    assert_eq!(
        &*fx.log.lock().unwrap(),
        &[
            ("preferred", 55, false),
            ("spare", 55, false),
            ("spare", 55, false)
        ]
    );
    let result = meter.snapshot();
    assert_eq!(result.requests, 3);
    assert_eq!(result.fallbacks, 2);
    assert_eq!(result.last_failure, Some("rate_limit"));
    assert_eq!(result.selected.unwrap().model, "spare");
    let err = chain.chat(request()).await.err().unwrap();
    assert_eq!(
        baiji_ai::classify_error(&err).kind,
        ProviderErrorKind::RequestBudget
    );
    assert_eq!(fx.log.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn early_transport_switches_partial_stream_never_replays_and_keys_are_masked() {
    for b in [Behavior::Early, Behavior::Partial, Behavior::Auth] {
        let fx = Fixture::default();
        let chain = fx.chain(b, Meter::default());
        let reply = chain.chat_stream(request()).await;
        if matches!(b, Behavior::Auth) {
            assert_eq!(
                baiji_ai::classify_error(&reply.err().unwrap()).kind,
                ProviderErrorKind::Authentication
            );
            assert_eq!(fx.log.lock().unwrap().len(), 1);
            continue;
        }
        let mut stream = reply.unwrap();
        let mut text = String::new();
        let mut error = false;
        while let Some(chunk) = stream.next().await {
            match chunk {
                Ok(StreamChunk::Content(s)) => text.push_str(&s),
                Err(_) => error = true,
                _ => {}
            }
        }
        if matches!(b, Behavior::Early) {
            assert_eq!(text, "ok [REDACTED]");
            assert!(!error);
            assert_eq!(fx.log.lock().unwrap().len(), 2);
        } else {
            assert_eq!(text, "visible");
            assert!(error);
            assert_eq!(fx.log.lock().unwrap().len(), 1);
        }
    }
}

#[tokio::test]
async fn dropping_a_pending_chain_never_starts_the_backup() {
    let fx = Fixture::default();
    let chain = fx.chain(Behavior::Wait, Meter::default());
    let mut pending = chain.chat_stream(request());
    assert!(futures::poll!(pending.as_mut()).is_pending());
    drop(pending);
    tokio::task::yield_now().await;
    assert_eq!(fx.log.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn physical_request_reservations_are_shared_across_parallel_calls() {
    let fx = Fixture::default();
    let meter = Meter::new(Purpose::Coding, 3);
    let provider = fx.chain(Behavior::Ok, meter.clone());
    let replies = futures::future::join_all((0..20).map(|_| provider.chat(request()))).await;
    assert_eq!(replies.iter().filter(|r| r.is_ok()).count(), 3);
    assert_eq!(meter.snapshot().requests, 3);
    assert_eq!(fx.log.lock().unwrap().len(), 3);
}

#[test]
fn global_scope_malformed_limits_missing_profiles_and_secret_safe_errors() {
    let dir = tempfile::tempdir().unwrap();
    let global = dir.path().join("global.json");
    let project = dir.path().join("project.json");
    std::fs::write(&project,r#"{"routing":{"allow_cross_provider":true,"routes":{"chat":{"primary":{"model":"injected"}}}}}"#).unwrap();
    let read = |routing: Value| {
        std::fs::write(
            &global,
            json!({"vendor":"glm","model":"m","api_key":"dummy","routing":routing}).to_string(),
        )
        .unwrap();
        crate::AppConfig::inspect(&global, &project)
    };
    let (config, warnings) = read(json!({})).unwrap();
    assert!(
        warnings > 0 && !config.routing.allow_cross_provider && config.routing.routes.is_empty()
    );
    for invalid in [
        json!({"unknown":"private-marker"}),
        json!({"routes":{"chat":[]}}),
        json!({"routes":{"coding":{"primary":{"model":"duplicate"},"fallbacks":[{"model":"duplicate"}]}}}),
        json!({"default_task":"vision"}),
        json!({"max_output_tokens":0}),
        json!({"first_response_timeout_secs":601}),
        json!({"cooldown_secs":3601}),
        json!({"routes":{"coding":{"fallbacks":[{},{},{},{}]}}}),
        json!({"routes":{"summary":{"primary":{"model":"$SECRET"}}}}),
        json!({"routes":{"coding":{"primary":{"profile":"private-marker"}}}}),
        json!({"allow_cross_provider":true,"routes":{"review":{"primary":{"profile":"private-marker"}}}}),
    ] {
        let e = read(invalid).err().unwrap();
        assert!(!format!("{e:#}").contains("private-marker"));
    }
}
