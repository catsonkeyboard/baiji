//! 输入框 / 粘贴 / 提示词历史 / Esc / 滚动 / steering 兜底的 App 级测试

use super::*;
use crossterm::event::{KeyCode as K, KeyModifiers as M};

struct Echo;

#[async_trait::async_trait]
impl baiji_ai::Provider for Echo {
    async fn chat(&self, _: baiji_ai::ChatRequest) -> anyhow::Result<baiji_ai::ChatResponse> {
        unreachable!()
    }
    async fn chat_stream(
        &self,
        _: baiji_ai::ChatRequest,
    ) -> anyhow::Result<futures::stream::BoxStream<'static, anyhow::Result<baiji_ai::StreamChunk>>>
    {
        use futures::StreamExt as _;
        Ok(futures::stream::iter(vec![Ok(baiji_ai::StreamChunk::Done)]).boxed())
    }
    fn protocol(&self) -> baiji_ai::Protocol {
        baiji_ai::Protocol::OpenAIChat
    }
    fn model(&self) -> &str {
        "mock"
    }
    fn provider_name(&self) -> &str {
        "mock"
    }
}

/// 永不结束的流：run 停在等模型输出，只能被 Esc 取消
struct Pending;

#[async_trait::async_trait]
impl baiji_ai::Provider for Pending {
    async fn chat(&self, _: baiji_ai::ChatRequest) -> anyhow::Result<baiji_ai::ChatResponse> {
        unreachable!()
    }
    async fn chat_stream(
        &self,
        _: baiji_ai::ChatRequest,
    ) -> anyhow::Result<futures::stream::BoxStream<'static, anyhow::Result<baiji_ai::StreamChunk>>>
    {
        use futures::StreamExt as _;
        Ok(futures::stream::pending().boxed())
    }
    fn protocol(&self) -> baiji_ai::Protocol {
        baiji_ai::Protocol::OpenAIChat
    }
    fn model(&self) -> &str {
        "mock"
    }
    fn provider_name(&self) -> &str {
        "mock"
    }
}

/// 英文包 App（纯内存历史：不碰真实家目录）
pub(super) fn test_app(dir: &std::path::Path) -> App {
    app_with_provider(dir, Arc::new(Echo))
}

pub(super) fn app_with_provider(
    dir: &std::path::Path,
    provider: Arc<dyn baiji_ai::Provider>,
) -> App {
    let runtime = Arc::new(
        baiji_agent::AgentRuntime::new(provider).with_tools(baiji_agent::ToolRegistry::new()),
    );
    let harness = AgentHarness::new(runtime, dir.join("sessions")).unwrap();
    App::new(
        harness.into(),
        Theme::dark(),
        None,
        dir.join("config.json"),
        RuntimeSettings {
            vendor: "glm".to_string(),
            base_url: None,
            protocol: None,
            endpoint: None,
            model: Some("glm-4.7".to_string()),
            api_key: "k".to_string(),
            thinking: None,
            external_agents: Vec::new(),
        },
        String::new(),
        AutoContinueConfig::default(),
        None,
        crate::i18n::Lang::En,
    )
}

fn tx() -> mpsc::Sender<UiEvent> {
    mpsc::channel(UI_EVENT_CAPACITY).0
}

#[tokio::test]
async fn wizard_key_is_masked_across_the_entire_terminal_and_separate_from_chat() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path());
    app.wizard = Some(ConfigWizard::new("glm", None));
    app.wizard.as_mut().unwrap().step = WizardStep::Key;
    app.handle_paste("sample-密钥-1234\n".into());
    press(&mut app, K::Left, M::NONE).await;
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
    terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
    let screen = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    assert!(!screen.contains("sample-") && !screen.contains("密钥"));
    assert!(screen.contains("•••▏•"));
    assert!(app.input.is_empty());
    press(&mut app, K::Enter, M::NONE).await;
    assert_eq!(app.wizard.as_ref().unwrap().api_key, "sample-密钥-1234");
    press(&mut app, K::Esc, M::NONE).await;
    assert!(app.input.is_empty());
    assert!(!app.history.contains("sample-密钥-1234"));
}

#[tokio::test]
async fn wizard_list_ignores_paste_and_preserves_chat_draft() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path());
    app.input.set("draft");
    app.wizard = Some(ConfigWizard::new("glm", None));
    app.handle_paste("wrong place".into());
    press(&mut app, K::Esc, M::NONE).await;
    assert_eq!(app.input(), "draft");
}

#[tokio::test]
async fn closed_wizard_cannot_deliver_models_to_the_next_wizard() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path());
    for key in [K::Esc, K::Enter] {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let mut first = ConfigWizard::new("glm", None);
        first.step = WizardStep::Model;
        first.discovery = Some(Box::pin(async move { rx.await.unwrap() }));
        app.wizard = Some(first);
        {
            let mut receive = Box::pin(ConfigWizard::receive_models(&mut app.wizard));
            assert!(futures::poll!(&mut receive).is_pending());
        }
        press(&mut app, key, M::NONE).await;
        if key == K::Enter {
            assert_eq!(app.wizard.as_ref().unwrap().step, WizardStep::ModelManual);
        }
        assert!(tx.is_closed());
        let mut second = ConfigWizard::new("openai", None);
        second.step = WizardStep::Model;
        second.discovery = Some(Box::pin(async {
            Ok(vec![baiji_ai::ModelInfo {
                id: "new".into(),
                ..Default::default()
            }])
        }));
        app.wizard = Some(second);
        assert!(tx.send(Err("old request".into())).is_err());
        ConfigWizard::receive_models(&mut app.wizard).await;
        let current = app.wizard.as_ref().unwrap();
        assert!(current.discovery.is_none() && current.models_error.is_none());
        assert_eq!(current.models[0].id, "new");
    }
}

#[tokio::test]
async fn unresolved_wizard_key_never_replaces_the_saved_settings() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path());
    let raw = r#"{"vendor":"glm","api_key":"synthetic"}"#;
    std::fs::write(&app.config_path, raw).unwrap();
    let mut wizard = ConfigWizard::new("glm", None);
    wizard.api_key = "$BAIJI_UNDEFINED_TUI_TEST_KEY".into();
    wizard.model = Some("new".into());
    app.wizard = Some(wizard);
    app.apply_wizard().await;
    assert_eq!(app.settings.model.as_deref(), Some("glm-4.7"));
    assert_eq!(std::fs::read_to_string(&app.config_path).unwrap(), raw);
}

fn external_app(dir: &std::path::Path) -> App {
    let spec = baiji_tools::ExternalAgentSpec {
        name: "localprobe".into(),
        command: "printf 'ran:%s' {prompt}".into(),
        description: String::new(),
        timeout_secs: 5,
    };
    let mut tools = baiji_agent::ToolRegistry::new();
    let env = Arc::new(baiji_tools::ExecutionEnv::new(dir));
    baiji_tools::register_external_agents(&mut tools, &env, std::slice::from_ref(&spec));
    let gate = baiji_agent::ConfirmationGate::new(
        vec![spec.name.clone()],
        Arc::new(baiji_agent::DenyAllApprover),
    );
    let runtime = baiji_agent::AgentRuntime::new(Arc::new(Echo))
        .with_tools(tools)
        .with_confirmation(gate);
    let mut harness = AgentHarness::new(Arc::new(runtime), dir.join("external-sessions")).unwrap();
    harness.set_workdir(dir);
    let mut settings = test_app(dir).settings;
    settings.external_agents = vec![spec];
    App::new(
        harness.into(),
        Theme::dark(),
        None,
        dir.join("config.json"),
        settings,
        String::new(),
        AutoContinueConfig::default(),
        None,
        crate::i18n::Lang::En,
    )
}

