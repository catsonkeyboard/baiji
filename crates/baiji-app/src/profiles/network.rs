//! No agent, tools, session history, fallback URL or automatic retries.
use super::*;
use baiji_ai::{ChatRequest, Message, ProviderErrorKind};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Check {
    List,
    Inference,
}

pub struct Request {
    pub card: Card,
    pub check: Check,
    provider: ProviderConfig,
}

pub struct Report {
    pub check: Check,
    pub elapsed: Duration,
    pub result: std::result::Result<Vec<ModelInfo>, ProviderErrorKind>,
}
impl Library {
    pub fn request(&self, name: &str, model: Option<&str>, check: Check) -> Result<Request> {
        self.unchanged()?;
        let Resolved { card, provider } = resolve(name, &self.raw(name)?, model)?;
        if !card.ready {
            return Err(Error::Key);
        }
        if check == Check::Inference && card.model.is_none() {
            return Err(Error::Model);
        }
        if check == Check::List
            && !card.custom
            && !baiji_ai::find_vendor(card.vendor).is_some_and(|v| v.model_discovery)
        {
            return Err(Error::Unsupported);
        }
        Ok(Request {
            card,
            provider,
            check,
        })
    }
}

fn usable(mut list: Vec<ModelInfo>, secret: &str) -> Vec<ModelInfo> {
    let mut seen = std::collections::HashSet::new();
    let safe = |s: &str| {
        (secret.is_empty() || !s.contains(secret))
            && !s.contains("://")
            && !s.chars().any(|c| {
                c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
            })
    };
    list.retain_mut(|item| {
        if !valid_model(&item.id) || !safe(&item.id) || !seen.insert(item.id.clone()) {
            return false;
        }
        for attribute in [&mut item.display_name, &mut item.owned_by] {
            if attribute
                .as_ref()
                .is_some_and(|s| s.len() > 256 || !safe(s))
            {
                *attribute = None;
            }
        }
        item.max_output_tokens = item.max_output_tokens.filter(|n| *n > 0);
        true
    });
    list.truncate(4096);
    list
}

impl Request {
    async fn run(&self) -> std::result::Result<Vec<ModelInfo>, ProviderErrorKind> {
        let classify = |e: anyhow::Error| baiji_ai::classify_error(&e).kind;
        match self.check {
            Check::List => {
                let list = baiji_ai::list_models(&self.provider)
                    .await
                    .map_err(classify)?;
                Ok(usable(list, &self.provider.api_key))
            }
            Check::Inference => {
                let provider = baiji_ai::build_provider(self.provider.clone()).map_err(classify)?;
                let mut request = ChatRequest::new(vec![Message::user("Reply with OK.")]);
                // Reasoning providers can spend a very small budget before emitting any visible text.
                request.max_tokens = Some(256);
                let response = provider.chat(request).await.map_err(classify)?;
                if response.content.trim().is_empty()
                    || response.tool_calls.is_some_and(|v| !v.is_empty())
                {
                    return Err(ProviderErrorKind::Protocol);
                }
                Ok(vec![])
            }
        }
    }
    pub async fn execute(self) -> Report {
        let start = Instant::now();
        let result = tokio::time::timeout(Duration::from_secs(15), self.run())
            .await
            .unwrap_or(Err(ProviderErrorKind::Timeout));
        Report {
            check: self.check,
            elapsed: start.elapsed(),
            result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn drop_reflected_credentials_controls_and_duplicate_ids() {
        let items = ["useful", "hidden-key", "a\nb", "useful", "$KEY"].map(|id| ModelInfo {
            id: id.into(),
            display_name: Some("prefix-hidden-key".into()),
            ..Default::default()
        });
        let filtered = usable(items.into(), "hidden-key");
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].id, "useful");
        assert!(filtered[0].display_name.is_none());
    }
}
