use super::*;
use baiji_ai::{
    ChatRequest, ChatResponse, Protocol, ProviderErrorKind as Kind, ProviderFailure, StreamChunk,
};
use futures::{
    StreamExt,
    stream::{self, BoxStream},
};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

#[derive(Clone)]
pub(super) struct Candidate {
    model: ModelSetup,
    pub(super) key: [u8; 32],
    pub(super) profile: Option<String>,
}
impl Candidate {
    pub(super) fn new(model: ModelSetup) -> Self {
        let cfg = &model.provider_config;
        let mut hash = Sha256::new();
        for part in [
            model.vendor.id,
            &cfg.base_url,
            cfg.protocol.as_str(),
            &cfg.model,
            &cfg.api_key,
        ] {
            hash.update(part.as_bytes());
            hash.update([0]);
        }
        Self {
            model,
            key: hash.finalize().into(),
            profile: None,
        }
    }
    pub(super) fn destination(&self) -> Destination {
        Destination {
            vendor: self.model.vendor.id.into(),
            model: self.model.provider_config.model.clone(),
            profile: self.profile.clone(),
        }
    }
}

type Cooldowns = HashMap<[u8; 32], (Instant, ProviderFailure)>;
#[derive(Clone, Default)]
pub(crate) struct Health(Arc<Mutex<Cooldowns>>);
impl Health {
    fn unavailable(&self, target: &Candidate) -> Option<(Duration, ProviderFailure)> {
        let mut health = self.0.lock().unwrap();
        let (until, error) = *health.get(&target.key)?;
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            health.remove(&target.key);
            None
        } else {
            Some((remaining, error))
        }
    }
    pub(super) fn remaining(&self, target: &Candidate) -> u64 {
        self.unavailable(target)
            .map_or(0, |(delay, _)| delay.as_secs().max(1))
    }
    fn cool(&self, target: &Candidate, failure: ProviderFailure, seconds: u64) {
        if seconds == 0 {
            return;
        }
        let delay = Duration::from_secs(seconds)
            .max(failure.retry_after.unwrap_or_default())
            .min(Duration::from_secs(3600));
        let mut health = self.0.lock().unwrap();
        if health.len() >= 256 {
            health.retain(|_, (until, _)| *until > Instant::now());
        }
        if health.len() < 256 {
            health.insert(target.key, (Instant::now() + delay, failure));
        }
    }
}

/// Reserve a physical model call before any I/O. Concurrent subagents and
/// summaries consume the same task allowance, including failed attempts.
#[derive(Clone, Default)]
pub(super) struct Meter(Arc<Mutex<Report>>);
impl Meter {
    pub(super) fn new(purpose: Purpose, limit: u32) -> Self {
        let this = Self::default();
        this.reset(purpose, limit);
        this
    }
    pub(super) fn reset(&self, purpose: Purpose, limit: u32) {
        *self.0.lock().unwrap() = Report {
            purpose,
            limit,
            ..Default::default()
        };
    }
    pub(super) fn snapshot(&self) -> Report {
        self.0.lock().unwrap().clone()
    }
    fn reserve(&self, p: Purpose, c: &Candidate, backup: bool) -> Result<()> {
        let mut m = self.0.lock().unwrap();
        if m.limit != 0 && m.requests >= m.limit {
            m.last_failure = Some(Kind::RequestBudget.as_str());
            return Err(failure(Kind::RequestBudget).into());
        }
        m.requests = m.requests.saturating_add(1);
        let count = m.by_purpose.entry(p).or_default();
        *count = count.saturating_add(1);
        if backup {
            m.fallbacks = m.fallbacks.saturating_add(1);
        }
        if p == m.purpose {
            m.selected = Some(c.destination())
        }
        Ok(())
    }
    fn failed(&self, error: ProviderFailure) {
        self.0.lock().unwrap().last_failure = Some(error.kind.as_str());
    }
}