#[tokio::test]
async fn slash_agent_honors_plan_and_confirmation_and_does_not_record_output() {
    let dir = tempfile::tempdir().unwrap();
    for (plan, expected) in [
        (true, baiji_agent::ToolStatus::DeniedByPolicy),
        (false, baiji_agent::ToolStatus::DeniedByUser),
    ] {
        let mut app = external_app(dir.path());
        let (tx, mut rx) = mpsc::channel(UI_EVENT_CAPACITY);
        if plan {
            app.handle_slash("plan", "on", &tx).await;
        }
        app.handle_slash("localprobe", "test", &tx).await;
        let mut statuses = vec![];
        tokio::time::timeout(Duration::from_secs(3), async {
            while app.agent_running {
                let UiEvent::Agent(event) = rx.recv().await.unwrap() else {
                    continue;
                };
                if let AgentEvent::ToolFinished { status, .. } = &event {
                    statuses.push(*status);
                }
                app.on_agent_event(event, &tx);
            }
        })
        .await
        .unwrap();
        assert_eq!(statuses, [expected]);
        assert!(app.session.history().await.is_empty());
    }
}

#[tokio::test]
async fn busy_slash_agent_does_not_replace_the_active_cancel_token() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = external_app(dir.path());
    let (tx, mut rx) = mpsc::channel(UI_EVENT_CAPACITY);
    app.agent_running = true;
    let original = app.control.cancel.clone();
    app.handle_slash("localprobe", "test", &tx).await;
    app.handle_key(KeyEvent::new(K::Esc, M::NONE), &tx).await;
    assert!(original.is_cancelled());
    assert!(rx.try_recv().is_err());
}

#[test]
fn tui_uses_the_sessions_working_directory() {
    let dir = tempfile::tempdir().unwrap();
    let app = external_app(dir.path());
    assert_eq!(app.workdir, dir.path());
}

#[tokio::test]
async fn slash_keeps_the_original_case_of_plan_and_spec_arguments() {
    let dir = tempfile::tempdir().unwrap();
    let text = "修复 Src/APIClient.rs 中的 getURL";
    let (tx, mut rx) = mpsc::channel(UI_EVENT_CAPACITY);
    let mut app = external_app(dir.path());
    app.agent_running = true;
    app.handle_slash("plan", text, &tx).await;
    assert_eq!(app.control.steering.drain(), vec![text]);
    app.agent_running = false;
    app.handle_slash("plan", "OFF", &tx).await;
    app.handle_slash("spec", text, &tx).await;
    while app.agent_running {
        if let UiEvent::Agent(event) = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .unwrap()
            .unwrap()
        {
            app.on_agent_event(event, &tx);
        }
    }
    assert!(
        app.session
            .history()
            .await
            .iter()
            .any(|m| m.content.contains(text))
    );
    assert!(
        app.lines
            .iter()
            .any(|l| matches!(l, ChatLine::User(s) if s.contains(text)))
    );
}

#[tokio::test]
async fn planning_does_not_start_spec_writes_or_accept_an_old_plan() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = external_app(dir.path());
    let (tx, _rx) = mpsc::channel(UI_EVENT_CAPACITY);
    app.handle_slash("plan", "on", &tx).await;
    app.handle_slash("spec", "MyAPI", &tx).await;
    assert!(!dir.path().join(".baiji/specs").exists());
    assert!(!app.agent_running);
    app.handle_agent_event(
        AgentEvent::RunCompleted {
            answer: "## Plan\n1. A".into(),
        },
        &tx,
    );
    app.input.set("/plan off");
    app.submit_input(&tx).await;
    app.input.set("/plan approve");
    app.submit_input(&tx).await;
    assert!(!app.agent_running && !app.awaiting_plan() && !app.plan_mode());
}

#[tokio::test]
async fn chinese_spec_uses_a_readable_filename_in_its_own_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = external_app(dir.path());
    let (tx, mut rx) = mpsc::channel(UI_EVENT_CAPACITY);
    app.handle_slash("spec", "优化会话管理", &tx).await;
    while app.agent_running {
        if let UiEvent::Agent(event) = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .unwrap()
            .unwrap()
        {
            app.on_agent_event(event, &tx);
        }
    }
    assert!(dir.path().join(".baiji/specs").is_dir());
    assert_eq!(
        app.session.info().unwrap().workflow,
        "spec:优化会话管理:draft"
    );
    assert!(
        app.lines
            .iter()
            .any(|l| matches!(l,ChatLine::System(s) if s.contains("优化会话管理.md")))
    );
}

#[tokio::test]
async fn changing_vendor_does_not_reuse_custom_gateway() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path());
    app.settings.base_url = Some("https://custom.test".into());
    let mut wizard = ConfigWizard::new("glm", None);
    wizard.selected = baiji_ai::all_vendors()
        .iter()
        .position(|vendor| vendor.id != "glm")
        .unwrap();
    app.wizard = Some(wizard);
    app.wizard_enter(&tx()).await;
    assert!(app.wizard.is_none());
    assert!(matches!(app.lines.last(), Some(ChatLine::System(line)) if line.contains("base_url")));
    assert_eq!(app.settings.vendor, "glm");
}

#[tokio::test]
async fn invalid_model_switch_preserves_saved_and_active_settings() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path());
    std::fs::write(&app.config_path, "{}").unwrap();
    let mut wizard = ConfigWizard::new("glm", Some("unknown-endpoint"));
    wizard.model = Some("bad".into());
    app.wizard = Some(wizard);
    app.apply_wizard().await;
    assert_eq!(app.settings.model.as_deref(), Some("glm-4.7"));
    assert_eq!(std::fs::read_to_string(&app.config_path).unwrap(), "{}");
}

#[tokio::test]
async fn panicking_hook_does_not_leave_the_ui_running() {
    struct BadHook;
    #[async_trait::async_trait]
    impl baiji_agent::Hook for BadHook {
        fn name(&self) -> &str {
            "bad"
        }
        async fn on_run_start(&self, _: &str) -> anyhow::Result<()> {
            panic!("test-hook-private-message");
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let mut hooks = baiji_agent::HookRegistry::new();
    hooks.register(Arc::new(BadHook));
    let runtime = Arc::new(baiji_agent::AgentRuntime::new(Arc::new(Echo)).with_hooks(hooks));
    let mut app = test_app(dir.path());
    app.session = AgentHarness::new(runtime, dir.path().join("test"))
        .unwrap()
        .into();
    let (tx, mut rx) = mpsc::channel(UI_EVENT_CAPACITY);
    app.spawn_run("hello".into(), tx.clone());
    let received = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap();
    let Some(UiEvent::Agent(event @ AgentEvent::RunFailed { .. })) = received else {
        panic!("expected one failed event");
    };
    app.on_agent_event(event, &tx);
    assert!(!app.agent_running);
    assert!(app.session.info().is_some());
    assert!(rx.try_recv().is_err());
    assert!(
        app.lines
            .iter()
            .any(|line| matches!(line, ChatLine::System(msg) if msg.contains("Internal error")))
    );
}

#[tokio::test]
async fn terminal_event_observes_released_harness() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path());
    let (tx, mut rx) = mpsc::channel(UI_EVENT_CAPACITY);
    app.spawn_run("hello".into(), tx);
    while let Some(event) = rx.recv().await {
        if matches!(event, UiEvent::Agent(ref e) if e.is_terminal()) {
            assert!(app.session.info().is_some());
            return;
        }
    }
    panic!("missing terminal event");
}

