//! 模型上下文的共享预算、估算和原文存储。这里不依赖 Agent 或具体工具。
mod budget;
mod store;

pub use budget::{
    CompactionPolicy, TextEstimate, TokenEstimate, anchored_estimate, estimate_text_tokens,
    estimate_tokens, in_run_budget,
};
pub use store::{
    DEFAULT_CTX_STORE_TTL, SpillWriter, contains_handle, open_stored, prune_ctx_store, retrieve,
    spill_to_store,
};

/// 每条 User 消息开启新轮次，前置的 System 摘要单独成轮。
pub fn same_turn(_: &baiji_ai::Message, next: &baiji_ai::Message) -> bool {
    next.role != baiji_ai::Role::User
}

/// Stub 和摘要都以保留区第一条消息为界，当前问题始终留在发送窗口中。
pub fn old_region_cutoff(
    messages: &[baiji_ai::Message],
    keep_recent_turns: usize,
) -> Option<usize> {
    let retained: usize = messages
        .chunk_by(same_turn)
        .rev()
        .take(keep_recent_turns.max(1))
        .map(<[_]>::len)
        .sum();
    (retained < messages.len()).then_some(messages.len() - retained)
}
