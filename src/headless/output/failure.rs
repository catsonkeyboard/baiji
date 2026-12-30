//! Stable operational categories. Never serialize a provider body or error chain.
use super::Output;
use baiji_app::SessionConflict;
use serde_json::{Value, json};
use std::io;

pub(super) fn failure(code: &str, stage: &str, reason: Option<&anyhow::Error>) -> Value {
    let provider = reason.map(baiji_ai::classify_error);
    let message = match code {
        "invalid_arguments" => "Invalid command line. See baiji --help.",
        "output" => "Cannot publish a new output file or write the output stream.",
        "images" => {
            "Cannot prepare the requested images. Check workspace paths, formats and size limits."
        }
        "vision_model" => "Configure vision_model or use --model for an image request.",
        "references" => "Cannot prepare the requested workspace references.",
        "subscription" => "Install Codex CLI, run codex login and choose Sign in with ChatGPT.",
        "config" => "Invalid configuration or missing credentials. Run baiji --doctor.",
        "session" => "Session unavailable or outside the current project.",
        "session_busy" => "Another writer is using this session.",
        "session_changed" => "The session changed. Resume before retrying.",
        "clarification" => {
            "Open design questions. Run baiji spec check, then answer with --session and --clarify."
        }
        "design" => "No valid design was saved. Inspect the draft with baiji spec check.",
        "spec_approval" => {
            "Design missing, already approved or changed. Review the file and use its current digest."
        }
        "resume" => "The task is not ready to continue.",
        "prepare" => "Cannot prepare the model or runtime.",
        "unresolved_edits" => {
            "Some requested file changes remain unresolved. Review the failed edits before continuing."
        }
        "denied" => "One or more tools were denied.",
        "verification_failed" => "A verification check failed.",
        "verification_blocked" => "Verification was blocked.",
        "unverified" => "No applicable verification checks.",
        "cancelled" => "Execution cancelled.",
        "turn_limit" => "Task turn limit reached.",
        "request_budget" => "Task model request budget exhausted.",
        "token_limit" => "Task token limit reached.",
        "repeated_tools" => "Stopped repeated tool calls.",
        "no_progress" => "Stopped after repeated continuations without progress.",
        "empty_response" => "The model returned an empty answer.",
        "hook" => "A runtime hook failed.",
        "storage" => "Session storage failed.",
        "authentication" => "Provider authentication failed.",
        "permission" => "Provider permission denied.",
        "rate_limit" => "Provider rate limit reached.",
        "timeout" => "Provider request timed out.",
        "transport" => "Cannot reach the provider.",
        "server" => "Provider server error.",
        "request" => "Provider rejected the request.",
        "protocol" => "Invalid provider response.",
        _ => "Execution failed.",
    };
    json!({"code":code,"stage":stage,"message":message,
        "http_status":provider.and_then(|e|e.http_status),
        "retryable":provider.is_some_and(|e|e.retryable())})
}

impl Output {
    pub(super) fn error(&self, error: Option<&anyhow::Error>) -> Value {
        if self.broken || self.stage == "output" {
            return failure("output", "output", None);
        }
        if self.exit == 130 {
            return failure("cancelled", self.stage, None);
        }
        if let Some(err) = error {
            let code = if let Some(conflict) = err.downcast_ref::<SessionConflict>() {
                match conflict {
                    SessionConflict::Busy => "session_busy",
                    SessionConflict::Changed => "session_changed",
                }
            } else if err.downcast_ref::<baiji_app::vision::Error>()
                == Some(&baiji_app::vision::Error::Model)
            {
                "vision_model"
            } else if err.is::<baiji_app::SessionNotFound>() {
                "session"
            } else if self.stage == "runtime" {
                if err.is::<io::Error>() {
                    "storage"
                } else {
                    baiji_agent::error_kind(err)
                }
            } else if self.stage == "prepare"
                && baiji_ai::classify_error(err).kind != baiji_ai::ProviderErrorKind::Other
            {
                baiji_agent::error_kind(err)
            } else if self.stage == "arguments" {
                "invalid_arguments"
            } else {
                self.stage
            };
            return failure(code, self.stage, Some(err));
        }
        match self.exit {
            0 => Value::Null,
            2 if self.stage == "design" => failure("clarification", "design", None),
            2 if self.denied > 0 => failure("denied", "runtime", None),
            2 if self.unresolved_edits > 0 => failure("unresolved_edits", "runtime", None),
            2 => failure("verification_blocked", "verification", None),
            3 => failure("unverified", "verification", None),
            _ if self.exhausted => failure("turn_limit", "runtime", None),
            _ => failure("verification_failed", "verification", None),
        }
    }
}