pub(super) async fn press(app: &mut App, code: KeyCode, mods: KeyModifiers) -> bool {
    app.handle_key(KeyEvent::new(code, mods), &tx()).await
}

pub(super) async fn type_str(app: &mut App, s: &str) {
    for c in s.chars() {
        press(app, K::Char(c), M::NONE).await;
    }
}

fn user_lines(app: &App) -> Vec<String> {
    app.lines
        .iter()
        .filter_map(|l| match l {
            ChatLine::User(s) => Some(s.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn test_composer_editing_keys() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path());

    type_str(&mut app, "hello 世界").await;
    assert_eq!(app.input(), "hello 世界");
    // 光标编辑：←、插入、Home/End、Ctrl+A/E
    press(&mut app, K::Left, M::NONE).await;
    press(&mut app, K::Left, M::NONE).await;
    type_str(&mut app, "新").await;
    assert_eq!(app.input(), "hello 新世界");
    press(&mut app, K::Home, M::NONE).await;
    assert_eq!(app.input.cursor(), 0);
    press(&mut app, K::Delete, M::NONE).await;
    assert_eq!(app.input(), "ello 新世界");
    press(&mut app, K::Char('e'), M::CONTROL).await;
    assert_eq!(app.input.cursor(), app.input().len());
    // Ctrl+字母是快捷键，不插字
    press(&mut app, K::Char('x'), M::CONTROL).await;
    assert_eq!(app.input(), "ello 新世界");
    // 跳词 + Ctrl+W / Ctrl+U / Ctrl+K
    press(&mut app, K::Left, M::ALT).await;
    assert_eq!(app.input.cursor(), "ello ".len());
    press(&mut app, K::Char('k'), M::CONTROL).await;
    assert_eq!(app.input(), "ello ");
    press(&mut app, K::Char('w'), M::CONTROL).await;
    assert_eq!(app.input(), "");
    type_str(&mut app, "abc def").await;
    press(&mut app, K::Char('b'), M::ALT).await; // macOS Option+← = ESC b
    assert_eq!(app.input.cursor(), "abc ".len());
    press(&mut app, K::Char('u'), M::CONTROL).await;
    assert_eq!(app.input(), "def");
    press(&mut app, K::Backspace, M::ALT).await; // 光标在行首：无可删
    assert_eq!(app.input(), "def");
    press(&mut app, K::End, M::NONE).await;
    press(&mut app, K::Backspace, M::ALT).await;
    assert_eq!(app.input(), "");
}

#[tokio::test]
async fn test_newline_triggers_do_not_submit() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path());
    type_str(&mut app, "a").await;
    press(&mut app, K::Enter, M::SHIFT).await;
    type_str(&mut app, "b").await;
    press(&mut app, K::Enter, M::ALT).await;
    type_str(&mut app, "c").await;
    press(&mut app, K::Char('j'), M::CONTROL).await;
    type_str(&mut app, "d\\").await;
    press(&mut app, K::Enter, M::NONE).await; // 行尾反斜杠续行
    assert_eq!(app.input(), "a\nb\nc\nd\n");
    assert!(
        app.lines.is_empty() && !app.agent_running,
        "nothing submitted"
    );

    // 多行内容里 ↑↓ 在行间移动光标（不召回历史）
    type_str(&mut app, "e").await;
    press(&mut app, K::Up, M::NONE).await;
    assert_eq!(app.input.cursor(), "a\nb\nc\nd".len());
    press(&mut app, K::Up, M::NONE).await;
    press(&mut app, K::Up, M::NONE).await;
    press(&mut app, K::Up, M::NONE).await;
    assert_eq!(app.input.cursor(), 1, "top line, column kept");
    press(&mut app, K::Down, M::NONE).await;
    assert_eq!(app.input.cursor(), "a\nb".len());
    assert_eq!(app.input(), "a\nb\nc\nd\ne");

    // 普通 Enter 提交（多行原样作为用户消息）
    press(&mut app, K::Enter, M::NONE).await;
    assert_eq!(user_lines(&app), vec!["a\nb\nc\nd\ne".to_string()]);
    assert!(app.input().is_empty());
}

#[tokio::test]
async fn test_paste_keeps_newlines_placeholder_and_guard() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path());
    app.agent_running = true; // 提交走 steering 路径：便于直接检查提交内容

    // 少于 5 行：换行保留（\r\n 归一），尾随换行去掉
    app.handle_paste("fn main() {\r\n    hi();\r\n}\r\n".to_string());
    assert_eq!(app.input(), "fn main() {\n    hi();\n}");
    // 粘贴守卫：紧随粘贴的 Enter 是粘贴内容的一部分 → 换行，不提交
    press(&mut app, K::Enter, M::NONE).await;
    assert_eq!(app.input(), "fn main() {\n    hi();\n}\n");
    assert!(
        app.control.steering.is_empty(),
        "guarded Enter must not submit"
    );
    app.input.clear();

    // ≥5 行：占位符显示，提交时展开回原文
    let trace: String = (1..=23)
        .map(|i| format!("at frame {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    type_str(&mut app, "why? ").await;
    app.handle_paste(trace.clone());
    assert_eq!(app.input(), "why? [pasted 23 lines]");
    // 守卫过期（>150ms）后的 Enter 正常提交
    app.last_paste = Some(Instant::now() - Duration::from_secs(1));
    press(&mut app, K::Enter, M::NONE).await;
    let submitted = app.control.steering.drain();
    assert_eq!(submitted, vec![format!("why? {trace}")]);
    assert!(app.input().is_empty());
    // 历史里存展开后的全文
    assert_eq!(
        app.history.entries().last().unwrap(),
        &format!("why? {trace}")
    );

    // 守卫只吞一次：粘贴后第二个 Enter 照常提交
    app.handle_paste("x".to_string());
    press(&mut app, K::Enter, M::NONE).await;
    press(&mut app, K::Enter, M::NONE).await;
    assert_eq!(app.control.steering.drain(), vec!["x".to_string()]);
}

#[tokio::test]
async fn test_history_recall_and_draft_restore() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path());
    let path = dir.path().join("prompt-history.jsonl");
    app.set_prompt_history(PromptHistory::load(path.clone()));
    app.agent_running = true; // steering 路径同样记入历史，且不发起后台 run

    type_str(&mut app, "first").await;
    press(&mut app, K::Enter, M::NONE).await;
    type_str(&mut app, "second").await;
    press(&mut app, K::Enter, M::SHIFT).await;
    type_str(&mut app, "line2").await;
    press(&mut app, K::Enter, M::NONE).await;
    // 落盘：每条一个 JSON 对象
    let raw = std::fs::read_to_string(&path).unwrap();
    assert_eq!(raw.lines().count(), 2);
    assert!(raw.contains("\"text\":\"second\\nline2\""), "{raw}");

    // 空输入 ↑：最新一条（光标在末尾）
    press(&mut app, K::Up, M::NONE).await;
    assert_eq!(app.input(), "second\nline2");
    // 多行历史条目：先在行间移动，到首行后再 ↑ 才换条目
    press(&mut app, K::Up, M::NONE).await;
    assert_eq!(app.input(), "second\nline2");
    assert!(app.input.cursor() < "second\n".len());
    press(&mut app, K::Up, M::NONE).await;
    assert_eq!(app.input(), "first");
    press(&mut app, K::Up, M::NONE).await;
    assert_eq!(app.input(), "first", "stays at the oldest");
    press(&mut app, K::Down, M::NONE).await;
    assert_eq!(app.input(), "second\nline2");
    press(&mut app, K::Down, M::NONE).await;
    assert_eq!(
        app.input(),
        "",
        "past the newest: back to the (empty) draft"
    );

    // 非历史草稿：普通 ↑ 不召回（光标到开头）；Alt+↑ 召回并暂存草稿，↓ 越过最新时恢复
    type_str(&mut app, "my draft").await;
    press(&mut app, K::Up, M::NONE).await;
    assert_eq!(app.input(), "my draft");
    assert_eq!(app.input.cursor(), 0);
    press(&mut app, K::Up, M::ALT).await;
    assert_eq!(app.input(), "second\nline2");
    press(&mut app, K::Down, M::NONE).await;
    assert_eq!(app.input(), "my draft", "draft restored");

    // 改动召回的条目后它就是普通草稿：↑ 不再换条目
    app.input.clear();
    press(&mut app, K::Up, M::NONE).await;
    press(&mut app, K::Up, M::NONE).await;
    press(&mut app, K::Up, M::NONE).await;
    assert_eq!(app.input(), "first");
    type_str(&mut app, "!").await;
    press(&mut app, K::Up, M::NONE).await;
    assert_eq!(app.input(), "first!");

    // 重启后从文件恢复
    let reloaded = PromptHistory::load(path);
    assert_eq!(reloaded.entries(), ["first", "second\nline2"]);
}

