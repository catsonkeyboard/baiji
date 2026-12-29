//! Metadata-only observer. There is no message, argument, result, credential
//! or provider handle in a usage event.
use crate::{TaskUsage, ToolOutput};
use baiji_ai::Provider;

#[derive(Clone, Copy, Debug, Default)]
pub enum Source {
    #[default]
    Main,
    Subagent,
    Summary,
    Side,
    Review,
    Verification,
    External,
}
impl Source {
    pub fn name(self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::Subagent => "subagent",
            Self::Summary => "summary",
            Self::Side => "side",
            Self::Review => "review",
            Self::Verification => "verification",
            Self::External => "external",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Sample {
    Completion(TaskUsage),
    Tool {
        failed: bool,
        bytes_saved: u64,
        tokens_saved: u64,
    },
    Context {
        tokens_saved: u64,
    },
}
impl Sample {
    pub(crate) fn tool(output: &ToolOutput) -> Self {
        Self::Tool {
            failed: output.is_error,
            bytes_saved: output.bytes_saved(),
            tokens_saved: output.tokens_saved(),
        }
    }
}
pub trait UsageSink: Send + Sync {
    fn record(&self, source: Source, vendor: &str, model: &str, sample: Sample);
}
pub fn report(sink: &dyn UsageSink, source: Source, provider: &dyn Provider, sample: Sample) {
    let (vendor, model) = provider.serving_model();
    sink.record(source, vendor, model, sample);
}
