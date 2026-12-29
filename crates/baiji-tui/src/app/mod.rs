//! TUI 应用状态与主循环

use anyhow::Result;
use baiji_agent::{AgentEvent, ConfirmationDecision};
use baiji_app::{Continuation, RunControl, RunRequest, RunSummary, SessionAction, SessionManager};
#[cfg(test)]
use baiji_harness::AgentHarness;
use crossterm::event::{Event as CrosstermEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

use crate::confirm::ConfirmDialog;
use crate::settings::{self, AutoContinueConfig, RuntimeSettings};
use crate::theme::Theme;

use wizard::wizard_input_step_intercept;

/// 聊天区的一行（逻辑行）。PartialEq 供渲染缓存校验条目是否变化
#[derive(Debug, Clone, PartialEq)]
pub enum ChatLine {
    User(String),
    /// 助手正文（Markdown 渲染）
    Assistant(String),
    /// 工具活动行：`● name(摘要)` / `⎿ 结果概述`（`⎿ ✗` 失败）
    Tool(String),
    /// 工具调用行 `● name(摘要)`（带调用 id）：并行工具的结果可能乱序到达，
    /// `⎿` 结果按 id 插回本行之下，而不是按到达顺序追加
    ToolCall {
        id: String,
        text: String,
    },
    /// edit/write 的内联 diff 块（紧跟其 `●` 行；失败时 ToolFinished 标记）
    Diff(crate::diff::DiffView),
    System(String),
}

impl ChatLine {
    pub fn user(content: impl Into<String>) -> Self {
        Self::User(content.into())
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self::Assistant(content.into())
    }
}

pub(crate) mod advice;
pub(crate) mod btw;
pub(crate) mod changes;
pub(crate) mod commands;
pub(crate) mod git;
mod helpers;
mod history;
pub(crate) mod images;
mod input;
pub(crate) mod interaction;
pub(crate) mod knowledge;
mod lifecycle;
pub(crate) mod lsp;
pub(crate) mod memory;
pub(crate) mod permissions;
mod pickers;
pub(crate) mod preferences;
pub(crate) mod profiles;
pub(crate) mod projects;
pub(crate) mod reader;
pub(crate) mod references;
mod setup;
pub(crate) mod skills;
mod slash;
pub(crate) mod subagents;
mod terminal;
pub(crate) mod usage;
mod verification;
mod wizard;

/// 聊天渲染（工具摘要 / 内联 diff / Markdown / 渲染缓存 / 确认弹窗 diff）的 App 级测试
#[cfg(test)]
mod chat_tests;
#[cfg(test)]
mod command_tests;
#[cfg(test)]
mod input_tests;
#[cfg(test)]
mod tests;

pub use helpers::{format_bytes, ghost_completion, sanitize_paste, slash_commands, split_slash};
pub(crate) use history::PromptHistory;
use input::InputBuffer;
// 输入框可视行布局（ui::draw_input 与 ↑↓ 行间移动共用同一套折行）
pub(crate) use input::{
    cursor_row_col as input_cursor, display_width as input_display_width,
    layout_rows as input_layout,
};
pub use pickers::{ConfirmBody, PendingConfirm, SessionPicker};
pub use setup::run_setup;
pub use subagents::SubagentsPanel;
pub use wizard::{ConfigWizard, WizardStep};

/// 粘贴守卫窗口：粘贴后这么短时间内到达的 Enter 属于粘贴内容（换行），不是提交
const PASTE_ENTER_GUARD: Duration = Duration::from_millis(150);
/// 首帧渲染前的输入框文本宽度假设（↑↓ 行间移动用；渲染后以真实宽度覆盖）
const DEFAULT_INPUT_WIDTH: usize = 76;

const UI_EVENT_CAPACITY: usize = 64;

/// UI 事件：键盘输入 / 粘贴 / Agent 事件
pub(crate) enum UiEvent {
    Key(KeyEvent),
    Mouse(crossterm::event::MouseEvent),
    Paste(String),
    Resize,
    InputClosed,
    Agent(AgentEvent),
    SessionBlocked {
        busy: bool,
    },
    Verifying(String),
    Verified {
        manual: bool,
        report: baiji_app::verification::Report,
    },
}

/// 只读历史只占用显示区，退出后原样恢复本项目的聊天和滚动位置。
struct HistoryPreview {
    project: String,
    lines: crate::ui::ChatHistory,
    scroll: usize,
    follow_bottom: bool,
}

pub struct App {
    preview: Option<HistoryPreview>,
    pub(crate) btw: Option<btw::Panel>,
    pub(crate) menu: Option<commands::Menu>,
    pub(crate) permissions_panel: Option<permissions::Panel>,
    session: SessionManager,
    verification: verification::State,
    lifecycle: lifecycle::Lifecycle,
    /// 与 todo 工具共享存储，渲染时不再争用运行期间持有的 harness 锁。
    todos: Option<Arc<baiji_harness::TodoStore>>,
    /// 最近一次 LLM 调用的真实上下文占用（厂商上报；0 = 尚无数据）
    context_tokens: u64,
    /// 运行中上下文预算镜像（token；0 = 未知）。ctx 百分比 = 占用 / 预算
    context_budget: u64,
    /// 用户 prompt 模板：(调用名, 描述)
    templates: Vec<(String, String)>,
    status_hint: String,
    theme: Theme,
    pub(crate) ui: baiji_app::config::UiConfig,
    pub(crate) hits: interaction::HitMap,
    pub(crate) reader: Option<reader::Panel>,
    jump_message: Option<(u64, usize)>,
    lines: crate::ui::ChatHistory,
    /// 多行输入框（文本 + 光标 + 粘贴占位符）
    input: InputBuffer,
    /// 提示词历史（↑↓ 召回；`~/.baiji/prompt-history/`，测试为纯内存）
    history: PromptHistory,
    /// 最近一次粘贴的时刻（粘贴守卫：紧随其后的 Enter 视为换行）
    last_paste: Option<Instant>,
    /// 输入框可视行滚动偏移（光标保持可见；渲染时更新）
    input_scroll: usize,
    /// 输入框文本区宽度（列；渲染时更新，↑↓ 按可视行移动光标用）
    input_width: usize,
    /// 滚动偏移；usize::MAX 为「贴底」哨兵，渲染时钳制
    scroll: usize,
    /// 视图是否跟随底部：用户上翻后为 false，新内容不再把视图拽回底部；
    /// 翻回底部（渲染钳制）或提交/Ctrl+End 时恢复
    follow_bottom: bool,
    /// 最近一次渲染钳制得到的底部偏移（哨兵态下上翻的起点）
    chat_bottom: usize,
    /// 聊天区可视高度（行；渲染时更新，PageUp/PageDown 翻页用）
    chat_viewport: u16,
    agent_running: bool,
    current_turn: u32,
    tool_calls: u32,
    /// 当前流式回答的累计文本（落定后并入 lines）
    streaming: String,
    /// 进行中的思考内容（只实时展示，不进入聊天记录）
    thinking: String,
    session_id: String,
    /// 取消令牌及引导队列按运行轮换。
    control: RunControl,
    /// 本次会话累计节省的上下文字节（工具输出压缩台账）
    bytes_saved: u64,
    /// 本次会话累计节省的 token 估算（与字节台账同源）
    tokens_saved: u64,
    /// 配置文件路径（/config 向导写回）
    config_path: std::path::PathBuf,
    /// 运行时设置摘要（来自 AppConfig，/status 展示）
    settings_summary: String,
    /// 自动接力配置（T4）
    auto: AutoContinueConfig,
    /// 本次接力链已用轮次（用户手动提交时清零；TurnStarted 累计）
    auto_turns: u32,
    /// 本次 run 是否被中断（中断后不再接力）
    run_interrupted: bool,
    /// 当前生效设置镜像（vendor/endpoint/model/key）
    settings: RuntimeSettings,
    external_commands: Vec<String>,
    /// 配置向导打开时为 Some
    wizard: Option<ConfigWizard>,
    /// 会话选择器打开时为 Some
    picker: Option<SessionPicker>,
    pub(crate) changes: Option<changes::Panel>,
    pub(crate) storage_prompt: Option<changes::StoragePrompt>,
    pub(crate) selection: baiji_app::references::Selection,
    active_attachments: usize,
    pub(crate) reference_panel: Option<references::Panel>,
    /// 子代理角色面板打开时为 Some
    pub(crate) subagents_panel: Option<SubagentsPanel>,
    /// 待裁决的 HITL 确认
    pending: Option<PendingConfirm>,
    /// 确认请求到达通道（来自 InteractiveApprover）
    confirm_rx: Option<UnboundedReceiver<ConfirmDialog>>,
    /// 启动时的工作目录（footer 行展示，~ 缩写）
    workdir: std::path::PathBuf,
    /// 启动时的 git 分支（向上查找 .git/HEAD）
    git_branch: Option<String>,
    pub(crate) projects: Option<projects::Panel>,
    project_service: Option<Arc<baiji_app::AgentService>>,
    pub(crate) usage: Option<usage::Panel>,
    budget_warnings: usage::Warnings,
    pub(crate) skills: Option<skills::Panel>,
    pub(crate) lsp: Option<lsp::Panel>,
    pub(crate) knowledge: Option<knowledge::Panel>,
    pub(crate) memory_panel: Option<memory::Panel>,
    pub(crate) images: images::State,
    pub(crate) profiles: Option<profiles::Panel>,
    pub(crate) preferences: Option<preferences::Panel>,
    pub(crate) advice: Option<advice::Panel>,
    pub(crate) git: git::State,
    /// 未提交变更条数（footer 行 `*N`；run 结束后异步刷新；None = 未知/非 git）
    git_dirty: Option<usize>,
    /// 未提交变更刷新结果的回送通道（事件循环注入，见 dirty_rx）
    dirty_tx: Option<UnboundedSender<git::Refresh>>,
    /// 渲染帧计数（驱动运行中指示器的旋转动画）
    frame: u64,
    /// 后台任务注册表（/tasks、/kill；headless 装配为 None）
    jobs: Option<Arc<baiji_app::JobRegistry>>,
    /// 本次会话累计工具调用次数（/usage；跨 run 累计）
    tools_total: u64,
    /// 界面文案（按 ui.language 选择；默认英文）
    strings: crate::i18n::Strings,
    /// 计划模式展示镜像（真值在 runtime；每帧渲染免锁）
    plan_mode: bool,
    /// 结构化计划已给出，等待用户输入 /plan approve。
    awaiting_plan: bool,
}

impl App {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        session: SessionManager,
        theme: Theme,
        confirm_rx: Option<UnboundedReceiver<ConfirmDialog>>,
        config_path: std::path::PathBuf,
        settings: RuntimeSettings,
        settings_summary: String,
        auto: AutoContinueConfig,
        jobs: Option<Arc<baiji_app::JobRegistry>>,
        lang: crate::i18n::Lang,
    ) -> Self {
        let session_id = session.info().map(|info| info.meta.id).unwrap_or_default();
        let workdir = session
            .workdir()
            .map(std::path::Path::to_owned)
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
        let status_hint = settings::status_hint(&settings);
        // Workspace templates must not intercept local recovery commands.
        let mut templates = session.template_list();
        templates.retain(|(name, _)| {
            !helpers::SLASH_COMMANDS
                .iter()
                .any(|(cmd, _, _)| name.eq_ignore_ascii_case(cmd))
        });
        let external_commands = session
            .external_agent_names()
            .into_iter()
            .filter(|name| {
                !slash_commands(lang).iter().any(|(cmd, _)| *cmd == name)
                    && !templates.iter().any(|(template, _)| template == name)
            })
            .collect();
        let plan_mode = session.plan_mode();
        let todos = session.todo_store();
        let context_budget = session.context_budget() as u64;
        Self {
            preview: None,
            btw: None,
            menu: None,
            permissions_panel: None,
            lifecycle: Default::default(),
            verification: verification::State {
                automatic: session.verification().automatic,
                ..Default::default()
            },
            session,
            todos,
            context_tokens: 0,
            context_budget,
            templates,
            status_hint,
            theme,
            ui: baiji_app::config::UiConfig {
                theme: if theme == Theme::light() {
                    "light"
                } else {
                    "dark"
                }
                .into(),
                language: if lang == crate::i18n::Lang::Zh {
                    "zh"
                } else {
                    "en"
                }
                .into(),
                ..Default::default()
            },
            hits: Default::default(),
            reader: None,
            jump_message: None,
            settings,
            external_commands,
            config_path,
            settings_summary,
            auto,
            auto_turns: 0,
            run_interrupted: false,
            wizard: None,
            // 空聊天区由欢迎屏兜底（快捷键提示在那里展示）
            lines: Default::default(),
            input: InputBuffer::new(),
            history: PromptHistory::in_memory(),
            last_paste: None,
            input_scroll: 0,
            input_width: DEFAULT_INPUT_WIDTH,
            scroll: usize::MAX,
            follow_bottom: true,
            chat_bottom: 0,
            chat_viewport: 0,
            agent_running: false,
            current_turn: 0,
            tool_calls: 0,
            tools_total: 0,
            streaming: String::new(),
            thinking: String::new(),
            session_id,
            control: RunControl::default(),
            bytes_saved: 0,
            tokens_saved: 0,
            picker: None,
            changes: None,
            storage_prompt: None,
            selection: Default::default(),
            active_attachments: 0,
            reference_panel: None,
            subagents_panel: None,
            pending: None,
            confirm_rx,
            workdir,
            git_branch: None,
            lsp: None,
            projects: None,
            project_service: None,
            usage: None,
            budget_warnings: Default::default(),
            skills: None,
            knowledge: None,
            memory_panel: None,
            images: images::State::default(),
            profiles: None,
            preferences: None,
            advice: None,
            git: Default::default(),
            git_dirty: None,
            dirty_tx: None,
            frame: 0,
            jobs,
            strings: crate::i18n::Strings::for_lang(lang),
            plan_mode,
            awaiting_plan: false,
        }
    }

    /// 注入提示词历史（lib::run 传入落盘历史；默认纯内存，测试不碰真实家目录）
    pub(crate) fn set_prompt_history(&mut self, history: PromptHistory) {
        self.history = history;
    }

    async fn load_workspace(&mut self) {
        {
            let history = self.session.history().await;
            if !history.is_empty() {
                self.rebuild_lines(&history);
            }
        }
        self.load_checkpoints();
        self.show_task_progress();
    }
    pub async fn run(&mut self) -> Result<()> {
        self.load_workspace().await;
        let mut terminal = ratatui::try_init()?;
        // bracketed paste（粘贴以事件送达）+ kitty 键盘协议（Shift+Enter 可区分）；
        // 退出与 panic 路径都会恢复（见 terminal.rs）
        terminal::enable_input_modes();
        let result = self.event_loop(&mut terminal).await;
        terminal::restore_input_modes();
        ratatui::restore();
        result
    }

    async fn event_loop(&mut self, terminal: &mut ratatui::DefaultTerminal) -> Result<()> {
        terminal.draw(|frame| crate::ui::draw(frame, self))?;
        let (ui_tx, mut ui_rx) = mpsc::channel(UI_EVENT_CAPACITY);

        // 键盘监听线程：crossterm read 是阻塞 IO，放到独立线程
        let key_tx = ui_tx.clone();
        std::thread::spawn(move || {
            while let Ok(event) = crossterm::event::read() {
                let forwarded = match event {
                    // 只处理按下/重复（Windows 与 kitty 事件类型上报会额外送达松开事件）
                    CrosstermEvent::Key(key) if key.kind != KeyEventKind::Release => {
                        Some(UiEvent::Key(key))
                    }
                    CrosstermEvent::Mouse(mouse)
                        if matches!(
                            mouse.kind,
                            crossterm::event::MouseEventKind::Down(_)
                                | crossterm::event::MouseEventKind::ScrollDown
                                | crossterm::event::MouseEventKind::ScrollUp
                        ) =>
                    {
                        Some(UiEvent::Mouse(mouse))
                    }
                    CrosstermEvent::Paste(text) => Some(UiEvent::Paste(text)),
                    CrosstermEvent::Resize(..) => Some(UiEvent::Resize),
                    _ => None,
                };
                if let Some(event) = forwarded
                    && key_tx.blocking_send(event).is_err()
                {
                    return;
                }
            }
            let _ = key_tx.blocking_send(UiEvent::InputClosed);
        });

        /// select! 各分支产出（统一在 select 之后处理，避免借用冲突）
        enum LoopEvent {
            Tick,
            Project(projects::Result),
            Budget(Option<Vec<baiji_app::usage::Budget>>),
            Inputs,
            Dialog(ConfirmDialog),
            Models,
            Sessions,
            Images(images::Loaded),
            References(anyhow::Result<references::Loaded>),
            /// 未提交变更数刷新结果（Some(n) / None=非 git 或失败）
            Dirty(git::Refresh),
            Git(baiji_app::git::Result<git::Loaded>),
            Advice(baiji_app::git::Result<advice::Update>),
        }

        // 确认通道移到局部：None 时该分支恒 pending
        let mut confirm_rx = self.confirm_rx.take();
        // 未提交变更数通道：启动时与每次 run 结束后各刷一次
        let (dirty_tx, mut dirty_rx) = mpsc::unbounded_channel::<git::Refresh>();
        self.dirty_tx = Some(dirty_tx);
        self.spawn_dirty_refresh();

        // 不额外等待凑批，只合并已经排队的增量重绘；键盘和粘贴事件保持原顺序。
        const FRAME_BATCH: usize = 32;
        let mut inputs = Vec::with_capacity(FRAME_BATCH);
        loop {
            terminal::sync_mouse(self.ui.mouse);
            // An idle editor only wakes for actual input, resize or async results.
            if !self.agent_running {
                self.budget_warnings.schedule(&self.session);
            }
            let animate = self.agent_running;
            let next_dialog = async {
                match confirm_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            };
            let next_dirty = async { dirty_rx.recv().await };

            let event = tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(250)), if animate => LoopEvent::Tick,
                result = projects::Panel::receive(&mut self.projects)=>LoopEvent::Project(result),
                _ = reader::Panel::receive(&mut self.reader)=>LoopEvent::Models,
                _ = usage::Panel::receive(&mut self.usage) => LoopEvent::Models,
                alerts = self.budget_warnings.receive()=>LoopEvent::Budget(alerts),
                _ = skills::Panel::receive(&mut self.skills) => LoopEvent::Models,
                _ = lsp::Panel::receive(&mut self.lsp)=>LoopEvent::Models,
                _ = knowledge::Panel::receive(&mut self.knowledge) => LoopEvent::Models,
                result = self.images.receive() => LoopEvent::Images(result),
                _ = profiles::Panel::receive(&mut self.profiles) => LoopEvent::Models,
                _ = btw::Panel::receive(&mut self.btw) => LoopEvent::Tick,
                count = ui_rx.recv_many(&mut inputs, FRAME_BATCH) => {
                    if count == 0 { return Ok(()); }
                    LoopEvent::Inputs
                },
                dialog = next_dialog => match dialog {
                    Some(dialog) => LoopEvent::Dialog(dialog),
                    // 审批人已退出（通道关闭）：不再关注
                    None => LoopEvent::Tick,
                },
                result = advice::Panel::receive(&mut self.advice) => LoopEvent::Advice(result),
                result = Self::receive_git(&mut self.git) => LoopEvent::Git(result),
                result = Self::receive_references(&mut self.reference_panel) => LoopEvent::References(result),
                _ = SessionPicker::receive_search(&mut self.picker) => LoopEvent::Sessions,
                _ = ConfigWizard::receive_models(&mut self.wizard) => LoopEvent::Models,
                dirty = next_dirty => match dirty {
                    Some(count) => LoopEvent::Dirty(count),
                    None => LoopEvent::Tick,
                },
            };

            match event {
                LoopEvent::Tick => {
                    self.budget_warnings.schedule(&self.session);
                    if terminal.draw(|frame| crate::ui::draw(frame, self)).is_err() {
                        return Ok(());
                    }
                }
                LoopEvent::Project(result) => {
                    if self.apply_project(result).await {
                        // Old approvals and pending Git refreshes belong to the old root.
                        confirm_rx = self.confirm_rx.take();
                        let (tx, rx) = mpsc::unbounded_channel();
                        dirty_rx = rx;
                        self.dirty_tx = Some(tx);
                        self.spawn_dirty_refresh();
                        // The next normal draw diffs the full screen. Terminal::clear
                        // also queries the cursor, racing our input reader.
                    }
                    terminal.draw(|frame| crate::ui::draw(frame, self))?;
                }
                LoopEvent::Budget(alerts) => {
                    self.show_budget_warnings(alerts);
                    terminal.draw(|frame| crate::ui::draw(frame, self))?;
                }
                LoopEvent::Inputs => {
                    let mut batch = inputs.drain(..);
                    while let Some(input) = batch.next() {
                        match input {
                            UiEvent::Resize => {}
                            UiEvent::InputClosed => {
                                self.control.cancel.cancel();
                                self.dismiss_pending(ConfirmationDecision::Deny(
                                    "input closed".into(),
                                ));
                                return Ok(());
                            }
                            UiEvent::Key(key) => {
                                if self.handle_key(key, &ui_tx).await {
                                    return Ok(());
                                }
                            }
                            UiEvent::Mouse(mouse) => {
                                if let Some(key) = self.wheel_key(mouse) {
                                    self.handle_key(key, &ui_tx).await;
                                } else {
                                    self.mouse(mouse);
                                }
                            }
                            UiEvent::Paste(text) => self.handle_paste(text),
                            UiEvent::Verifying(cmd) => {
                                self.lines.push(ChatLine::System(format!("→ {cmd}")));
                                self.scroll_to_bottom();
                            }
                            UiEvent::Verified { manual, report } => {
                                self.finish_verification(manual, report, &ui_tx)
                            }
                            UiEvent::SessionBlocked { busy } => {
                                self.session_blocked(busy);
                            }
                            UiEvent::Agent(event) => {
                                let delta = matches!(
                                    event,
                                    AgentEvent::TextDelta { .. }
                                        | AgentEvent::ReasoningDelta { .. }
                                );
                                self.on_agent_event(event, &ui_tx);
                                if delta && !batch.as_slice().is_empty() {
                                    continue;
                                }
                            }
                        }
                        if terminal.draw(|frame| crate::ui::draw(frame, self)).is_err() {
                            return Ok(());
                        }
                    }
                }
                LoopEvent::Dialog(dialog) => {
                    if dialog.reply.is_closed() {
                        continue;
                    }
                    // 新请求顶掉未裁决的旧请求（按 Deny 处理）
                    self.dismiss_pending(ConfirmationDecision::Deny(
                        "superseded by another request".to_string(),
                    ));
                    self.show_confirmation(dialog);
                    terminal.draw(|frame| crate::ui::draw(frame, self)).ok();
                }
                LoopEvent::Images(result) => {
                    self.show_images(result);
                    terminal.draw(|frame| crate::ui::draw(frame, self))?;
                }
                LoopEvent::References(result) => {
                    self.show_references(result);
                    terminal.draw(|frame| crate::ui::draw(frame, self))?;
                }
                LoopEvent::Models | LoopEvent::Sessions => {
                    if terminal.draw(|frame| crate::ui::draw(frame, self)).is_err() {
                        return Ok(());
                    }
                }
                LoopEvent::Advice(result) => {
                    self.show_advice(result);
                    terminal.draw(|frame| crate::ui::draw(frame, self))?;
                }
                LoopEvent::Git(result) => {
                    self.show_git(result);
                    terminal.draw(|frame| crate::ui::draw(frame, self))?;
                }
                LoopEvent::Dirty(refresh) => {
                    self.refreshed(refresh);
                    if terminal.draw(|frame| crate::ui::draw(frame, self)).is_err() {
                        return Ok(());
                    }
                }
            }
        }
    }

    /// 处理按键。返回 true 表示退出主循环。
    async fn handle_key(&mut self, key: KeyEvent, ui_tx: &mpsc::Sender<UiEvent>) -> bool {
        // Ctrl+C 全局退出
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.control.cancel.cancel();
            self.dismiss_pending(ConfirmationDecision::Deny("app exit".to_string()));
            return true;
        }

        if self.reader.is_some() {
            self.reader_key(key);
            return false;
        }
        if self.usage.is_some() {
            self.usage_key(key);
            return false;
        }
        if self.projects.is_some() {
            self.project_key(key);
            return false;
        }
        if self.skills.is_some() {
            self.skills_key(key);
            return false;
        }
        if self.lsp.is_some() {
            self.lsp_key(key);
            return false;
        }
        if self.knowledge.is_some() {
            self.index_key(key);
            return false;
        }
        if self.memory_panel.is_some() {
            self.memory_key(key);
            return false;
        }
        if self.images.panel.is_some() {
            self.image_key(key, ui_tx);
            return false;
        }
        if self.profiles.is_some() {
            self.profiles_key(key);
            return false;
        }
        if self.preferences.is_some() {
            self.preference_key(key, ui_tx);
            return false;
        }
        if self.advice.is_some() {
            self.advice_key(key);
            return false;
        }
        if self.git.panel.is_some() {
            self.git_key(key);
            return false;
        }
        if self.permissions_panel.is_some() {
            self.permission_key(key);
            return false;
        }
        if self.btw.is_some() {
            self.btw_key(key.code);
            return false;
        }
        if self.menu.is_some() {
            self.menu_key(key);
            return false;
        }
        if self.preview.is_some() {
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    if let Some(saved) = self.preview.take() {
                        self.lines = saved.lines;
                        self.scroll = saved.scroll;
                        self.follow_bottom = saved.follow_bottom;
                    }
                }
                KeyCode::Up => self.scroll_up(1),
                KeyCode::Down => self.scroll_down(1),
                KeyCode::PageUp => self.scroll_up(self.page_size()),
                KeyCode::PageDown => self.scroll_down(self.page_size()),
                KeyCode::Home => self.scroll_to_top(),
                KeyCode::End => self.jump_to_bottom(),
                _ => {}
            }
            return false;
        }

        if self.storage_prompt.is_some() {
            self.storage_key(key);
            return false;
        }
        if self.changes.is_some() {
            self.handle_changes_key(key).await;
            return false;
        }
        if self.reference_panel.is_some() {
            return self.handle_reference_key(key, ui_tx).await;
        }

        // 会话选择器模式
        if self.picker.is_some() {
            return self.handle_picker_key(key).await;
        }

        // 子代理角色面板模式
        if self.subagents_panel.is_some() {
            self.handle_subagents_key(key, ui_tx);
            return false;
        }

        // 向导使用独立的单行缓冲区，不进入聊天草稿、历史或命令补全。
        if let Some(wizard) = &mut self.wizard {
            if wizard.step.is_input() && !wizard_input_step_intercept(key.code) {
                Self::edit_key(&mut wizard.input, key);
                return false;
            }
            return self.handle_wizard_key(key, ui_tx).await;
        }

        // 确认对话框优先拦截
        if self.pending.is_some() {
            if self.approval_command_key(key) {
                return false;
            }
            if self.verification.running && key.code == KeyCode::Esc {
                self.control.cancel.cancel();
            }
            self.handle_confirm_key(key);
            return false;
        }

        if self.shortcut(key) {
            return false;
        }
        // 粘贴守卫：部分终端在 bracketed paste 之后补发一个回车——
        // 紧随粘贴到达的 Enter 属于粘贴内容，按换行处理而非提交
        let after_paste = self
            .last_paste
            .take()
            .is_some_and(|at| at.elapsed() < PASTE_ENTER_GUARD);
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);

        match key.code {
            KeyCode::Char('v') if ctrl => self.image_command("paste"),
            KeyCode::Char('g') if ctrl => self.image_command("capture"),
            KeyCode::Esc if !self.images.batch.is_empty() => self.images.clear(),
            KeyCode::Esc => {
                if self.agent_running {
                    self.control.cancel.cancel();
                    self.lines.push(ChatLine::System(
                        self.strings.run_cancel_requested.to_string(),
                    ));
                } else if self.awaiting_plan {
                    self.awaiting_plan = false;
                    self.lines.push(ChatLine::System(
                        self.strings.plan_confirm_cancelled.to_string(),
                    ));
                } else if !self.input.is_empty() {
                    // 有草稿时 Esc 先清空草稿；空输入再按 Esc 才退出（防误触丢稿）
                    self.input.clear();
                    self.history.reset_draft();
                } else {
                    return true;
                }
            }
            // 换行：Shift+Enter（需 kitty 键盘协议）/ Alt+Enter / 粘贴尾随回车
            KeyCode::Enter if shift || alt || after_paste => self.input.insert_newline(),
            KeyCode::Enter => {
                // 行尾 `\` 续行：任何终端都可用的换行兜底
                if self.input.consume_backslash_continuation() {
                    return false;
                }
                return self.submit_input(ui_tx).await;
            }
            // Ctrl+J（LF）：不依赖修饰键上报的换行
            KeyCode::Char('j') if ctrl => self.input.insert_newline(),
            KeyCode::Tab => {
                // Tab 接受输入框里的灰色补全（ghost）——补全为完整命令 + 尾随空格
                if let Some((name, _)) = self.slash_ghost() {
                    self.input.set(format!("/{name} "));
                } else if !self.complete_argument() {
                    self.complete_reference();
                }
            }
            // 聊天区滚动：Shift+↑↓ 一行、PageUp/PageDown 一页、Ctrl+Home/End 顶/底
            KeyCode::Up if shift => self.scroll_up(1),
            KeyCode::Down if shift => self.scroll_down(1),
            KeyCode::PageUp => self.scroll_up(self.page_size()),
            KeyCode::PageDown => self.scroll_down(self.page_size()),
            KeyCode::Home if ctrl => self.scroll_to_top(),
            KeyCode::End if ctrl => self.jump_to_bottom(),
            // ↑↓：多行内容行间移动光标 → 到顶/底后走提示词历史；Alt/Ctrl+↑↓ 直接召回
            KeyCode::Up => self.input_up(ctrl || alt),
            KeyCode::Down => self.input_down(ctrl || alt),
            _ => {
                Self::edit_key(&mut self.input, key);
            }
        }
        false
    }

    /// Enter 提交：斜杠命令分发 / 运行中转 steering / 否则发起新 run。返回 true = 退出
    async fn submit_input(&mut self, ui_tx: &mpsc::Sender<UiEvent>) -> bool {
        if (self.verification.running || self.lifecycle.pending.is_some())
            && !split_slash(self.input.text().trim()).is_some_and(|(cmd, _)| {
                lifecycle::local(cmd)
                    || git::local(cmd)
                    || matches!(
                        cmd,
                        "btw" | "help" | "context" | "permissions" | "subagents" | "usage"
                    )
            })
        {
            self.lines
                .push(ChatLine::System(self.strings.cmd_blocked_running.into()));
            return false;
        }
        // 占位符展开回粘贴原文后再提交
        let text = self.input.expanded().trim().to_string();
        if text == "/" {
            self.input.clear();
            self.open_help("");
            return false;
        }
        if self.intercept_images(&text) || text.is_empty() || self.review_references(&text) {
            return false;
        }
        self.submit_prepared(ui_tx, text, None).await
    }

    async fn submit_prepared(
        &mut self,
        ui_tx: &mpsc::Sender<UiEvent>,
        text: String,
        references: Option<baiji_app::references::References>,
    ) -> bool {
        if !self.images.batch.is_empty() {
            self.review_images(text, references);
            return false;
        }
        if let Some((cmd, args)) = split_slash(&text) {
            // Never record side questions (including invalid ones) in prompt
            // history. Looking up a command also preserves a pending plan.
            if advice::local(cmd)
                || git::local(cmd)
                || matches!(
                    cmd,
                    "btw"
                        | "help"
                        | "context"
                        | "permissions"
                        | "settings"
                        | "models"
                        | "route"
                        | "memory"
                        | "index"
                        | "lsp"
                        | "skills"
                        | "subagents"
                        | "projects"
                        | "usage"
                        | "chat"
                        | "copy"
                        | "prompts"
                        | "keys"
                        | "ui"
                )
            {
                let quit = self.dispatch_slash(cmd, args, ui_tx, None).await;
                if self.btw.is_some() || self.menu.is_some() {
                    self.input.clear();
                } else if self.reader.is_none() {
                    self.jump_to_bottom();
                }
                return quit;
            }
            if self.invalid_arguments(cmd, args) {
                self.jump_to_bottom();
                return false;
            }
            if !self.command_names().iter().any(|name| name == cmd) {
                self.unknown_command(cmd);
                self.jump_to_bottom();
                return false;
            }
        }
        if !matches!(split_slash(&text), Some(("progress", "")))
            && !matches!(split_slash(&text), Some(("plan", arg)) if arg.eq_ignore_ascii_case("approve"))
        {
            self.awaiting_plan = false;
        }
        self.history.record(&text);
        // 斜杠命令（/model /config /status /help …）。
        // 用户 prompt 模板（/name 参数）不在此处理：当作普通消息交给 Harness 展开
        let is_template = split_slash(&text)
            .is_some_and(|(cmd, _)| self.templates.iter().any(|(name, _)| name == cmd));
        if let Some((cmd, args)) = split_slash(&text).filter(|_| !is_template) {
            self.input.clear();
            let quit = self.dispatch_slash(cmd, args, ui_tx, references).await;
            self.jump_to_bottom();
            return quit; // /quit 请求退出
        }
        self.input.clear();
        if self.agent_running {
            // 运行中：作为 steering 注入（run 结束仍未消费的会在结束时自动补发）
            self.control.steering.push(&text);
            self.lines.push(ChatLine::System(crate::i18n::fill(
                self.strings.steering_prefix_tpl,
                &[&text],
            )));
        } else {
            self.lines.push(ChatLine::user(&text));
            self.auto_turns = 0; // 用户手动输入 = 新的接力链
            self.spawn_referenced(text, ui_tx.clone(), references);
        }
        self.jump_to_bottom();
        false
    }

    /// 纯编辑键（主输入框与向导输入步骤共用）。返回是否处理
    fn edit_key(input: &mut InputBuffer, key: KeyEvent) -> bool {
        let mods = key.modifiers;
        let ctrl = mods.contains(KeyModifiers::CONTROL);
        let alt = mods.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Char('a') if ctrl => input.move_line_start(),
            KeyCode::Char('e') if ctrl => input.move_line_end(),
            KeyCode::Char('u') if ctrl => {
                input.delete_to_line_start();
            }
            KeyCode::Char('k') if ctrl => {
                input.delete_to_line_end();
            }
            KeyCode::Char('w') if ctrl => {
                input.delete_word_back();
            }
            // macOS 终端 Option+←/→ 常以 ESC b / ESC f 送达
            KeyCode::Char('b') if alt && !ctrl => input.move_word_left(),
            KeyCode::Char('f') if alt && !ctrl => input.move_word_right(),
            KeyCode::Char(c) if is_text_input(c, mods) => input.insert_char(c),
            KeyCode::Backspace if ctrl || alt => {
                input.delete_word_left();
            }
            KeyCode::Backspace => {
                input.backspace();
            }
            KeyCode::Delete => {
                input.delete();
            }
            KeyCode::Left if ctrl || alt => input.move_word_left(),
            KeyCode::Left => input.move_left(),
            KeyCode::Right if ctrl || alt => input.move_word_right(),
            KeyCode::Right => input.move_right(),
            KeyCode::Home => input.move_line_start(),
            KeyCode::End => input.move_line_end(),
            _ => return false,
        }
        true
    }

    /// 在输入框可视行间移动光标（保持显示列）；已在首/末行时返回 false
    fn move_input_row(&mut self, up: bool) -> bool {
        match input::vertical_move(self.input.text(), self.input.cursor(), self.input_width, up) {
            Some(pos) => {
                self.input.set_cursor(pos);
                true
            }
            None => false,
        }
    }

    /// ↑：多行内容先在可视行间移动光标；到顶后，输入为空或正显示某条历史时召回更旧的一条；
    /// `explicit`（Alt/Ctrl+↑）不论内容直接召回，并暂存手头草稿（↓ 越过最新一条时恢复）
    fn input_up(&mut self, explicit: bool) {
        if !explicit && self.move_input_row(true) {
            return;
        }
        let current = self.input.expanded();
        let browsing = current.is_empty() || explicit || self.history.contains(&current);
        if browsing
            && let Some(entry) = self.history.older(&current, explicit)
            && entry != current
        {
            self.input.set(entry);
            return;
        }
        // 非历史草稿已在首行（或已是最旧一条）：光标到开头
        self.input.move_buffer_start();
    }

    /// ↓：多行内容先在可视行间移动光标；到底后，正显示历史时切到更新的一条，
    /// 越过最新一条恢复草稿（无草稿则清空）
    fn input_down(&mut self, explicit: bool) {
        if !explicit && self.move_input_row(false) {
            return;
        }
        let current = self.input.expanded();
        if let Some(entry) = self.history.newer(&current) {
            self.input.set(entry);
            return;
        }
        self.input.move_buffer_end();
    }

    /// 确认对话框按键：y 允许 / a 全部允许 / n 或 Esc 拒绝
    fn handle_confirm_key(&mut self, key: KeyEvent) {
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
        {
            return;
        }
        if let Some(pending) = &mut self.pending {
            let offset = match key.code {
                KeyCode::Up => pending.scroll.saturating_sub(1),
                KeyCode::Down => pending.scroll.saturating_add(1),
                KeyCode::PageUp => pending.scroll.saturating_sub(pending.page),
                KeyCode::PageDown => pending.scroll.saturating_add(pending.page),
                KeyCode::Home => 0,
                KeyCode::End => pending.max_scroll,
                _ => pending.scroll,
            };
            pending.scroll = offset.min(pending.max_scroll);
        }
        if key.code == KeyCode::Char('p') && key.modifiers == KeyModifiers::NONE {
            self.permissions_command("");
            return;
        }
        let decision = match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => Some(ConfirmationDecision::Allow),
            KeyCode::Char('a') | KeyCode::Char('A') => Some(ConfirmationDecision::AllowAll),
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                Some(ConfirmationDecision::Deny("user declined".to_string()))
            }
            _ => None,
        };
        if let Some(mut decision) = decision {
            if (self.verification.running
                || self.pending.as_ref().is_some_and(|p| p.reason.is_some()))
                && matches!(decision, ConfirmationDecision::AllowAll)
            {
                decision = ConfirmationDecision::Allow;
            }
            self.resolve_confirmation(decision);
        }
    }

    fn show_confirmation(&mut self, dialog: ConfirmDialog) {
        let pending = PendingConfirm::from_dialog(dialog);
        // 两条通道到达顺序不固定。工具先到时，用审批快照替换建议中的差异。
        if let ConfirmBody::Diff(view) = &pending.body
            && view.file.is_some()
            && !view.tool_id.is_empty()
            && let Some(index) = self
                .lines
                .iter()
                .rposition(|l| matches!(l, ChatLine::ToolCall { id, .. } if *id == view.tool_id))
        {
            if let Some(ChatLine::Diff(current)) = self.lines.get_mut(index + 1)
                && current.tool_id == view.tool_id
            {
                *current = view.inline();
            } else {
                self.lines.insert(index + 1, ChatLine::Diff(view.inline()));
            }
        }
        self.pending = Some(pending);
    }

    fn dismiss_pending(&mut self, decision: ConfirmationDecision) {
        if self
            .permissions_panel
            .as_ref()
            .is_some_and(|p| p.from_approval)
        {
            self.permissions_panel = None;
        }
        self.lifecycle.approval_input = None;
        self.lifecycle.approval_note = None;
        if let Some(pending) = self.pending.take() {
            let _ = pending.reply.send(decision);
        }
    }

    // ---- 配置向导 ----

    async fn set_plan_mode(&mut self, on: bool) {
        self.plan_mode = on;
        self.awaiting_plan = false;
        self.session.set_plan_mode(on);
        if on {
            self.lines
                .push(ChatLine::System(self.strings.plan_on.to_string()));
        } else {
            self.lines
                .push(ChatLine::System(self.strings.plan_off.to_string()));
        }
    }

    /// 只接受当前会话待审批计划的显式批准。工具的逐项授权仍由运行时执行。
    async fn approve_plan(&mut self, ui_tx: mpsc::Sender<UiEvent>) {
        if self.agent_running || !self.plan_mode || !self.awaiting_plan {
            self.lines
                .push(ChatLine::System(self.strings.plan_not_ready.into()));
            return;
        }
        self.set_plan_mode(false).await;
        self.lines.push(ChatLine::System(crate::i18n::fill(
            self.strings.plan_execute_tpl,
            &[&baiji_harness::PLAN_EXECUTE_PROMPT.to_string()],
        )));
        self.auto_turns = 0;
        self.spawn_run(baiji_harness::PLAN_EXECUTE_PROMPT.to_string(), ui_tx);
    }

    // ---- 向导列表行（供键处理与渲染共用）----

    // ---- 会话选择器 ----

    fn open_picker(&mut self, query: &str) {
        if self.agent_running {
            self.lines
                .push(ChatLine::System(self.strings.busy_picker.to_string()));
            return;
        }
        match self.session.session_library() {
            Ok(lib) => {
                let tagged = self
                    .session
                    .info()
                    .is_some_and(|info| info.meta.project.is_some());
                self.picker = Some(SessionPicker::open(lib, &self.session_id, tagged, query));
            }
            Err(error) => self.lines.push(ChatLine::System(error.to_string())),
        }
    }

    fn reset_session_state(&mut self) {
        self.reader = None;
        self.jump_message = None;
        self.control.permissions = None;
        self.selection = Default::default();
        self.active_attachments = 0;
        self.lifecycle = Default::default();
        self.verification.last = None;
        self.verification.repairs = 0;
        self.verification.denied = false;
        if let Some(history) = self.session.change_history() {
            history.reset();
        }
        self.load_checkpoints();
        self.awaiting_plan = false;
        self.auto_turns = 0;
        self.context_tokens = 0;
        self.bytes_saved = 0;
        self.tokens_saved = 0;
        self.tools_total = 0;
    }

    async fn switch_session(&mut self, session_id: &str) {
        let result = match self.session.foreign_history(session_id).await {
            Ok(Some(history)) => {
                self.preview = Some(HistoryPreview {
                    project: history.meta.project.unwrap_or_default(),
                    lines: std::mem::take(&mut self.lines),
                    scroll: self.scroll,
                    follow_bottom: self.follow_bottom,
                });
                self.rebuild_lines(&history.messages);
                self.jump_to_bottom();
                return;
            }
            Ok(None) => self.session.resume(session_id).await,
            Err(error) => Err(error),
        };
        match result {
            Ok(session) => {
                self.reset_session_state();
                self.rebuild_lines(&session.messages);
                self.session_id = session.meta.id.clone();
                let title = session.meta.title.clone().unwrap_or_default();
                self.lines.push(ChatLine::System(crate::i18n::fill(
                    self.strings.cmd_session_switched_tpl,
                    &[&self.session_id, &title],
                )));
                self.show_task_progress();
            }
            Err(e) => {
                self.lines.push(ChatLine::System(crate::i18n::fill(
                    self.strings.cmd_session_fail_tpl,
                    &[&e],
                )));
            }
        }
        self.jump_to_bottom();
    }

    /// 分叉并回退 `turns_back` 轮；被丢弃的那条提问回填到输入框，便于修改后重发
    async fn fork_session(&mut self, turns_back: usize) {
        let result = self.session.rewind(turns_back).await;
        match result {
            Ok((session, dropped)) => {
                let new_id = session.meta.id;
                self.session_id = new_id.clone();
                self.rebuild_lines(&session.messages);
                self.reset_session_state();
                self.lines.push(ChatLine::System(if turns_back == 0 {
                    crate::i18n::fill(self.strings.cmd_branch_done_tpl, &[&new_id])
                } else {
                    crate::i18n::fill(
                        self.strings.cmd_fork_done_tpl,
                        &[&new_id, &turns_back.to_string()],
                    )
                }));
                if let Some(input) = dropped {
                    self.input.set(input); // 多行原样回填
                }
            }
            Err(e) => self.lines.push(ChatLine::System(crate::i18n::fill(
                self.strings.cmd_fork_fail_tpl,
                &[&e],
            ))),
        }
        self.jump_to_bottom();
    }

    async fn branch_session(&mut self) {
        let result = self.session.branch().await;
        match result {
            Ok(new_id) => {
                self.reset_session_state();
                self.session_id = new_id.clone();
                self.lines.push(ChatLine::System(crate::i18n::fill(
                    self.strings.cmd_branch_done_tpl,
                    &[&new_id],
                )));
            }
            Err(e) => {
                self.lines.push(ChatLine::System(crate::i18n::fill(
                    self.strings.cmd_fork_fail_tpl,
                    &[&e],
                )));
            }
        }
        self.jump_to_bottom();
    }

    /// 由会话历史重建聊天行（切换/分叉会话）：与实时事件同一套工具摘要与内联 diff。
    /// 优先使用结构化状态；仅对没有 status 的旧会话按文本推断。
    fn rebuild_lines(&mut self, messages: &[baiji_ai::Message]) {
        use baiji_ai::Role;
        self.lines.clear();
        // tool_call_id → 工具名（结果行的概述按工具区分）
        let mut call_names: std::collections::HashMap<&str, &str> =
            std::collections::HashMap::new();
        for msg in messages {
            match msg.role {
                Role::User => self.lines.push(ChatLine::user(&msg.content)),
                Role::Assistant => {
                    if !msg.content.is_empty() {
                        self.lines.push(ChatLine::assistant(&msg.content));
                    }
                    for call in msg.tool_calls.iter().flatten() {
                        call_names.insert(call.id.as_str(), call.name.as_str());
                        self.push_tool_started(&call.id, &call.name, &call.arguments);
                    }
                }
                Role::Tool => {
                    for result in msg.tool_results.iter().flatten() {
                        let name = call_names
                            .get(result.tool_call_id.as_str())
                            .copied()
                            .unwrap_or("");
                        let is_error = result
                            .status
                            .map(baiji_agent::ToolStatus::is_error)
                            .unwrap_or_else(|| {
                                crate::tool_display::output_looks_failed(name, &result.content)
                            });
                        self.push_tool_finished(
                            &result.tool_call_id,
                            name,
                            &result.content,
                            is_error,
                        );
                    }
                }
                Role::System => {
                    self.lines
                        .push(ChatLine::System(self.strings.lang.summary_marker().into()));
                }
            }
        }
        self.streaming.clear();
    }

    /// 处理 Agent 事件（`ui_tx` 供自动接力发起下一次 run）
    fn handle_agent_event(&mut self, event: AgentEvent, ui_tx: &mpsc::Sender<UiEvent>) {
        if !matches!(
            event,
            AgentEvent::RetryScheduled { .. } | AgentEvent::StreamRestarted
        ) {
            self.lifecycle.retry = None;
        }
        match event {
            AgentEvent::TurnStarted { turn } => {
                if self.verification.repairs > 0 {
                    self.verification.repair_turns += 1;
                }
                self.auto_turns += 1; // 接力链预算（用户手动提交时清零）
                self.current_turn = turn;
            }
            // 持久化层的内部事件（Harness 不转发），UI 无需处理
            AgentEvent::MessageCommitted { .. } => {}
            AgentEvent::RetryScheduled {
                attempt,
                delay_ms,
                kind,
            } => {
                self.lifecycle.retry = Some(lifecycle::RetryWait {
                    attempt,
                    kind,
                    started: Instant::now(),
                    delay: Duration::from_millis(delay_ms),
                });
            }
            AgentEvent::StreamRestarted => {
                self.streaming.clear();
                self.thinking.clear();
            }
            AgentEvent::UsageReported {
                input_tokens,
                output_tokens,
            } => {
                self.context_tokens = input_tokens as u64 + output_tokens as u64;
            }
            AgentEvent::TextDelta { text } => {
                // 答案开始输出：思考过程让位
                self.thinking.clear();
                self.streaming.push_str(&text);
                self.scroll_to_bottom();
            }
            AgentEvent::ReasoningDelta { text } => {
                self.thinking.push_str(&text);
                self.scroll_to_bottom();
            }
            AgentEvent::ToolStarted { id, name, args } => {
                self.thinking.clear();
                // 本轮已流出的正文先落定：保持「正文 → 工具调用 → 下一轮正文」的时间顺序
                //（否则多轮正文首尾相接地堆在全部工具行之后）
                let text = std::mem::take(&mut self.streaming);
                if !text.trim().is_empty() {
                    self.lines.push(ChatLine::assistant(text));
                }
                self.push_tool_started(&id, &name, &args);
                self.scroll_to_bottom();
            }
            AgentEvent::ToolFinished {
                id,
                name,
                output,
                is_error,
                original_bytes,
                original_tokens,
                ..
            } => {
                self.tool_calls += 1;
                self.tools_total += 1; // /usage 台账（跨 run 累计）
                if let Some(original) = original_bytes {
                    self.bytes_saved = self
                        .bytes_saved
                        .saturating_add(original.saturating_sub(output.len() as u64));
                }
                if let Some(original) = original_tokens {
                    let delivered = baiji_agent::estimate_text_tokens(&output) as u64;
                    self.tokens_saved = self
                        .tokens_saved
                        .saturating_add(original.saturating_sub(delivered));
                }
                self.push_tool_finished(&id, &name, &output, is_error);
                self.scroll_to_bottom();
            }
            AgentEvent::TurnFinished { .. } => self.thinking.clear(),
            AgentEvent::RunCompleted { answer } => {
                if !self.streaming.is_empty() {
                    self.lines
                        .push(ChatLine::assistant(std::mem::take(&mut self.streaming)));
                } else if !answer.is_empty() {
                    self.lines.push(ChatLine::assistant(&answer));
                }
                self.finish_run();
                self.awaiting_plan = self.plan_mode
                    && !self.control.cancel.is_cancelled()
                    && helpers::has_plan_steps(&answer);
                if self.awaiting_plan {
                    self.lines
                        .push(ChatLine::System(self.strings.plan_awaiting.to_string()));
                }
                if !answer.is_empty() {
                    self.maybe_auto_continue(ui_tx.clone());
                }
            }
            AgentEvent::RunFailed { error } => {
                self.keep_partial_reply();
                let error = self.recovery_preview(&error);
                self.lines.push(ChatLine::System(crate::i18n::fill(
                    self.strings.run_error_tpl,
                    &[&error],
                )));
                self.finish_run();
                self.suggest_recovery();
            }
            AgentEvent::Interrupted => {
                self.streaming.clear();
                self.thinking.clear();
                self.lines
                    .push(ChatLine::System(self.strings.run_cancelled.to_string()));
                self.run_interrupted = true; // 中断后本次接力链终止
                self.finish_run();
                self.suggest_recovery();
            }
        }
    }

    /// `● name(摘要)` 行 + edit/write 的内联 diff（建议中的改动，ToolStarted 即展示）
    fn push_tool_started(&mut self, id: &str, name: &str, args: &serde_json::Value) {
        let summary = crate::tool_display::tool_summary(name, args, &self.strings);
        self.lines.push(ChatLine::ToolCall {
            id: id.to_string(),
            text: if summary.is_empty() {
                format!("● {name}")
            } else {
                format!("● {name}({summary})")
            },
        });
        if self.preview.is_none() {
            let diff = match self.pending.as_ref().map(|p| &p.body) {
                Some(ConfirmBody::Diff(view)) if view.file.is_some() && view.tool_id == id => {
                    Some(view.inline())
                }
                _ => crate::diff::DiffView::from_tool(
                    id,
                    name,
                    args,
                    Some(crate::diff::INLINE_DIFF_CAP),
                ),
            };
            if let Some(diff) = diff {
                self.lines.push(ChatLine::Diff(diff));
            }
        }
    }

    /// `⎿` 结果概述行，按调用 id 配对：插到同 id 的 `●` 行（及其 diff）之下——
    /// 并行工具（join_all）的 ToolFinished 可能乱序到达。找不到同 id 的调用行
    /// （空 id / 历史已清空）时按到达顺序追加。失败时把该调用的 diff 标为未应用
    fn push_tool_finished(&mut self, id: &str, name: &str, output: &str, is_error: bool) {
        // 工具名已在 ● 行出现过；⎿ 行只给结果概述，出错时带 ✗ 前缀
        let summary = crate::tool_display::result_summary(name, output, is_error, &self.strings);
        let mark = if is_error { "✗ " } else { "" };
        let result = ChatLine::Tool(format!("⎿ {mark}{summary}"));
        // 最近一次同 id 的调用（部分厂商跨轮复用 call_0 之类的 id，取最新的一次）
        let call = (!id.is_empty())
            .then(|| {
                self.lines
                    .iter()
                    .rposition(|l| matches!(l, ChatLine::ToolCall { id: i, .. } if i == id))
            })
            .flatten();
        let Some(call) = call else {
            self.lines.push(result);
            let index = self.lines.len() - 1;
            self.lines.remember_result(index, index, output, is_error);
            return;
        };
        let mut at = call + 1;
        while let Some(ChatLine::Diff(diff)) = self.lines.get_mut(at) {
            if diff.tool_id != id {
                break;
            }
            if is_error {
                diff.failed = true;
            }
            at += 1;
        }
        self.lines.insert(at, result);
        self.lines.remember_result(call, at, output, is_error);
    }

    fn recovery_preview(&self, text: &str) -> String {
        let (body, cut, _) = reader::bounded_preview(text, &self.settings.api_key, 4096);
        let mut shown = crate::markdown::sanitize(&body);
        if cut {
            shown.push('…');
        }
        shown
    }

    fn keep_partial_reply(&mut self) {
        let text = std::mem::take(&mut self.streaming);
        if text.trim().is_empty() {
            return;
        }
        let preview = self.recovery_preview(&text);
        self.lines.push(ChatLine::System(format!(
            "{}\n{preview}",
            self.strings.lang.partial_label()
        )));
    }

    fn session_blocked(&mut self, busy: bool) {
        // Retrying a stale session can lose queued corrections. Do not run
        // follow-ups or checks until the user reopens the saved session.
        self.keep_partial_reply();
        self.lifecycle.pending = None;
        self.verification.conversation = false;
        self.control.permissions = None;
        self.dismiss_pending(ConfirmationDecision::Deny("session unavailable".into()));
        self.finish_run();
        self.restore_steering_draft();
        self.lines.push(ChatLine::System(
            self.strings.lang.session_blocked(busy, &self.session_id),
        ));
    }

    fn suggest_recovery(&mut self) {
        if self.verification.conversation
            && self.control.steering.is_empty()
            && let Some(progress) = self.session.task_progress()
            && let Some(hint) = self.strings.lang.recovery_hint(&progress)
        {
            self.lines.push(ChatLine::System(hint.into()));
        }
    }

    fn finish_run(&mut self) {
        self.lifecycle.retry = None;
        self.thinking = String::new();
        self.streaming = String::new();
        self.budget_warnings.schedule(&self.session);
        self.agent_running = false;
        if self.images.running.take().is_some() || self.session.routing_report().is_some() {
            if let Some(report) = self.session.routing_report()
                && report.fallbacks > 0
            {
                self.lines
                    .push(ChatLine::System(self.strings.lang.route_result(&report)));
            }
            self.context_tokens = 0;
            self.context_budget = self.session.context_budget() as u64;
        }
        self.current_turn = 0;
        self.tool_calls = 0;
        self.scroll_to_bottom();
        // run 可能改动了工作区：异步刷新未提交变更数（不阻塞渲染）
        self.spawn_dirty_refresh();
    }

    /// 自动接力（T4）：run 正常结束且 todo 仍有未完成项、轮次未超上限时，
    /// 以固定输入继续（用户可见、进入历史；Esc 可随时终止链）
    fn maybe_auto_continue(&mut self, ui_tx: mpsc::Sender<UiEvent>) {
        if self.agent_running {
            return;
        }
        let next = match self.session.continuation(
            self.auto,
            self.auto_turns,
            self.run_interrupted || self.control.cancel.is_cancelled(),
        ) {
            Continuation::Stop => return,
            Continuation::Continue(prompt) => prompt,
            Continuation::BudgetExhausted => {
                if let Err(error) = self.session.record_turn_limit() {
                    self.task_error(error);
                }
                self.lines.push(ChatLine::System(crate::i18n::fill(
                    self.strings.auto_stopped_tpl,
                    &[&self.auto.max_turns.to_string()],
                )));
                return;
            }
        };
        let used = self.auto_turns.to_string();
        let max = self.auto.max_turns.to_string();
        let mut notice = crate::i18n::fill(self.strings.auto_continue_tpl, &[&used, &max]);
        if let Some(task) = self.session.task_progress()
            && let Some(id) = task.next_id
        {
            notice.push_str(&self.strings.lang.next_step(
                id,
                task.done,
                task.total,
                task.stagnant_runs,
            ));
        }
        self.lines.push(ChatLine::System(notice));
        self.scroll_to_bottom();
        self.spawn_run(next.to_owned(), ui_tx);
    }

    /// 软贴底：视图本就跟随底部时才回底——用户上翻阅读时，流式回答/工具活动不把视图拽走
    fn scroll_to_bottom(&mut self) {
        if self.follow_bottom {
            self.scroll = usize::MAX; // 哨兵值，渲染时钳制
        }
    }

    /// 硬回底（提交 / Ctrl+End / 会话切换）：恢复跟随
    fn jump_to_bottom(&mut self) {
        self.follow_bottom = true;
        self.scroll = usize::MAX;
    }

    fn scroll_to_top(&mut self) {
        self.follow_bottom = false;
        self.scroll = 0;
    }

    /// 上翻 `rows` 行（离开底部即停止跟随）。内容不足一屏时无处可翻：保持跟随
    fn scroll_up(&mut self, rows: usize) {
        let current = if self.scroll == usize::MAX {
            self.chat_bottom
        } else {
            self.scroll
        };
        if current == 0 {
            return;
        }
        self.follow_bottom = false;
        self.scroll = current.saturating_sub(rows);
    }

    /// 下翻 `rows` 行；越过底部时由渲染钳制（clamp_chat_scroll）并恢复跟随
    fn scroll_down(&mut self, rows: usize) {
        if self.scroll != usize::MAX {
            self.scroll = self.scroll.saturating_add(rows);
        }
    }

    /// 翻页步长：聊天区可视高度 − 2（保留两行上下文）
    fn page_size(&self) -> usize {
        (self.chat_viewport as usize).saturating_sub(2).max(1)
    }

    /// Agent 事件入口（事件循环调用）：先渲染/更新状态，run 结束时再做 steering 兜底
    fn on_agent_event(&mut self, event: AgentEvent, ui_tx: &mpsc::Sender<UiEvent>) {
        let ends_run = event.is_terminal();
        if matches!(&event, AgentEvent::ToolStarted{name,..} if matches!(name.as_str(),"write"|"edit"))
        {
            self.verification.attempted = true;
        }
        let completed = matches!(&event,AgentEvent::RunCompleted{answer} if !answer.is_empty());
        if matches!(&event,AgentEvent::ToolFinished{status,..} if status.is_denied()) {
            self.verification.denied = true;
        }
        if ends_run && self.lifecycle.pending.is_some() && matches!(event, AgentEvent::Interrupted)
        {
            self.streaming.clear();
            self.thinking.clear();
            self.finish_run();
        } else {
            self.handle_agent_event(event, ui_tx);
        }
        if ends_run {
            if self.finish_intervention() {
                self.control.permissions = None;
                return;
            }

            if !self.agent_running
                && let Some(count) = self.session.change_history().and_then(|h| h.take_summary())
            {
                self.lines.push(ChatLine::System(crate::i18n::fill(
                    self.strings.lang.changes().hint,
                    &[&count],
                )));
                self.scroll_to_bottom();
            }
            self.storage_warning();
            self.after_task(completed, ui_tx);
            self.resubmit_leftover_steering(ui_tx);
            if !self.agent_running {
                self.control.permissions = None;
            }
        }
    }

    /// run 结束（完成/失败/中断）时队列里仍有未被消费的 steering（典型：最终回答流式
    /// 输出期间输入的）：合并为下一条用户消息立即发起新 run——steering 永不丢失。
    /// 中断时同样补发：先输入纠正、再按 Esc = 「停下，改做这个」（redirect 语义）。
    /// 已因自动接力等开了新 run 时无事可做（spawn_run 已把遗留消息转入新队列）
    fn resubmit_leftover_steering(&mut self, ui_tx: &mpsc::Sender<UiEvent>) -> bool {
        if self.agent_running {
            return false;
        }
        if self.session.task_progress().is_some_and(|p| {
            matches!(
                p.blocker,
                Some(
                    baiji_harness::TaskBlock::TokenLimit
                        | baiji_harness::TaskBlock::RepeatedTools
                        | baiji_harness::TaskBlock::NoProgress
                )
            )
        }) {
            self.restore_steering_draft();
            return false;
        }
        let pending = self.control.steering.drain();
        if pending.is_empty() {
            return false;
        }
        let text = pending.join("\n\n");
        self.lines
            .push(ChatLine::System(self.strings.steering_resubmit.to_string()));
        self.lines.push(ChatLine::user(&text));
        self.auto_turns = 0; // 用户输入发起 = 新的接力链
        self.spawn_run(text, ui_tx.clone());
        self.jump_to_bottom();
        true
    }

    fn spawn_run(&mut self, text: String, ui_tx: mpsc::Sender<UiEvent>) {
        self.spawn_referenced(text, ui_tx, None);
    }

    fn spawn_referenced(
        &mut self,
        text: String,
        ui_tx: mpsc::Sender<UiEvent>,
        references: Option<baiji_app::references::References>,
    ) {
        self.spawn_action(
            SessionAction::Conversation(RunRequest {
                references,
                ..RunRequest::text(text)
            }),
            ui_tx,
        );
    }

    /// 本地命令和对话复用事件转发、取消令牌与终结状态。禁止替换正在运行的任务。
    fn spawn_action(&mut self, action: SessionAction, ui_tx: mpsc::Sender<UiEvent>) {
        if self.agent_running {
            self.lines
                .push(ChatLine::System(self.strings.cmd_blocked_running.into()));
            return;
        }
        self.agent_running = true;
        self.run_interrupted = false;
        self.awaiting_plan = false; // 新一轮开始，旧的批准待办作废

        self.lifecycle.snapshot = self.session.workflow_snapshot();
        let inherited = self.control.permissions.take();
        let mut control = self.control.next_run();
        self.active_attachments = match &action {
            SessionAction::Conversation(request) => request
                .references
                .as_ref()
                .filter(|refs| !refs.items().is_empty())
                .map_or(0, |refs| refs.tokens()),
            SessionAction::RetrySubagent { .. } | SessionAction::ExternalAgent { .. } => 0,
        };
        self.verification.conversation = matches!(action, SessionAction::Conversation(_));
        if self.verification.conversation {
            if self.auto_turns == 0 {
                self.verification.denied = false;
                self.verification.attempted = false;
                self.verification.repairs = 0;
                self.verification.repair_turns = 0;
                if let Some(history) = self.session.change_history() {
                    history.begin_task();
                }
            }
            control.followup = self.auto_turns > 0;
            if self.verification.repairs == 0 {
                control.permissions = Some(if control.followup {
                    inherited.unwrap_or_default()
                } else {
                    Default::default()
                });
                self.control.permissions = control.permissions.clone();
            }
            control.turn_limit = if self.verification.repairs > 0 {
                Some(self.remaining_repairs())
            } else {
                self.session.remaining_turns(self.auto, self.auto_turns)
            };
        }
        let session = self.session.clone();
        let internal_error = self.strings.run_internal_error;
        let lang = self.strings.lang;
        tokio::spawn(async move {
            use futures::FutureExt as _;
            let run = session.run_streaming(action, &control, |event| async {
                let _ = ui_tx.send(UiEvent::Agent(event)).await;
            });
            // 插件或模型 panic 也要复位运行态，不能让交互界面永远停在运行中。
            let result = std::panic::AssertUnwindSafe(run)
                .catch_unwind()
                .await
                .unwrap_or_else(|_| Err(anyhow::anyhow!(internal_error)));
            if let Err(e) = &result {
                let conflict = e.downcast_ref::<baiji_app::SessionConflict>();
                if conflict.is_some() || session.requires_resume() {
                    let busy = matches!(conflict, Some(baiji_app::SessionConflict::Busy));
                    let _ = ui_tx.send(UiEvent::SessionBlocked { busy }).await;
                    return;
                }
                let kind = baiji_agent::error_kind(e);
                tracing::error!(kind, "agent run failed");
                if let Some(hint) = lang.provider_hint(kind) {
                    let _ = ui_tx
                        .send(UiEvent::Agent(AgentEvent::RunFailed { error: hint.into() }))
                        .await;
                    return;
                }
            }
            let _ = ui_tx
                .send(UiEvent::Agent(RunSummary::terminal(result)))
                .await;
        });
    }

    /// 状态栏左半：运行状态（旋转指示器由 ui 按帧计数拼上）
    pub(crate) fn verifying(&self) -> bool {
        self.verification.running
    }

    pub(crate) fn status_left(&self) -> String {
        let lang = self.strings.lang;
        if self.agent_running
            && (self.lifecycle.pending.is_some() || self.control.cancel.is_cancelled())
        {
            return lang.stopping_status().into();
        }
        if self.pending.is_some() {
            return lang.approval_status().into();
        }
        if self.verification.running {
            return lang.verification().running.into();
        }
        if self.agent_running {
            if let Some(retry) = &self.lifecycle.retry {
                return lang.retry_status(retry.attempt, retry.remaining_seconds(), retry.kind);
            }
            let mut status = lang.running_status(self.current_turn, self.tool_calls);
            if let Some(r) = self.session.subagent_runs()
                && r.active_count() > 0
            {
                status.push_str(&format!(
                    " · {} {} {}",
                    self.ui.binding("subagents").to_uppercase(),
                    self.strings.lang.child(crate::i18n::subagents::Word::Jobs),
                    r.active_count()
                ));
            }
            status
        } else {
            self.strings.status_ready.to_string()
        }
    }

    /// 状态栏右半：会话与运行台账（各项在无数据时省略）
    pub(crate) fn status_right(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if self.plan_mode {
            parts.push(
                if self.awaiting_plan {
                    self.strings.status_plan_await
                } else {
                    self.strings.status_plan_readonly
                }
                .to_string(),
            );
        }
        if self.bytes_saved > 0 {
            parts.push(crate::i18n::fill(
                self.strings.status_saved_tpl,
                &[&format_bytes(self.bytes_saved), &self.tokens_saved],
            ));
        }
        if self.auto.enabled && self.auto_turns > 0 {
            parts.push(crate::i18n::fill(
                self.strings.status_auto_tpl,
                &[&self.auto_turns, &self.auto.max_turns],
            ));
        }
        parts.push(crate::i18n::fill(
            self.strings.status_session_tpl,
            &[&self.session_id],
        ));
        parts.join(" · ")
    }

    // 访问器供 ui 模块渲染
    pub(crate) fn sync_chat(&mut self, width: usize) -> usize {
        self.lines
            .configure(self.ui.layout == "compact", self.ui.fold_tools);
        self.lines.sync(
            width,
            &self.theme,
            &self.strings,
            &self.thinking,
            &self.streaming,
        );
        if let Some((id, offset)) = self.jump_message.take()
            && let Some(row) = self.lines.row_of(id)
        {
            self.follow_bottom = false;
            self.scroll = row.saturating_sub(offset);
        }
        self.lines.total_rows()
    }

    pub(crate) fn chat_window(
        &mut self,
        top: usize,
        height: usize,
    ) -> Vec<ratatui::text::Line<'static>> {
        self.lines.window(top, height)
    }

    /// 计划模式（展示镜像；门控真相在 AgentRuntime）
    pub(crate) fn plan_mode(&self) -> bool {
        self.plan_mode
    }

    /// 计划已给出，等待 /plan approve
    pub(crate) fn awaiting_plan(&self) -> bool {
        self.awaiting_plan
    }

    pub(crate) fn input(&self) -> &str {
        self.input.text()
    }

    /// 输入框缓冲区（渲染：光标、占位符高亮）
    pub(crate) fn input_buffer(&self) -> &InputBuffer {
        &self.input
    }

    pub(crate) fn input_scroll(&self) -> usize {
        self.input_scroll
    }

    /// 渲染回写：输入框滚动偏移与文本区宽度
    pub(crate) fn set_input_view(&mut self, scroll: usize, width: usize) {
        self.input_scroll = scroll;
        self.input_width = width.max(1);
    }

    /// 渲染回写：聊天区可视高度（翻页步长）
    pub(crate) fn set_chat_viewport(&mut self, height: u16) {
        self.chat_viewport = height;
    }

    /// 每次重排刷新真实底部。跟随状态在缩放时保留，手动上翻则保持视口。
    pub(crate) fn clamp_chat_scroll(&mut self, bottom: usize) -> usize {
        self.chat_bottom = bottom;
        if self.follow_bottom || self.scroll >= bottom {
            self.follow_bottom = true;
            self.scroll = bottom;
        }
        self.scroll
    }

    /// 是否有覆盖层（会话选择器 / 子代理面板 / 向导 / 确认弹窗）：此时不显示输入框光标
    pub(crate) fn overlay_active(&self) -> bool {
        self.reader.is_some()
            || self.usage.is_some()
            || self.projects.is_some()
            || self.skills.is_some()
            || self.lsp.is_some()
            || self.knowledge.is_some()
            || self.memory_panel.is_some()
            || self.images.panel.is_some()
            || self.profiles.is_some()
            || self.preferences.is_some()
            || self.advice.is_some()
            || self.git.panel.is_some()
            || self.btw.is_some()
            || self.menu.is_some()
            || self.picker.is_some()
            || self.subagents_panel.is_some()
            || self.wizard.is_some()
            || self.pending.is_some()
    }

    pub(crate) fn agent_running(&self) -> bool {
        self.agent_running
    }

    pub(crate) fn theme(&self) -> Theme {
        self.theme
    }

    /// 界面文案（渲染与命令输出共用）
    pub(crate) fn strings(&self) -> &crate::i18n::Strings {
        &self.strings
    }

    /// 输入框 footer 行的设置提示（"智谱 GLM · glm-4.7"）
    pub(crate) fn hint(&self) -> std::borrow::Cow<'_, str> {
        if let Some(model) = &self.images.running {
            return model.as_str().into();
        }
        let task = self.session.route_purpose(false);
        let actual = if self.agent_running {
            self.session.routing_report().and_then(|r| r.selected)
        } else {
            None
        };
        if let Some(d) = actual.or_else(|| self.session.route_destination(task)) {
            return format!("{} · {} / {}", task.name(), d.vendor, d.model).into();
        }
        self.status_hint.as_str().into()
    }

    /// 启动时的工作目录（~ 缩写后的展示串）
    pub(crate) fn workdir_display(&self) -> String {
        let path = self.workdir.display().to_string();
        std::env::var("HOME")
            .ok()
            .filter(|home| !home.is_empty() && path.starts_with(home.as_str()))
            .map(|home| format!("~{}", &path[home.len()..]))
            .unwrap_or(path)
    }

    /// 启动时的 git 分支（非仓库时 None）
    pub(crate) fn git_branch(&self) -> Option<&str> {
        self.git_branch.as_deref()
    }

    /// 未提交变更条数（footer 行 `*N`；None = 未知 / 非 git 仓库）
    pub(crate) fn git_dirty(&self) -> Option<usize> {
        self.git_dirty
    }

    /// 运行中上下文预算镜像（token；0 = 未知）
    pub(crate) fn context_budget(&self) -> u64 {
        self.context_budget
    }

    /// 上下文占用占预算的整百分比（无 usage 数据或预算未知 → None）
    pub(crate) fn context_percent(&self) -> Option<u16> {
        if self.context_tokens == 0 || self.context_budget == 0 {
            return None;
        }
        Some(((self.context_tokens * 100) / self.context_budget).clamp(0, 999) as u16)
    }

    /// 渲染帧计数 +1（旋转指示器动画）
    pub(crate) fn bump_frame(&mut self) {
        self.frame = self.frame.wrapping_add(1);
    }

    pub(crate) fn frame(&self) -> u64 {
        self.frame
    }

    /// 当前任务清单快照（右上角悬浮面板；运行中也直接读取工具的实时状态）。
    pub(crate) fn todo_items(&self) -> Vec<baiji_harness::TodoItem> {
        self.todos
            .as_ref()
            .map(|todos| todos.items())
            .unwrap_or_default()
    }

    /// 会话是否尚无内容（欢迎屏兜底展示）
    pub(crate) fn is_fresh(&self) -> bool {
        self.lines.is_empty() && self.streaming.is_empty()
    }

    pub(crate) fn preview_project(&self) -> Option<&str> {
        self.preview.as_ref().map(|view| view.project.as_str())
    }

    pub(crate) fn picker(&self) -> Option<&SessionPicker> {
        self.picker.as_ref()
    }

    pub(crate) fn picker_rows(&self) -> Option<Vec<String>> {
        self.picker
            .as_ref()
            .map(|p| p.display_rows(&self.session_id, self.strings.picker_no_title))
    }

    pub(crate) fn pending_confirm(&self) -> Option<&PendingConfirm> {
        self.pending.as_ref()
    }

    pub(crate) fn pending_confirm_mut(&mut self) -> Option<&mut PendingConfirm> {
        self.pending.as_mut()
    }

    /// 子代理面板展示行（手风琴式：选中角色附描述与提示词预览）
    pub(crate) fn subagents_rows(&self) -> Option<Vec<String>> {
        let panel = self.subagents_panel.as_ref()?;
        let roles = self.session.subagents();
        let mut rows: Vec<String> = Vec::new();
        for (i, role) in roles.iter().enumerate() {
            let mark = if i == panel.selected { "▸ " } else { "  " };
            rows.push(format!(
                "{mark}{:<16} model:{:<10} think:{:<7} turns:{:<4} tools:{}",
                role.name,
                self.child_model(Some(&role.name))
                    .as_ref()
                    .or(role.model.as_ref())
                    .map(String::as_str)
                    .unwrap_or(self.strings.subagents_inherit),
                role.thinking.map(|t| t.effort()).unwrap_or("-"),
                role.max_turns
                    .map(|t| t.to_string())
                    .unwrap_or_else(|| self.strings.subagents_default.into()),
                role.tools
                    .as_ref()
                    .map(|t| t.len().to_string())
                    .unwrap_or_else(|| self.strings.subagents_all.into()),
            ));
            if i == panel.selected {
                if !role.description.is_empty() {
                    rows.push(format!("    {}", role.description));
                }
                if !role.system_prompt.is_empty() {
                    let preview: String = role.system_prompt.chars().take(160).collect();
                    rows.push(crate::i18n::fill(
                        self.strings.subagents_prompt_preview_tpl,
                        &[&preview.trim_end().to_string()],
                    ));
                }
            }
        }
        if roles.is_empty() {
            rows.push(self.strings.subagents_empty1.into());
            rows.push(self.strings.subagents_empty2.into());
        }
        Some(rows)
    }

    /// 子代理角色目录提示行（面板脚注）
    pub(crate) fn subagents_dirs_hint(&self) -> Option<String> {
        self.subagents_panel.as_ref()?;
        let dirs = self.session.subagent_dirs();
        let joined = if dirs.is_empty() {
            "(disabled)".to_string()
        } else {
            dirs.iter()
                .map(|d| d.display().to_string())
                .collect::<Vec<_>>()
                .join(" · ")
        };
        Some(crate::i18n::fill(
            self.strings.subagents_dirs_tpl,
            &[&joined],
        ))
    }

    /// 子代理面板选中项（渲染高亮用）
    pub(crate) fn subagents_selected(&self) -> Option<usize> {
        self.subagents_panel.as_ref().map(|p| p.selected)
    }

    /// 粘贴并入输入框（光标处）：保留多行结构；≥5 行显示为占位符、提交时展开。
    /// 向导输入步骤（API Key / 模型名）保持单行净化语义
    pub(crate) fn handle_paste(&mut self, text: String) {
        if self.subagents_panel.is_some() {
            return;
        }
        if let Some(p) = &mut self.reader {
            p.paste(&text);
            return;
        }
        if self.usage.is_some() {
            return;
        }
        if let Some(p) = &mut self.projects {
            p.paste(&text);
            return;
        }
        if let Some(p) = &mut self.skills {
            p.paste(&text);
            return;
        }
        if self.lsp.is_some() {
            return;
        }
        if let Some(p) = &mut self.knowledge {
            p.paste(&text);
            return;
        }
        if let Some(p) = &mut self.memory_panel {
            p.paste(&text);
            return;
        }
        if self.images.panel.is_some() {
            self.images.paste(&text);
            return;
        }
        if let Some(panel) = self.profiles.as_mut() {
            panel.paste(&text);
            return;
        }
        if let Some(panel) = self.preferences.as_mut() {
            panel.paste(&text, self.strings.lang);
            return;
        }
        if let Some(panel) = self.advice.as_mut() {
            panel.paste(&text);
            return;
        }
        if self.git.panel.is_some() || self.permissions_panel.is_some() || self.btw.is_some() {
            return;
        }
        if let Some(menu) = &mut self.menu {
            menu.paste(&text);
            return;
        }
        if self.pending.is_some() {
            if let Some(input) = &mut self.lifecycle.approval_input {
                input.insert_str(&sanitize_paste(&text));
            }
            return;
        }
        if self.storage_prompt.is_some()
            || self.changes.is_some()
            || self.reference_panel.is_some()
            || self.preview.is_some()
        {
            return;
        }
        if let Some(picker) = &mut self.picker {
            picker.paste(&text);
            return;
        }
        if let Some(wizard) = &mut self.wizard {
            if wizard.step.is_input() {
                wizard.input.insert_str(&sanitize_paste(&text));
            }
            return;
        }
        self.last_paste = Some(Instant::now());
        let text = input::normalize_paste(&text);
        if !text.is_empty() {
            self.input
                .insert_paste(&text, self.strings.input_paste_placeholder_tpl);
        }
    }

    /// 仅测试使用（lib 构建无调用方，cfg(test) 避免 dead_code 告警）
    #[cfg(test)]
    pub(crate) fn wizard_active(&self) -> bool {
        self.wizard.is_some()
    }

    /// 全部命令（静态注册表 + 外部 agent 动态命令）：裸 `/` 的清单展示用
    pub(crate) fn command_names(&self) -> Vec<String> {
        let mut names: Vec<String> = slash_commands(crate::i18n::Lang::En)
            .iter()
            .map(|(n, _)| n.to_string())
            .collect();
        names.extend(self.external_commands.iter().cloned());
        names.extend(self.templates.iter().map(|(name, _)| name.clone()));
        names
    }

    /// 输入框灰色补全（供渲染与 Tab 接受）：(命令名, 用法)。
    /// 裸 `/` 也给首个命令（Tab 锚点 + 清单展示后的补全目标）；
    /// 动态命令（外部 coding agent）优先匹配，静态注册表兜底；
    /// 参数区（含空格）与非斜杠输入不出补全；向导打开时抑制
    pub(crate) fn slash_ghost(&self) -> Option<(String, String)> {
        if self.wizard.is_some() {
            return None;
        }
        let input = self.input.text();
        let rest = input.strip_prefix('/')?;
        // 参数区（含空格）与多行内容不出补全
        if rest.contains(' ') || rest.contains('\n') {
            return None;
        }
        if rest.is_empty() {
            // 裸 "/"：首个命令作为 Tab 目标（完整清单由输入框 ghost 灰字展示）
            let (name, usage) = slash_commands(self.strings.lang).first()?.to_owned();
            return Some((name.to_string(), usage.to_string()));
        }
        let lower = rest.to_ascii_lowercase();
        if let Some(name) = self
            .external_commands
            .iter()
            .find(|name| name.to_lowercase().starts_with(&lower))
        {
            return Some((
                name.clone(),
                crate::i18n::fill(self.strings.external_usage_tpl, &[name, name]),
            ));
        }
        ghost_completion(input, self.strings.lang)
            .map(|(n, u)| (n.to_string(), u.to_string()))
            .or_else(|| {
                self.templates
                    .iter()
                    .find(|(name, _)| name.to_ascii_lowercase().starts_with(&lower))
                    .cloned()
            })
    }

    /// 向导标题（按步骤）
    pub(crate) fn wizard_title(&self) -> Option<String> {
        let wizard = self.wizard.as_ref()?;
        Some(match wizard.step {
            WizardStep::Vendor => self.strings.wizard_vendor_title.to_string(),
            WizardStep::Endpoint => {
                crate::i18n::fill(self.strings.wizard_endpoint_title_tpl, &[&wizard.vendor])
            }
            WizardStep::Key => crate::i18n::fill(
                self.strings.wizard_key_title_tpl,
                &[&baiji_ai::find_vendor(&wizard.vendor)
                    .map(|v| v.api_key_env)
                    .unwrap_or("?")],
            ),
            WizardStep::Model => self.strings.wizard_model_title.to_string(),
            WizardStep::ModelManual => self.strings.wizard_model_manual_title.to_string(),
        })
    }

    /// 向导列表行（输入步骤返回 None，改由对话框渲染）
    pub(crate) fn wizard_rows(&self) -> Option<Vec<String>> {
        let wizard = self.wizard.as_ref()?;
        match wizard.step {
            WizardStep::Vendor => Some(wizard::vendor_rows()),
            WizardStep::Endpoint => Some(wizard::endpoint_rows(
                baiji_ai::find_vendor(&wizard.vendor)?,
                &self.strings,
            )),
            WizardStep::Model => {
                let mut rows: Vec<String> = Vec::new();
                if wizard.discovery.is_some() {
                    rows.push(self.strings.wizard_fetching.to_string());
                } else if let Some(err) = &wizard.models_error {
                    rows.push(crate::i18n::fill(
                        self.strings.wizard_models_error_tpl,
                        &[&err],
                    ));
                    rows.push(crate::i18n::fill(
                        self.strings.wizard_fallback_hint_tpl,
                        &[&self.strings.wizard_manual_entry.to_string()],
                    ));
                } else {
                    rows.extend(wizard.models.iter().map(|m| match &m.display_name {
                        Some(d) if d != &m.id => format!("{} — {}", m.id, d),
                        _ => m.id.clone(),
                    }));
                }
                rows.push(self.strings.wizard_manual_entry.to_string());
                Some(rows)
            }
            WizardStep::Key | WizardStep::ModelManual => None,
        }
    }

    pub(crate) fn wizard_selected(&self) -> usize {
        self.wizard.as_ref().map(|w| w.selected).unwrap_or(0)
    }

    /// 输入型向导步骤的提示文案（Key/ModelManual 对话框）
    pub(crate) fn wizard_input_prompt(&self) -> Option<String> {
        let wizard = self.wizard.as_ref()?;
        match wizard.step {
            WizardStep::Key => Some(crate::i18n::fill(
                self.strings.wizard_key_prompt_tpl,
                &[&baiji_ai::find_vendor(&wizard.vendor)
                    .map(|v| v.api_key_env)
                    .unwrap_or("?")],
            )),
            WizardStep::ModelManual => Some(self.strings.wizard_manual_prompt.to_string()),
            _ => None,
        }
    }
}

/// 按键是否产生文本输入：无修饰（Shift 除外）照常输入；Ctrl+字母是快捷键不插字；
/// Alt/AltGr 组合出的非字母数字符号（部分键盘布局以 Ctrl+Alt+字符 送达）视为文本
fn is_text_input(c: char, mods: KeyModifiers) -> bool {
    if mods.intersects(KeyModifiers::SUPER | KeyModifiers::HYPER | KeyModifiers::META) {
        return false;
    }
    match (
        mods.contains(KeyModifiers::CONTROL),
        mods.contains(KeyModifiers::ALT),
    ) {
        (false, false) => true,
        (_, true) => !c.is_control() && c != ' ' && !c.is_ascii_alphanumeric(),
        (true, false) => false,
    }
}