#[tokio::test]
async fn test_esc_clears_draft_before_exit() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path());
    type_str(&mut app, "half-written prompt").await;
    assert!(
        !press(&mut app, K::Esc, M::NONE).await,
        "first Esc only clears the draft"
    );
    assert!(app.input().is_empty());
    assert!(
        press(&mut app, K::Esc, M::NONE).await,
        "Esc on empty input exits"
    );

    // 运行中：Esc 取消 run，草稿保留
    let mut app = test_app(dir.path());
    app.agent_running = true;
    type_str(&mut app, "keep me").await;
    assert!(!press(&mut app, K::Esc, M::NONE).await);
    assert!(app.control.cancel.is_cancelled());
    assert_eq!(app.input(), "keep me");
}

#[tokio::test]
async fn test_scroll_follow_and_paging() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path());
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    for i in 0..100 {
        app.lines.push(ChatLine::assistant(format!("row {i}")));
    }
    terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
    // 24 行 = 顶栏 1 + 聊天 19 + 输入框 3 + 状态栏 1 → 底部偏移 100 − 19
    assert_eq!(app.chat_viewport, 19);
    assert_eq!(app.scroll, 81, "sentinel clamped to the bottom");
    assert!(app.follow_bottom);

    // Shift+↑ 一行：离开底部；流式输出不再把视图拽回底部
    press(&mut app, K::Up, M::SHIFT).await;
    assert_eq!(app.scroll, 80);
    assert!(!app.follow_bottom);
    app.handle_agent_event(
        AgentEvent::TextDelta {
            text: "streaming…".to_string(),
        },
        &tx(),
    );
    terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
    assert_eq!(
        app.scroll, 80,
        "reading position kept while a reply streams"
    );

    // PageUp/PageDown 一页（视口 − 2）
    press(&mut app, K::PageUp, M::NONE).await;
    assert_eq!(app.scroll, 63);
    press(&mut app, K::PageDown, M::NONE).await;
    assert_eq!(app.scroll, 80);
    // 翻过底部：渲染钳制 → 恢复跟随，新内容重新贴底
    press(&mut app, K::PageDown, M::NONE).await;
    terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
    assert!(app.follow_bottom);
    app.handle_agent_event(
        AgentEvent::TextDelta {
            text: " more".to_string(),
        },
        &tx(),
    );
    assert_eq!(app.scroll, usize::MAX);

    // Ctrl+Home 顶部 / Ctrl+End 回底
    press(&mut app, K::Home, M::CONTROL).await;
    assert_eq!(app.scroll, 0);
    assert!(!app.follow_bottom);
    press(&mut app, K::End, M::CONTROL).await;
    assert_eq!(app.scroll, usize::MAX);
    assert!(app.follow_bottom);

    // 内容不足一屏时上翻无处可去：保持跟随
    let mut app = test_app(dir.path());
    app.lines.push(ChatLine::assistant("short"));
    terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
    press(&mut app, K::Up, M::SHIFT).await;
    assert!(app.follow_bottom);
}

#[tokio::test]
async fn test_leftover_steering_is_resubmitted() {
    let dir = tempfile::tempdir().unwrap();
    let ends: Vec<AgentEvent> = vec![
        AgentEvent::RunCompleted {
            answer: "done".to_string(),
        },
        AgentEvent::RunFailed {
            error: "boom".to_string(),
        },
        AgentEvent::Interrupted,
    ];
    for end in ends {
        let mut app = test_app(dir.path());
        app.agent_running = true;
        // 最终回答流式输出期间输入的两条 steering（runtime 已不会再消费）
        app.control.steering.push("also update the docs");
        app.control.steering.push("and the tests");
        let old_queue = Arc::clone(&app.control.steering);
        app.on_agent_event(end, &tx());
        assert!(app.agent_running, "a follow-up run starts");
        assert_eq!(
            user_lines(&app),
            vec!["also update the docs\n\nand the tests".to_string()],
            "joined by blank lines, visible like a normal submit"
        );
        assert!(old_queue.is_empty());
        assert!(
            !Arc::ptr_eq(&old_queue, &app.control.steering),
            "the follow-up run has a fresh queue"
        );
    }

    // 队列为空：不额外发起 run
    let mut app = test_app(dir.path());
    app.agent_running = true;
    app.on_agent_event(
        AgentEvent::RunCompleted {
            answer: "ok".to_string(),
        },
        &tx(),
    );
    assert!(!app.agent_running);
    assert!(user_lines(&app).is_empty());

    // 新 run 紧接着开始（自动接力 / 计划批准等）时，遗留消息转入新队列
    let mut app = test_app(dir.path());
    app.control.steering.push("carry me");
    app.spawn_run("next".to_string(), tx());
    assert_eq!(app.control.steering.drain(), vec!["carry me".to_string()]);
}