fn failure(kind: Kind) -> ProviderFailure {
    ProviderFailure {
        kind,
        http_status: None,
        retry_after: None,
    }
}
fn stream_error(text: &str) -> ProviderFailure {
    baiji_ai::classify_error(&anyhow::anyhow!("Stream error: {text}"))
}

type Chunks = BoxStream<'static, Result<StreamChunk>>;
enum Reply {
    Full(ChatResponse),
    Stream(Chunks),
}

pub(super) struct Chain {
    task: Purpose,
    targets: Vec<Candidate>,
    health: Health,
    meter: Meter,
    cooldown: u64,
    timeout: u64,
    cap: Option<u32>,
    // Provider-specific thinking blocks and signatures are only valid for
    // the route that generated them, including within a single tool loop.
    owner: Mutex<Option<([u8; 32], usize)>>,
}
impl Chain {
    pub(super) fn new(
        task: Purpose,
        targets: Vec<Candidate>,
        health: Health,
        meter: Meter,
        settings: &Settings,
        cap: Option<u32>,
    ) -> Self {
        Self {
            task,
            targets,
            health,
            meter,
            cooldown: settings.cooldown_secs,
            timeout: settings.first_response_timeout_secs,
            cap,
            owner: Default::default(),
        }
    }
    pub(super) fn setup(self) -> ModelSetup {
        let mut setup = self.targets[0].model.clone();
        // Compact conservatively so a smaller backup gets the same transcript.
        setup.limits.context_length = self
            .targets
            .iter()
            .map(|c| c.model.limits.context_length)
            .min()
            .unwrap();
        setup.limits.max_output_tokens = self
            .targets
            .iter()
            .filter_map(|c| c.model.limits.max_output_tokens)
            .chain(self.cap.map(u64::from))
            .min();
        setup.provider = Arc::new(self);
        setup
    }

    fn for_target(&self, c: &Candidate, request: &ChatRequest) -> ChatRequest {
        let mut outgoing = request.clone();
        if self.manages_retries() {
            let cutoff = self
                .owner
                .lock()
                .unwrap()
                .filter(|(key, _)| key == &c.key)
                .map_or(outgoing.messages.len(), |(_, start)| start);
            for msg in outgoing.messages.iter_mut().take(cutoff) {
                msg.reasoning = None;
            }
        }
        outgoing
    }
    fn accepted(&self, c: &Candidate, n: usize) {
        let mut owner = self.owner.lock().unwrap();
        if owner.is_none_or(|(key, _)| key != c.key) {
            *owner = Some((c.key, n));
        }
    }

    async fn start(&self, c: &Candidate, mut req: ChatRequest, streaming: bool) -> Result<Reply> {
        let provider = &c.model.provider;
        req.max_tokens = req
            .max_tokens
            .into_iter()
            .chain(self.cap)
            .chain(
                c.model
                    .limits
                    .max_output_tokens
                    .and_then(|n| u32::try_from(n).ok()),
            )
            .min();
        if provider.protocol() == Protocol::Anthropic
            && req.thinking.is_some_and(|t| {
                req.max_tokens
                    .is_some_and(|cap| t.budget_tokens() + 1024 > cap)
            })
        {
            // The Anthropic adapter otherwise raises the output budget.
            req.thinking = None;
        }
        let mut secret = crate::redact::Secret::new(&c.model.provider_config.api_key);
        if !streaming {
            let mut response = provider.chat(req).await?;
            response.content = secret.clean(&response.content);
            return Ok(Reply::Full(response));
        }
        let mut source = provider.chat_stream(req).await?;
        let mut prelude = Vec::new();
        loop {
            let Some(chunk) = source.next().await else {
                return Err(failure(Kind::Transport).into());
            };
            let item = chunk?;
            let provisional = match &item {
                StreamChunk::Error(msg) => return Err(stream_error(msg).into()),
                StreamChunk::Usage(_) => true,
                StreamChunk::Content(t) | StreamChunk::Reasoning(t) => t.is_empty(),
                _ => false,
            };
            prelude.push(Ok(item));
            if !provisional || prelude.len() >= 16 {
                break;
            }
        }
        // Once any actual output is accepted, never switch or replay the
        // request. Preserve structured errors without surfacing a gateway body.
        let meter = self.meter.clone();
        let tail = source.map(move |chunk| {
            let err = match chunk {
                Err(e) => baiji_ai::classify_error(&e),
                Ok(StreamChunk::Error(msg)) => stream_error(&msg),
                other => return other,
            };
            meter.failed(err);
            Err(err.into())
        });
        let stream = stream::iter(prelude)
            .chain(tail)
            .map(Some)
            .chain(stream::iter([None]))
            .flat_map(move |chunk| {
                let mut output = Vec::with_capacity(2);
                match chunk {
                    Some(Ok(StreamChunk::Content(text))) => {
                        let safe = secret.delta(&text);
                        if !safe.is_empty() {
                            output.push(Ok(StreamChunk::Content(safe)));
                        }
                    }
                    Some(Err(e)) => {
                        secret.flush();
                        output.push(Err(e));
                    }
                    other => {
                        if matches!(
                            other,
                            None | Some(Ok(StreamChunk::Stop(_) | StreamChunk::Done))
                        ) {
                            let rest = secret.flush();
                            if !rest.is_empty() {
                                output.push(Ok(StreamChunk::Content(rest)));
                            }
                        }
                        output.extend(other);
                    }
                }
                stream::iter(output)
            });
        Ok(Reply::Stream(stream.boxed()))
    }

