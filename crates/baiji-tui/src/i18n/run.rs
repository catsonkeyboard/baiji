//! Labels shared by the live status bar and local recovery guidance.
use super::Lang;
use baiji_harness::{TaskProgress, TaskStatus};

impl Lang {
    pub(crate) fn edit_group(self, index: usize, total: usize) -> String {
        match self {
            Self::En => format!("File {index}/{total} · Writes wait for all approvals"),
            Self::Zh => format!("文件 {index}/{total} · 全部审批通过后开始写入"),
        }
    }

    pub(crate) fn plan_label(self, steps: usize) -> String {
        match self {
            Self::En => format!("plan · {steps} steps + final check"),
            Self::Zh => format!("规划 · {steps} 个步骤和最终验收项"),
        }
    }

    fn run_label(self, en: &'static str, zh: &'static str) -> &'static str {
        if self == Self::Zh { zh } else { en }
    }

    pub(crate) fn model_activity(
        self,
        phase: baiji_agent::runtime::ModelPhase,
        seconds: u64,
    ) -> String {
        use baiji_agent::runtime::ModelPhase::*;
        let name = match phase {
            First => self.run_label("Waiting for model output", "等待模型输出"),
            Reasoning => self.run_label("Receiving reasoning", "接收推理内容"),
            Text => self.run_label("Receiving text", "接收回答"),
            ToolInput => self.run_label("Receiving tool arguments", "接收工具参数"),
            Finish => self.run_label("Finishing response", "等待响应结束"),
        };
        format!("{name} · {seconds}s")
    }

    pub(crate) fn running_status(self, turn: u32, tools: u32) -> String {
        match (self, turn) {
            (_, 0) => self.run_label("Preparing…", "准备中…").into(),
            (Self::Zh, _) => format!("第 {turn} 轮 · 工具 {tools} 次"),
            (Self::En, _) => format!(
                "Turn {turn} · {tools} {}",
                if tools == 1 { "tool" } else { "tools" }
            ),
        }
    }

    pub(crate) fn approval_status(self) -> &'static str {
        self.run_label("Awaiting approval", "等待批准")
    }

    pub(crate) fn stopping_status(self) -> &'static str {
        self.run_label("Stopping…", "正在停止…")
    }

    pub(crate) fn retry_status(self, attempt: u32, seconds: u64, kind: &str) -> String {
        let reason = match kind {
            "rate_limit" => self.run_label("rate limit", "请求限流"),
            "timeout" => self.run_label("timeout", "请求超时"),
            "transport" => self.run_label("connection lost", "连接中断"),
            "server" => self.run_label("server error", "服务异常"),
            "empty_response" => self.run_label("empty response", "空响应"),
            _ => self.run_label("request failed", "请求失败"),
        };
        match (self, seconds) {
            (Self::En, 0) => format!("Retry {attempt} in progress · {reason}"),
            (Self::Zh, 0) => format!("第 {attempt} 次重试中 · {reason}"),
            (Self::En, _) => format!("Retry {attempt} in {seconds}s · {reason} · Esc cancel"),
            (Self::Zh, _) => format!("{seconds} 秒后第 {attempt} 次重试 · {reason} · Esc 取消"),
        }
    }

    pub(crate) fn session_blocked(self, busy: bool, id: &str) -> String {
        let why = if busy {
            self.run_label(
                "Session in use. Wait for the other client to finish.",
                "会话正在使用，请等待另一个客户端结束。",
            )
        } else {
            self.run_label(
                "Session changed or could not be saved. Check the workspace and storage.",
                "会话已变更或保存失败，请检查工作区和存储。",
            )
        };
        let next = self.run_label("Reopen before continuing", "继续前重新打开会话");
        format!("{why}\n{next} · /resume {id}")
    }

    pub(crate) fn provider_hint(self, kind: &str) -> Option<&'static str> {
        match kind {
            "authentication" => Some(self.run_label(
                "Authentication failed. Check the active provider and API key in /models.",
                "认证失败，请在 /models 核对当前供应商和密钥。",
            )),
            "permission" => Some(self.run_label(
                "Access denied. Check model access and endpoint in /models.",
                "访问被拒绝，请在 /models 核对模型权限与端点。",
            )),
            _ => None,
        }
    }

    pub(crate) fn next_step(self, id: usize, done: usize, total: usize, stalled: u32) -> String {
        let label = self.run_label("Next", "下一项");
        let mut step = format!(" · {label} #{id} · {done}/{total}");
        if stalled > 0 {
            let warning = self.run_label("Stalled follow-ups", "无进展接力次数");
            step.push_str(&format!(" · {warning} {stalled}"));
        }
        step
    }

    pub(crate) fn partial_label(self) -> &'static str {
        self.run_label(
            "Incomplete reply · local preview only",
            "回答未完成 · 仅本地预览",
        )
    }

    pub(crate) fn recovery_hint(self, progress: &TaskProgress) -> Option<&'static str> {
        if !progress.can_continue && progress.assessment().1 != "answer_questions" {
            return None;
        }
        Some(match progress.assessment().1 {
            "repair_draft" => self.run_label(
                "Use /continue to repair the draft, then review it with /spec check.",
                "用 /continue 修订草稿，再用 /spec check 检查。"),
            "answer_questions" => self.run_label(
                "Review questions with /spec check and reply using /spec answer <reply>.",
                "请用 /spec check 查看问题，再用 /spec answer <回答> 补充需求。"),
            "review_permissions" => self.run_label(
                "Review the denied operation and /permissions before deciding whether to continue.",
                "请先检查被拒绝的操作和 /permissions，再决定是否继续。"),
            "inspect_edits" => self.run_label(
                "Review /changes and the failed edits. Use /continue to correct outstanding targets only.",
                "请用 /changes 核对已写入的文件，再用 /continue 修正未完成的修改。"),
            "verify" => self.run_label(
                "Check /verify last. Restart checks with /verify.",
                "用 /verify last 查看结果，用 /verify 重新验证。"),
            "replan" => self.run_label(
                "Review /progress and /todo. Use /todo next <id> to adjust the order before /continue.",
                "用 /progress 和 /todo 核对进度，可用 /todo next <编号> 调整顺序后再 /continue。"),
            "review_budget" => self.run_label(
                "Check /progress and /usage before starting a new budget with /continue.",
                "先用 /progress 和 /usage 核对预算，确认后可用 /continue 开启新预算。"),
            _ if matches!(progress.status, TaskStatus::Interrupted | TaskStatus::Failed) => self.run_label(
                "Check /progress and /changes before /continue. Reattach any required files or images.",
                "先用 /progress 和 /changes 核对进度与改动，再决定是否 /continue。需要的文件或图片请重新附加。"),
            _ => return None,
        })
    }

    pub(crate) fn summary_marker(self) -> &'static str {
        self.run_label("[conversation summary injected]", "[已载入会话摘要]")
    }
}