#[test]
fn test_multiline_input_render_and_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path());
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, 24)).unwrap();
    let screen = |t: &ratatui::Terminal<ratatui::backend::TestBackend>| -> Vec<String> {
        let buffer = t.backend().buffer();
        (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect()
    };

    // 三行内容：输入框增高到 3 行可见，续行 2 列缩进；光标落在末行末尾
    app.input.set("line1\nline2\nline3");
    terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
    let rows = screen(&terminal);
    let first = rows.iter().position(|r| r.contains("> line1")).unwrap();
    assert!(
        rows[first + 1].contains("│  line2"),
        "{:?}",
        rows[first + 1]
    );
    assert!(rows[first + 2].contains("│  line3"));
    let pos = terminal.get_cursor_position().unwrap();
    assert_eq!((pos.x, pos.y), (1 + 2 + 5, first as u16 + 2));

    // 12 行：最多 8 行可见，视口跟随光标（末行可见、首行滚出）
    let long: Vec<String> = (1..=12).map(|i| format!("L{i:02}")).collect();
    app.input.set(long.join("\n"));
    terminal.clear().unwrap();
    terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
    let rows = screen(&terminal);
    let visible: Vec<&String> = rows
        .iter()
        .filter(|r| r.contains("│  L") || r.contains("> L"))
        .collect();
    assert_eq!(visible.len(), 8, "{rows:?}");
    assert!(rows.iter().any(|r| r.contains("L12")));
    assert!(!rows.iter().any(|r| r.contains("L01")));
    // 光标移到开头：视口滚回顶部
    app.input.move_buffer_start();
    terminal.clear().unwrap();
    terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
    let rows = screen(&terminal);
    assert!(rows.iter().any(|r| r.contains("> L01")));
    assert!(!rows.iter().any(|r| r.contains("L12")));

    // 长单行按显示宽度折行（CJK 2 列），光标随折行换到下一可视行
    app.input.set("中".repeat(30));
    terminal.clear().unwrap();
    terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
    let pos = terminal.get_cursor_position().unwrap();
    assert!(pos.x < 39, "cursor stays inside the box: {pos:?}");

    // 多行内容不出斜杠 ghost；占位符行渲染正常
    app.input.set("/mo\nmore");
    assert!(app.slash_ghost().is_none());
    app.input.clear();
    app.handle_paste(
        (1..=6)
            .map(|i| format!("p{i}"))
            .collect::<Vec<_>>()
            .join("\n"),
    );
    terminal.clear().unwrap();
    terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
    assert!(
        screen(&terminal)
            .iter()
            .any(|r| r.contains("> [pasted 6 lines]"))
    );

    // 覆盖层打开时不放置输入框光标（交给覆盖层）
    app.wizard = Some(ConfigWizard::new("glm", None));
    assert!(app.overlay_active());
}

#[tokio::test]
async fn plan_and_thinking_are_live_while_stream_is_pending() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_with_provider(dir.path(), Arc::new(Pending));
    std::fs::write(&app.config_path, r#"{"vendor":"glm","model":"glm-4.7"}"#).unwrap();
    let (tx, mut rx) = mpsc::channel(UI_EVENT_CAPACITY);
    app.spawn_run("task".into(), tx.clone());
    tokio::time::timeout(Duration::from_secs(3), async {
        assert!(matches!(
            rx.recv().await,
            Some(UiEvent::Agent(AgentEvent::TurnStarted { .. }))
        ));
        assert!(app.session.info().is_none());
        let duplicate = app
            .session
            .run(
                RunRequest::text("duplicate"),
                &RunControl::default(),
                |_| {
                    panic!("a rejected run should not emit progress");
                },
            )
            .await
            .unwrap_err();
        assert_eq!(duplicate.to_string(), "session is busy");
        app.handle_slash("plan", "on", &tx).await;
        app.handle_slash("thinking", "low", &tx).await;
        assert!(app.session.plan_mode());
        assert_eq!(app.session.thinking(), Some(baiji_ai::ThinkingLevel::Low));
        app.handle_key(KeyEvent::new(K::Esc, M::NONE), &tx).await;
        while let Some(UiEvent::Agent(event)) = rx.recv().await {
            if event.is_terminal() {
                assert!(matches!(event, AgentEvent::Interrupted));
                assert!(app.session.info().is_some());
                return;
            }
        }
        panic!("cancel did not deliver a terminal event");
    })
    .await
    .expect("a command blocked approval/cancellation processing");
}

/// 「运行中输入纠正，再按 Esc」：旧 run 被取消，纠正作为新 run 补发。
/// 旧 run 的收尾事件不能把新 run 标成已结束——否则界面显示 ready，
/// 空输入 Esc 直接退出，回车再开一个并发 run（取消令牌被替换）。
#[tokio::test]
async fn test_esc_redirect_keeps_the_follow_up_run_running() {
    use std::time::Duration;
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_with_provider(dir.path(), Arc::new(Pending));
    let (ui_tx, mut ui_rx) = mpsc::channel::<UiEvent>(UI_EVENT_CAPACITY);

    app.spawn_run("first task".to_string(), ui_tx.clone());
    // 等旧 run 真正开跑（已发出请求、停在流上）
    loop {
        let event = tokio::time::timeout(Duration::from_secs(5), ui_rx.recv())
            .await
            .expect("first run never started")
            .unwrap();
        if let UiEvent::Agent(event) = event {
            let started = matches!(event, AgentEvent::TurnStarted { .. });
            app.on_agent_event(event, &ui_tx);
            if started {
                break;
            }
        }
    }

    app.control.steering.push("do this instead");
    app.handle_key(KeyEvent::new(K::Esc, M::NONE), &ui_tx).await;
    let first_cancel = app.control.cancel.clone();
    assert!(first_cancel.is_cancelled());

    // 处理旧 run 的全部收尾事件，直到补发的新 run 开跑，再留一段静默期
    // 收齐迟到的事件
    let mut interrupted = false;
    let mut follow_up_started = false;
    let mut quiet_ticks = 0;
    let mut waits = 0;
    loop {
        match tokio::time::timeout(Duration::from_millis(200), ui_rx.recv()).await {
            Ok(Some(UiEvent::Agent(event))) => {
                quiet_ticks = 0;
                if interrupted && matches!(event, AgentEvent::TurnStarted { .. }) {
                    follow_up_started = true;
                }
                interrupted |= matches!(event, AgentEvent::Interrupted);
                app.on_agent_event(event, &ui_tx);
            }
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(_) if follow_up_started => {
                quiet_ticks += 1;
                if quiet_ticks >= 3 {
                    break;
                }
            }
            Err(_) => {
                waits += 1;
                assert!(waits < 25, "follow-up run never started");
            }
        }
    }

    assert!(interrupted);
    assert!(
        follow_up_started,
        "the correction is resubmitted as a new run"
    );
    assert_eq!(
        user_lines(&app).last().map(String::as_str),
        Some("do this instead")
    );
    assert!(app.agent_running, "the follow-up run is still in flight");
    assert!(
        !app.control.cancel.is_cancelled(),
        "Esc now targets the follow-up run, not the cancelled one"
    );
    app.control.cancel.cancel();
}

/// /config 输入 API key 时按 Esc：key 不能留在输入框里——否则下一次回车会把它
/// 当普通消息发给模型，写进会话 JSONL 和 prompt-history.jsonl
#[tokio::test]
async fn test_esc_in_wizard_input_step_discards_the_typed_text() {
    let dir = tempfile::tempdir().unwrap();
    for step in [WizardStep::Key, WizardStep::ModelManual] {
        let mut app = test_app(dir.path());
        app.wizard = Some(ConfigWizard::new("glm", None));
        app.wizard.as_mut().unwrap().step = step.clone();
        type_str(&mut app, "sk-secret-123").await;
        assert_eq!(app.wizard.as_ref().unwrap().input.text(), "sk-secret-123");
        assert!(app.input.is_empty());

        press(&mut app, K::Esc, M::NONE).await;
        assert!(app.wizard.is_none(), "{step:?}");
        assert!(
            app.input.is_empty(),
            "{step:?}: typed text must not survive"
        );
        press(&mut app, K::Enter, M::NONE).await;
        assert!(
            user_lines(&app).is_empty(),
            "{step:?}: nothing is submitted"
        );
    }
}