    async fn send(&self, request: ChatRequest, streaming: bool) -> Result<Reply> {
        let mut last = None;
        for (index, c) in self.targets.iter().enumerate() {
            if self.manages_retries()
                && let Some((_, error)) = self.health.unavailable(c)
            {
                self.meter.failed(error);
                last.get_or_insert(error);
                continue;
            }
            self.meter.reserve(self.task, c, index > 0)?;
            let attempt = self.start(c, self.for_target(c, &request), streaming);
            let result = if self.timeout == 0 {
                attempt.await
            } else {
                tokio::time::timeout(Duration::from_secs(self.timeout), attempt)
                    .await
                    .unwrap_or_else(|_| Err(failure(Kind::Timeout).into()))
            };
            match result {
                Ok(reply) => {
                    self.accepted(c, request.messages.len());
                    return Ok(reply);
                }
                Err(error) => {
                    let reason = baiji_ai::classify_error(&error);
                    self.meter.failed(reason);
                    if !self.manages_retries() || !reason.retryable() {
                        return Err(reason.into());
                    }
                    self.health.cool(c, reason, self.cooldown);
                    last = Some(reason);
                }
            }
        }
        let reason = last.unwrap_or_else(|| failure(Kind::Other));
        self.meter.failed(reason);
        Err(reason.into())
    }
}

#[async_trait::async_trait]
impl Provider for Chain {
    async fn chat(&self, req: ChatRequest) -> Result<ChatResponse> {
        match self.send(req, false).await? {
            Reply::Full(r) => Ok(r),
            _ => unreachable!(),
        }
    }
    async fn chat_stream(&self, req: ChatRequest) -> Result<Chunks> {
        match self.send(req, true).await? {
            Reply::Stream(r) => Ok(r),
            _ => unreachable!(),
        }
    }
    fn protocol(&self) -> Protocol {
        self.targets[0].model.provider_config.protocol
    }
    fn provider_name(&self) -> &str {
        self.targets[0].model.vendor.id
    }
    fn model(&self) -> &str {
        &self.targets[0].model.provider_config.model
    }
    fn serving_model(&self) -> (&str, &str) {
        let owner = *self.owner.lock().unwrap();
        let target = owner
            .and_then(|(key, _)| self.targets.iter().find(|c| c.key == key))
            .unwrap_or(&self.targets[0]);
        let cfg = &target.model.provider_config;
        (
            target.model.vendor.id,
            baiji_ai::provider::display_model(&cfg.model, &cfg.api_key),
        )
    }
    fn manages_retries(&self) -> bool {
        self.targets.len() > 1
    }
}
