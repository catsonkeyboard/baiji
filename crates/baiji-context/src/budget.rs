use baiji_ai::Message;

fn window_budget(context_length: u64, max_output: u32, fraction: f64) -> usize {
    let available = (context_length as f64 * fraction) as u64;
    available.saturating_sub(max_output as u64).max(16_000) as usize
}

/// 运行中只在接近窗口时精简工具结果，独立于运行前的压缩开关。
pub fn in_run_budget(context_length: u64, max_output: u32) -> usize {
    window_budget(context_length, max_output, 0.85)
}

/// 文本估算可分块累积，舍入和固定开销只在读取总量时计入一次。
#[derive(Default)]
pub struct TextEstimate {
    ascii: usize,
    non_ascii: usize,
}

impl TextEstimate {
    pub fn push(&mut self, text: &str) {
        if text.is_ascii() {
            self.ascii += text.len();
        } else {
            for c in text.chars() {
                if c.is_ascii() {
                    self.ascii += 1;
                } else {
                    self.non_ascii += 1;
                }
            }
        }
    }

    pub fn tokens(&self) -> usize {
        self.ascii / 4 + self.non_ascii / 2 + 1
    }
}

/// 文本 token 估算（启发式，与 harness compaction 同一口径）：
/// ASCII ~0.25/字符，非 ASCII（CJK 等）~0.5/字符，+1 常数。
pub fn estimate_text_tokens(s: &str) -> usize {
    let mut estimate = TextEstimate::default();
    estimate.push(s);
    estimate.tokens()
}

/// 压缩策略
#[derive(Debug, Clone)]
pub struct CompactionPolicy {
    /// 估算 token 上限（超出触发压缩）
    pub max_estimated_tokens: usize,
    /// 保留的最近完整轮次数
    pub keep_recent_turns: usize,
}

impl Default for CompactionPolicy {
    fn default() -> Self {
        Self {
            max_estimated_tokens: 48_000,
            keep_recent_turns: 6,
        }
    }
}

impl CompactionPolicy {
    /// 按模型上下文窗口推导压缩阈值：窗口的 70%（token 估算本身有误差，且系统提示与
    /// 工具定义不在估算内）再扣除为输出预留的 `max_output` token。下限 16k。
    pub fn for_context(context_length: u64, max_output: u32) -> Self {
        Self {
            max_estimated_tokens: window_budget(context_length, max_output, 0.70),
            ..Self::default()
        }
    }
}

/// 估算消息列表的 token 数
pub fn estimate_tokens(messages: &[Message]) -> usize {
    messages
        .iter()
        .map(|m| {
            let content = estimate_text_tokens(&m.content);
            let tools = m
                .tool_calls
                .as_ref()
                .map(|calls| {
                    calls
                        .iter()
                        .map(|c| {
                            estimate_text_tokens(&c.name)
                                + estimate_text_tokens(&c.arguments.to_string())
                        })
                        .sum::<usize>()
                })
                .unwrap_or(0);
            let results = m
                .tool_results
                .as_ref()
                .map(|rs| {
                    rs.iter()
                        .map(|r| estimate_text_tokens(&r.content))
                        .sum::<usize>()
                })
                .unwrap_or(0);
            content + tools + results + 4
        })
        .sum()
}

/// 只缓存已估算的消息前缀。追加时只计算新增消息，重写前缀的调用方必须清空缓存。
#[derive(Default)]
pub struct TokenEstimate {
    count: usize,
    tokens: usize,
}

impl TokenEstimate {
    pub fn extend(&mut self, messages: &[Message]) -> usize {
        if self.count > messages.len() {
            self.reset();
        }
        self.tokens += estimate_tokens(&messages[self.count..]);
        self.count = messages.len();
        self.tokens
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// usage 锚定估算（参考 pi 的 estimateContextTokens）：锚点前的历史以厂商
/// 上报的真实占用为准，其后新增消息用字符估算补足——系统提示、工具定义、
/// tokenizer 差异全部体现在真实值里。返回 `(总量, 偏移)`；偏移 =
/// usage − 锚点前字符估算，可把各决策函数的预算收紧为
/// `预算 − 偏移`（估算+偏移 ≤ 预算 ⇔ 真实+尾部估算 ≤ 预算）。
/// 锚点越过消息尾部（历史被压缩缩短）返回 None = 陈旧，须回退全量估算。
pub fn anchored_estimate(
    messages: &[Message],
    usage_tokens: usize,
    anchor_len: usize,
) -> Option<(usize, usize)> {
    if anchor_len > messages.len() {
        return None;
    }
    let prefix = estimate_tokens(&messages[..anchor_len]);
    let offset = usage_tokens.saturating_sub(prefix);
    Some((
        prefix + estimate_tokens(&messages[anchor_len..]) + offset,
        offset,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incremental_estimate_matches_full_after_append_and_rewrite() {
        let mut cache = TokenEstimate::default();
        let mut messages = vec![Message::user("abc中文"), Message::assistant("ok")];
        assert_eq!(cache.extend(&messages), estimate_tokens(&messages));
        messages.push(Message::tool("x".repeat(4000)));
        assert_eq!(cache.extend(&messages), estimate_tokens(&messages));
        assert_eq!(cache.extend(&messages), estimate_tokens(&messages));
        messages[2] = Message::tool("short");
        cache.reset();
        assert_eq!(cache.extend(&messages), estimate_tokens(&messages));
        messages.truncate(1);
        assert_eq!(cache.extend(&messages), estimate_tokens(&messages));
    }

    #[test]
    fn budgets_reserve_output_and_keep_the_existing_floor() {
        assert_eq!(
            CompactionPolicy::for_context(100_000, 5000).max_estimated_tokens,
            65_000
        );
        assert_eq!(in_run_budget(100_000, 5000), 80_000);
        assert_eq!(in_run_budget(10_000, 12_000), 16_000);
    }
}