async fn finish_picker_search(app: &mut App) {
    tokio::time::timeout(
        Duration::from_secs(3),
        SessionPicker::receive_search(&mut app.picker),
    )
    .await
    .expect("session query should finish");
}

#[tokio::test]
async fn picker_edits_and_filters_without_consuming_the_chat_draft() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = external_app(dir.path());
    app.input.set("keep this draft");
    app.agent_running = true;
    press(&mut app, K::Char('o'), M::CONTROL).await;
    assert!(app.picker().is_none());
    app.agent_running = false;
    press(&mut app, K::Char('o'), M::CONTROL).await;
    finish_picker_search(&mut app).await;
    press(&mut app, K::Char('x'), M::CONTROL).await;
    assert_eq!(app.picker_rows().unwrap().len(), 1);
    app.handle_paste("ignore this paste".into());
    press(&mut app, K::Char('r'), M::NONE).await;
    app.handle_paste("验收记录".into());
    press(&mut app, K::Enter, M::NONE).await;
    assert_eq!(
        app.session.info().unwrap().meta.title.as_deref(),
        Some("验收记录")
    );
    type_str(&mut app, "F").await;
    assert!(app.picker_rows().unwrap().is_empty());
    type_str(&mut app, "FfpF").await;
    let rows = app.picker_rows().unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].contains("↑ ★ ") && rows[0].contains("验收记录"));
    type_str(&mut app, "x").await;
    assert!(app.picker_rows().unwrap().is_empty());
    type_str(&mut app, "v").await;
    assert_eq!(app.picker_rows().unwrap().len(), 1);
    type_str(&mut app, "xvs").await;
    assert!(app.picker().unwrap().note.contains("questions"));
    type_str(&mut app, "e").await;
    app.handle_paste("copy.json".into());
    press(&mut app, K::Enter, M::NONE).await;
    assert!(dir.path().join("copy.json").exists());
    press(&mut app, K::Esc, M::NONE).await;
    assert!(app.picker().is_none());
    assert_eq!(app.input(), "keep this draft");
}

#[tokio::test]
async fn resume_search_can_be_cleared_and_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path());
    app.handle_slash("resume", "absent", &tx()).await;
    finish_picker_search(&mut app).await;
    assert!(app.picker_rows().unwrap().is_empty());
    type_str(&mut app, "/").await;
    press(&mut app, K::Char('u'), M::CONTROL).await;
    press(&mut app, K::Enter, M::NONE).await;
    finish_picker_search(&mut app).await;
    assert_eq!(app.picker_rows().unwrap().len(), 1);
    type_str(&mut app, "/no match").await;
    press(&mut app, K::Enter, M::NONE).await;
    press(&mut app, K::Esc, M::NONE).await;
    assert_eq!(app.picker_rows().unwrap().len(), 1);
    press(&mut app, K::Esc, M::NONE).await;
    assert!(app.picker().is_none());
}

pub(super) async fn finish_references(app: &mut App) {
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        App::receive_references(&mut app.reference_panel),
    )
    .await
    .expect("reference operation should finish");
    app.show_references(result);
}

#[tokio::test]
async fn reference_completion_preserves_paste_cursor_and_unicode_paths() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = external_app(dir.path());
    std::fs::create_dir(dir.path().join("my docs")).unwrap();
    for file in ["a.txt", "说明 文档.md"] {
        std::fs::write(dir.path().join("my docs").join(file), "text").unwrap();
    }
    app.handle_paste("1\n2\n3\n4\n5".into());
    type_str(&mut app, " 资料 @my 继续").await;
    app.input.set_cursor(app.input().find(" 继续").unwrap());
    press(&mut app, K::Tab, M::NONE).await;
    finish_references(&mut app).await;
    assert!(
        app.input().contains("@\"my docs/\" 继续"),
        "{}",
        app.input()
    );
    press(&mut app, K::Tab, M::NONE).await;
    finish_references(&mut app).await;
    press(&mut app, K::Down, M::NONE).await;
    press(&mut app, K::Tab, M::NONE).await;
    assert_eq!(
        app.input.expanded(),
        "1\n2\n3\n4\n5 资料 @\"my docs/说明 文档.md\" 继续"
    );
    assert!(app.reference_panel.is_none());
    assert!(!app.agent_running);
}

#[tokio::test]
async fn reference_preview_scroll_cancel_and_confirmation_are_separate_from_chat() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = external_app(dir.path());
    std::fs::write(dir.path().join("demo.md"), "example\n".repeat(3000)).unwrap();
    let draft = "/plan inspect @demo.md";
    app.input.set(draft);
    press(&mut app, K::Enter, M::NONE).await;
    finish_references(&mut app).await;
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(88, 24)).unwrap();
    term.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
    let screen = term
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    assert!(
        screen.contains("truncated")
            && screen.contains("example")
            && screen.contains("y send once")
    );
    press(&mut app, K::PageDown, M::NONE).await;
    assert!(matches!(app.reference_panel,Some(references::Panel::Review{scroll,..}) if scroll>0));
    app.handle_paste("y".into());
    press(&mut app, K::Enter, M::NONE).await;
    press(&mut app, K::Esc, M::NONE).await;
    assert_eq!(app.input(), draft);
    assert!(!app.agent_running && !app.plan_mode && !app.history.contains(draft));
    press(&mut app, K::Enter, M::NONE).await;
    finish_references(&mut app).await;
    let (tx, mut rx) = mpsc::channel(UI_EVENT_CAPACITY);
    app.handle_key(KeyEvent::new(K::Char('y'), M::NONE), &tx)
        .await;
    assert!(app.agent_running && app.plan_mode && app.history.contains(draft));
    assert!(app.input.is_empty() && app.reference_panel.is_none());
    tokio::time::timeout(Duration::from_secs(4), async {
        while let Some(e) = rx.recv().await {
            if matches!(e,UiEvent::Agent(ref event) if event.is_terminal()) {
                break;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(app.session.history().await[0].content, "inspect @demo.md");
}

#[tokio::test]
async fn reference_errors_cancellation_and_busy_runs_keep_the_draft() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = external_app(dir.path());
    let draft = "review @missing";
    app.input.set(draft);
    press(&mut app, K::Enter, M::NONE).await;
    press(&mut app, K::Esc, M::NONE).await;
    assert!(app.reference_panel.is_none());
    press(&mut app, K::Enter, M::NONE).await;
    finish_references(&mut app).await;
    assert!(app.reference_panel.is_none() && !app.agent_running);
    assert_eq!(app.input(), draft);
    app.agent_running = true;
    press(&mut app, K::Enter, M::NONE).await;
    assert!(app.control.steering.drain().is_empty());
    assert_eq!(app.input(), draft);
    assert!(!app.history.contains(draft));
}

pub(super) async fn changes_app(root: &std::path::Path) -> App {
    use baiji_agent::AgentTool;
    let mut app = test_app(root);
    let env = Arc::new(baiji_tools::ExecutionEnv::new(root));
    let history = env.change_history();
    app.session = app.session.with_change_history(history.clone());
    app.handle_slash("checkpoint", "before work", &tx()).await;
    history.begin_task();
    let tool = baiji_tools::tools::WriteTool::new(env);
    std::fs::write(root.join("a.rs"), "from user\n").unwrap();
    for (path, text) in [("a.rs", "from agent\n"), ("new file.rs", "x\n")] {
        let out = tool
            .execute(serde_json::json!({"path":path,"content":text}))
            .await
            .unwrap();
        assert!(!out.is_error);
    }
    app
}

#[tokio::test]
async fn undo_and_redo_retire_checks_only_when_the_review_is_confirmed() {
    use baiji_app::verification::{Report, Status};
    let root = tempfile::tempdir().unwrap();
    let mut app = changes_app(root.path()).await;
    let report = Report::stopped(Status::Passed, 2, "");
    for (i, command) in ["undo", "redo"].into_iter().enumerate() {
        app.session.save_verification_summary(&report).unwrap();
        app.handle_slash(command, "", &tx()).await;
        press(&mut app, K::Esc, M::NONE).await;
        assert!(app.session.task_progress().unwrap().verification.is_some());
        app.handle_slash(command, "", &tx()).await;
        press(&mut app, K::Char('y'), M::NONE).await;
        let workflow = app.session.workflow_snapshot();
        assert_eq!(workflow.verification_history().len(), i + 1);
        assert!(
            app.session
                .task_progress()
                .is_none_or(|p| p.verification.is_none())
        );
        let saved = app
            .session
            .session_library()
            .unwrap()
            .summary(&app.session.id().await)
            .unwrap();
        assert!(saved.task.is_none_or(|p| p.verification.is_none()));
    }
}

#[tokio::test]
async fn changes_panel_review_needs_a_separate_explicit_confirmation() {
    let root = tempfile::tempdir().unwrap();
    let mut app = changes_app(root.path()).await;
    let file = root.path().join("a.rs");
    let new_file = root.path().join("new file.rs");
    app.input.set("/changes");
    press(&mut app, K::Enter, M::NONE).await;
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(96, 24)).unwrap();
    term.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
    let screen = term
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    for word in [
        "Task changes",
        "a.rs",
        "new file.rs",
        "from user",
        "from agent",
    ] {
        assert!(screen.contains(word), "{word} missing from {screen}");
    }
    app.handle_paste("y".into());
    assert!(app.input.is_empty());
    press(&mut app, K::Char('y'), M::NONE).await;
    press(&mut app, K::Down, M::NONE).await;
    assert_eq!(app.changes.as_ref().unwrap().view.path, "new file.rs");
    press(&mut app, K::Char('u'), M::NONE).await;
    let panel = app.changes.as_ref().unwrap();
    assert!(panel.reverse && panel.set.files().len() == 1 && panel.title.contains("Removals 1"));
    assert_eq!(panel.view.deletions, 1);
    press(&mut app, K::Enter, M::NONE).await;
    press(&mut app, K::Char('y'), M::CONTROL).await;
    press(&mut app, K::Esc, M::NONE).await;
    assert!(new_file.exists());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "from agent\n");
    app.handle_slash("undo", "new file.rs", &tx()).await;
    press(&mut app, K::Char('y'), M::NONE).await;
    assert!(!new_file.exists());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "from agent\n");
    app.handle_slash("restore", "before work", &tx()).await;
    press(&mut app, K::Char('y'), M::NONE).await;
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "from user\n");
    assert!(app.session.history().await.is_empty());
    assert!(!app.agent_running);
}

#[tokio::test]
async fn changes_panel_rejects_busy_plan_mode_and_late_conflicts() {
    let root = tempfile::tempdir().unwrap();
    let mut app = changes_app(root.path()).await;
    app.agent_running = true;
    app.handle_slash("undo", "all", &tx()).await;
    assert!(app.changes.is_none());
    app.agent_running = false;
    app.set_plan_mode(true).await;
    app.handle_slash("restore", "before work", &tx()).await;
    assert!(app.changes.is_none());
    app.handle_slash("diff", "a.rs", &tx()).await;
    assert!(!app.changes.as_ref().unwrap().reverse);
    press(&mut app, K::Char('u'), M::NONE).await;
    assert!(app.changes.is_none());
    app.set_plan_mode(false).await;
    app.handle_slash("undo", "all", &tx()).await;
    assert!(app.changes.as_ref().unwrap().set.can_restore());
    let file = root.path().join("new file.rs");
    std::fs::write(&file, "later edits").unwrap();
    press(&mut app, K::Char('y'), M::NONE).await;
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "later edits");
    assert_eq!(
        std::fs::read_to_string(root.path().join("a.rs")).unwrap(),
        "from agent\n"
    );
    app.handle_slash("undo", "", &tx()).await;
    assert!(!app.changes.as_ref().unwrap().set.can_restore());
    press(&mut app, K::Esc, M::NONE).await;
    app.handle_slash("new", "", &tx()).await;
    let history = app.session.change_history().unwrap();
    assert!(history.checkpoints().is_empty());
    assert!(
        history
            .review(baiji_app::changes::Selection::Task)
            .unwrap()
            .files()
            .is_empty()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn verification_auto_runs_after_edits_and_manual_checks_stay_out_of_history() {
    use baiji_agent::AgentTool;
    use baiji_app::verification::{Settings, Status};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut app = test_app(root);
    let env = Arc::new(baiji_tools::ExecutionEnv::new(root));
    let mut tools = baiji_agent::ToolRegistry::new();
    tools.register(Arc::new(baiji_tools::tools::BashTool::new(env.clone())));
    let runtime = Arc::new(baiji_agent::AgentRuntime::new(Arc::new(Echo)).with_tools(tools));
    let mut h = AgentHarness::new(runtime, root.join("verification-sessions")).unwrap();
    h.set_workdir(root);
    std::fs::create_dir_all(root.join(".baiji")).unwrap();
    std::fs::write(
        root.join(".baiji/verify.json"),
        r#"{"commands":["test -f check.txt"]}"#,
    )
    .unwrap();
    let settings = Settings::load(root, &Default::default());
    let changes = env.change_history();
    changes.begin_task();
    app.session = SessionManager::from(h)
        .with_change_history(changes)
        .with_verification(settings);
    let (tx, mut rx) = mpsc::channel(UI_EVENT_CAPACITY);
    app.handle_slash("verify", "on", &tx).await;
    app.verification.conversation = true;
    app.agent_running = true;
    app.on_agent_event(
        AgentEvent::RunCompleted {
            answer: "read only".into(),
        },
        &tx,
    );
    assert!(!app.verifying());
    let tool = baiji_tools::tools::WriteTool::new(env);
    let output = tool
        .execute(serde_json::json!({"path":"check.txt","content":"line\n"}))
        .await
        .unwrap();
    assert!(!output.is_error);
    app.verification.conversation = true;
    app.agent_running = true;
    app.auto_turns = 1;
    app.on_agent_event(
        AgentEvent::RunCompleted {
            answer: "done".into(),
        },
        &tx,
    );
    for manual in [false, true] {
        if manual {
            app.handle_slash("verify", "", &tx).await;
        }
        assert!(app.verifying() && app.agent_running);
        app.input.set("draft");
        press(&mut app, K::Enter, M::NONE).await;
        assert_eq!(app.input(), "draft");
        tokio::time::timeout(Duration::from_secs(4), async {
            while let Some(event) = rx.recv().await {
                if let UiEvent::Verified {
                    manual: was_manual,
                    report,
                } = event
                {
                    assert_eq!(was_manual, manual);
                    assert_eq!(report.status, Status::Passed);
                    if !manual {
                        assert_eq!(report.lines, Some((1, 0)));
                    }
                    app.finish_verification(was_manual, report, &tx);
                    break;
                }
            }
        })
        .await
        .unwrap();
        assert!(!app.verifying() && !app.agent_running);
    }
    app.handle_slash("verify", "last", &tx).await;
    assert!(app.session.history().await.is_empty());
    app.handle_slash("verify", "off", &tx).await;
    app.verification.conversation = true;
    app.after_task(true, &tx);
    assert!(!app.verifying());
    assert_eq!(
        app.verification.last.as_ref().unwrap().status,
        Status::Unverified
    );
    app.handle_slash("new", "", &tx).await;
    assert!(app.verification.last.is_none());
}

#[tokio::test]
async fn verification_cannot_start_from_plan_interruption_or_denial() {
    use baiji_app::verification::Status;
    let dir = tempfile::tempdir().unwrap();
    let mut app = changes_app(dir.path()).await;
    let (tx, _rx) = mpsc::channel(UI_EVENT_CAPACITY);
    app.handle_slash("verify", "on", &tx).await;
    app.set_plan_mode(true).await;
    app.handle_slash("verify", "", &tx).await;
    assert!(!app.verifying());
    app.set_plan_mode(false).await;
    app.verification.conversation = true;
    app.verification.denied = true;
    app.after_task(true, &tx);
    assert_eq!(
        app.verification.last.as_ref().unwrap().status,
        Status::Blocked
    );
    app.verification.denied = false;
    app.verification.conversation = true;
    app.control.cancel.cancel();
    app.after_task(true, &tx);
    assert_eq!(
        app.verification.last.as_ref().unwrap().status,
        Status::Interrupted
    );
    assert!(!app.verifying());
}

pub(super) fn controlled_app(dir: &std::path::Path) -> App {
    let mut app = test_app(dir);
    let runtime = Arc::new(baiji_agent::AgentRuntime::new(Arc::new(Pending)));
    let mut h = AgentHarness::new(runtime, dir.join("controlled")).unwrap();
    h.set_workdir(dir);
    h.set_todos(Arc::new(baiji_harness::TodoStore::new()));
    h.goal_set("Initial Goal").unwrap();
    app.session = h.into();
    app.todos = app.session.todo_store();
    app.session_id = app.session.info().unwrap().meta.id;
    app
}

pub(super) async fn wait_for_start(rx: &mut mpsc::Receiver<UiEvent>) {
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .unwrap(),
        Some(UiEvent::Agent(AgentEvent::TurnStarted { .. }))
    ));
}

pub(super) async fn wait_for_control(
    app: &mut App,
    tx: &mpsc::Sender<UiEvent>,
    rx: &mut mpsc::Receiver<UiEvent>,
) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while app.agent_running {
            let event = rx.recv().await.unwrap();
            if let UiEvent::Agent(event) = event {
                app.on_agent_event(event, tx);
            }
        }
    })
    .await
    .expect("control blocked on the active harness");
}

#[tokio::test]
async fn lifecycle_progress_pause_continue_stop_and_steering_are_independent() {
    use baiji_harness::TaskStatus;
    let dir = tempfile::tempdir().unwrap();
    let mut app = controlled_app(dir.path());
    let (tx, mut rx) = mpsc::channel(UI_EVENT_CAPACITY);
    app.handle_slash("todo", "add first item", &tx).await;
    app.spawn_run("work".into(), tx.clone());
    wait_for_start(&mut rx).await;
    assert!(app.session.info().is_none());
    app.handle_slash("progress", "", &tx).await;
    assert!(app.lines.iter().any(|l|matches!(l,ChatLine::System(t) if t.contains("Initial Goal")&&t.contains("Running")&&t.contains("first item"))));
    app.control.steering.push("preserve this");
    app.handle_slash("pause", "", &tx).await;
    wait_for_control(&mut app, &tx, &mut rx).await;
    assert_eq!(app.input(), "preserve this");
    assert!(app.control.steering.is_empty());
    assert_eq!(
        app.session.task_progress().unwrap().status,
        TaskStatus::Paused
    );
    let id = app.session_id.clone();
    app.switch_session(&id).await;
    app.handle_slash("continue", "", &tx).await;
    wait_for_start(&mut rx).await;
    app.handle_slash("stop", "", &tx).await;
    wait_for_control(&mut app, &tx, &mut rx).await;
    app.switch_session(&id).await;
    assert_eq!(
        app.session.task_progress().unwrap().status,
        TaskStatus::Cancelled
    );
    app.handle_slash("continue", "", &tx).await;
    assert!(!app.agent_running);
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn lifecycle_todo_and_goal_changes_safely_pause_the_current_run() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = controlled_app(dir.path());
    let (tx, mut rx) = mpsc::channel(UI_EVENT_CAPACITY);
    app.handle_slash("todo", "add original", &tx).await;
    app.spawn_run("work".into(), tx.clone());
    wait_for_start(&mut rx).await;
    for invalid in ["done 99", "edit 1", "remove 1 trailing", "add"] {
        app.handle_slash("todo", invalid, &tx).await;
        assert!(!app.control.cancel.is_cancelled());
    }
    app.handle_slash("todo", "edit 1 修复 ApiClient", &tx).await;
    wait_for_control(&mut app, &tx, &mut rx).await;
    let task = app.session.task_progress().unwrap();
    assert_eq!(task.next.as_deref(), Some("修复 ApiClient"));
    assert!(task.paused && task.can_continue);
    app.handle_slash("continue", "", &tx).await;
    wait_for_start(&mut rx).await;
    app.handle_slash("goal", "Replace Current Goal", &tx).await;
    wait_for_control(&mut app, &tx, &mut rx).await;
    assert_eq!(
        app.session.info().unwrap().goal.as_deref(),
        Some("Replace Current Goal")
    );
    assert!(!app.agent_running);
}

#[tokio::test]
async fn lifecycle_approval_keys_are_isolated_from_pause_commands() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = controlled_app(dir.path());
    let (tx, mut rx) = mpsc::channel(UI_EVENT_CAPACITY);
    app.spawn_run("work".into(), tx.clone());
    wait_for_start(&mut rx).await;
    let (reply, mut response) = tokio::sync::oneshot::channel();
    app.show_confirmation(crate::confirm::ConfirmDialog {
        request: baiji_agent::ConfirmationRequest::new(
            "write",
            serde_json::json!({"path":"x","content":"y"}),
        ),
        reply,
    });
    type_str(&mut app, "/progress").await;
    press(&mut app, K::Enter, M::NONE).await;
    assert!(
        app.approval_command()
            .unwrap()
            .contains("Awaiting approval")
    );
    type_str(&mut app, "/pause").await;
    assert!(response.try_recv().is_err());
    assert!(app.pending.is_some());
    press(&mut app, K::Enter, M::NONE).await;
    assert!(matches!(
        response.await.unwrap(),
        baiji_agent::ConfirmationDecision::Deny(_)
    ));
    wait_for_control(&mut app, &tx, &mut rx).await;
    assert!(app.pending.is_none() && app.session.task_progress().unwrap().paused);
}
