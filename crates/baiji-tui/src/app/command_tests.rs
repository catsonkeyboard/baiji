//! TUI integration tests for transient questions and local command lookup.
use super::input_tests::{
    app_with_provider, controlled_app, finish_references, press, test_app, type_str,
    wait_for_control, wait_for_start,
};
use super::*;
use baiji_ai::{ChatRequest, StreamChunk};
use baiji_app::side_question::Finish;
use crossterm::event::{KeyCode as K, KeyModifiers as M};
use std::sync::Mutex;

#[derive(Default)]
struct Probe(Mutex<Vec<ChatRequest>>);
#[async_trait::async_trait]
impl baiji_ai::Provider for Probe {
    async fn chat(&self, _: ChatRequest) -> anyhow::Result<baiji_ai::ChatResponse> {
        unreachable!()
    }
    async fn chat_stream(
        &self,
        req: ChatRequest,
    ) -> anyhow::Result<futures::stream::BoxStream<'static, anyhow::Result<StreamChunk>>> {
        use futures::StreamExt;
        let last = req.messages.last().unwrap().content.clone();
        self.0.lock().unwrap().push(req);
        if last.starts_with("{\"files\":") || last.starts_with("{\"truncated\":") {
            if last.contains("TOOL-ATTEMPT") {
                return Ok(futures::stream::iter([
                    Ok(StreamChunk::ToolCallStart {
                        id: "fake".into(),
                        name: "write".into(),
                    }),
                    Ok(StreamChunk::Done),
                ])
                .boxed());
            }
            if last.contains("NEVER-REPLY") {
                return Ok(futures::stream::pending().boxed());
            }
            let body = if last.contains("SPLIT-DRAFT") {
                serde_json::json!({"groups":[
                    {"files":[1],"type":"feat","scope":"cart","en":"add cart","zh":"新增购物车","body_en":"Support orders","body_zh":"支持订单"},
                    {"files":[2],"type":"fix","scope":"ledger","en":"round totals","zh":"修复结算误差","body_en":"Limit precision","body_zh":"限定精度"}
                ]})
            } else {
                let anchor = if last.contains("BAD-ANCHOR") {
                    "N77"
                } else {
                    "N1"
                };
                serde_json::json!({"findings":[{"file":1,"anchor":anchor,"severity":"high","category":"bug","title":"Invalid index","impact":"Out of bounds","fix":"Check length"}]})
            };
            return Ok(futures::stream::iter([
                Ok(StreamChunk::Reasoning("SECRET-REASONING".into())),
                Ok(StreamChunk::Content(body.to_string())),
                Ok(StreamChunk::Done),
            ])
            .boxed());
        }
        // Reference tests want exactly one provider request per submission.
        if last.starts_with("read @one") || last == "review again" {
            return Ok(futures::stream::iter([
                Ok(StreamChunk::Content("ok".into())),
                Ok(StreamChunk::Done),
            ])
            .boxed());
        }
        if last == "pending main" || last.ends_with("never answer") {
            return Ok(futures::stream::pending().boxed());
        }
        if last.ends_with("provider error") {
            anyhow::bail!("RAW-SENSITIVE-ERROR");
        }
        if last.ends_with("limit") {
            return Ok(
                futures::stream::iter([Ok(StreamChunk::Content("界".repeat(30000)))]).boxed(),
            );
        }
        Ok(futures::stream::iter(vec![
            Ok(StreamChunk::Reasoning("hidden".into())),
            Ok(StreamChunk::Content("Private".into())),
            Ok(StreamChunk::ToolCallStart {
                id: "fake".into(),
                name: "write".into(),
            }),
            Ok(StreamChunk::ToolCallArguments {
                id: "fake".into(),
                arguments: "secret-arguments".into(),
            }),
            Ok(StreamChunk::Content(" reply".into())),
            Ok(StreamChunk::Done),
        ])
        .boxed())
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

async fn receive(app: &mut App) {
    tokio::time::timeout(Duration::from_secs(4), async {
        while app.btw.as_ref().unwrap().finish.is_none() {
            btw::Panel::receive(&mut app.btw).await;
        }
    })
    .await
    .unwrap();
}
fn screen(app: &mut App, width: u16, height: u16) -> String {
    let mut term =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
    term.draw(|f| crate::ui::draw(f, app)).unwrap();
    // TestBackend stores a padding cell after a double-width symbol.
    let mut text = String::new();
    for row in term.backend().buffer().content.chunks(width as usize) {
        let mut col = 0;
        while col < row.len() {
            let glyph = row[col].symbol();
            text.push_str(glyph);
            col += unicode_width::UnicodeWidthStr::width(glyph).max(1);
        }
        text.push('\n');
    }
    text
}

#[tokio::test]
async fn btw_keeps_history_budget_and_plan_approval_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(Probe::default());
    let mut app = app_with_provider(dir.path(), provider.clone());
    let history = dir.path().join("prompt-history.jsonl");
    app.set_prompt_history(PromptHistory::load(history.clone()));
    let log = dir
        .path()
        .join("sessions")
        .join(format!("{}.jsonl", app.session_id));
    let snapshot = std::fs::read(&log).unwrap();
    app.lines.push(ChatLine::user("Main prompt"));
    app.lines.push(ChatLine::assistant("Answer context"));
    app.lines.push(ChatLine::System("private-system".into()));
    app.lines.push(ChatLine::Tool("private-tool".into()));
    app.thinking = "private-reasoning".into();
    app.awaiting_plan = true;
    let question = "/btw Explain @src/never.rs";
    app.input.set(question);
    press(&mut app, K::Enter, M::NONE).await;
    receive(&mut app).await;
    let panel = app.btw.as_ref().unwrap();
    assert_eq!(panel.answer, "Private reply");
    assert_eq!(panel.context_count, 2);
    let visible = screen(&mut app, 100, 28);
    assert!(visible.contains("Private reply") && !visible.contains("secret-arguments"));
    screen(&mut app, 20, 6);
    press(&mut app, K::Esc, M::NONE).await;
    assert!(app.btw.is_none() && app.awaiting_plan && !app.agent_running);
    assert!(!history.exists() && !app.history.contains(question));
    assert_eq!(snapshot, std::fs::read(&log).unwrap());
    assert_eq!(app.lines.len(), 4);
    assert!(app.session.history().await.is_empty());
    assert_eq!(app.session.task_usage().tokens, 0);
    let requests = provider.0.lock().unwrap();
    let req = &requests[0];
    let user = &req.messages.last().unwrap().content;
    assert!(req.tools.is_none() && user.contains("Main prompt") && user.contains("Answer context"));
    assert!(!user.contains("private-") && user.ends_with("Explain @src/never.rs"));
}

#[tokio::test]
async fn btw_works_while_harness_is_locked_and_escape_does_not_cancel_main() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(Probe::default());
    let mut app = app_with_provider(dir.path(), provider.clone());
    let (tx, mut rx) = mpsc::channel(UI_EVENT_CAPACITY);
    app.input.set("pending main");
    app.submit_input(&tx).await;
    wait_for_start(&mut rx).await;
    tokio::time::timeout(Duration::from_secs(3), async {
        while provider.0.lock().unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(app.session.info().is_none());
    app.input.set("/btw side question");
    app.submit_input(&tx).await;
    receive(&mut app).await;
    assert_eq!(app.btw.as_ref().unwrap().answer, "Private reply");
    assert!(
        provider.0.lock().unwrap()[1].messages[1]
            .content
            .contains("pending main")
    );
    press(&mut app, K::Esc, M::NONE).await;
    app.input.set("/btw --no-context never answer");
    app.submit_input(&tx).await;
    assert_eq!(app.btw.as_ref().unwrap().context_count, 0);
    press(&mut app, K::Esc, M::NONE).await;
    assert!(
        !app.control.cancel.is_cancelled() && app.agent_running && app.control.steering.is_empty()
    );
    assert_eq!(app.session.task_usage().turns, 1);
    app.control.cancel.cancel();
    wait_for_control(&mut app, &tx, &mut rx).await;
    assert_eq!(app.session.history().await.len(), 1);
    assert_eq!(app.session.history().await[0].content, "pending main");
}

#[tokio::test]
async fn btw_handles_input_limits_and_sanitizes_failures() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(Probe::default());
    let mut app = app_with_provider(dir.path(), provider.clone());
    for invalid in [
        "/btw".to_string(),
        "/btw --no-context".into(),
        "/btw --no-contex sensitive question".into(),
        format!("/btw {}", "x".repeat(8193)),
    ] {
        app.input.set(&invalid);
        press(&mut app, K::Enter, M::NONE).await;
        assert!(app.btw.is_none() && !app.history.contains(&invalid));
        assert_eq!(app.input(), invalid);
    }
    assert!(provider.0.lock().unwrap().is_empty());
    app.input.set("/btw provider error");
    press(&mut app, K::Enter, M::NONE).await;
    receive(&mut app).await;
    assert_eq!(app.btw.as_ref().unwrap().finish, Some(Finish::Failed));
    assert!(!screen(&mut app, 88, 24).contains("RAW-SENSITIVE"));
    press(&mut app, K::Esc, M::NONE).await;
    app.input.set("/btw limit");
    press(&mut app, K::Enter, M::NONE).await;
    receive(&mut app).await;
    let panel = app.btw.as_ref().unwrap();
    assert_eq!(panel.finish, Some(Finish::Truncated));
    assert!(panel.answer.len() <= 65536);
}

#[tokio::test]
async fn help_searches_both_languages_and_dynamic_entries_without_dispatching() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path());
    app.external_commands.push("external-test".into());
    app.templates
        .push(("翻译".into(), "Translate a snippet".into()));
    app.input.set("kept draft");
    press(&mut app, K::F(1), M::NONE).await;
    assert_eq!(
        app.menu.as_ref().unwrap().matches().len(),
        helpers::SLASH_COMMANDS.len() + 2
    );
    press(&mut app, K::Right, M::NONE).await;
    assert!(app.menu.as_ref().unwrap().matches().len() < helpers::SLASH_COMMANDS.len());
    screen(&mut app, 22, 7);
    press(&mut app, K::Esc, M::NONE).await;
    assert_eq!(app.input(), "kept draft");
    app.input.set("/help 验证");
    press(&mut app, K::Enter, M::NONE).await;
    assert!(screen(&mut app, 103, 28).contains("/verify"));
    press(&mut app, K::Char('u'), M::CONTROL).await;
    app.handle_paste("Translate".into());
    press(&mut app, K::Enter, M::NONE).await;
    assert_eq!(app.input(), "/翻译 ");
    app.input.set("/help external-test");
    press(&mut app, K::Enter, M::NONE).await;
    press(&mut app, K::Tab, M::NONE).await;
    assert_eq!(app.input(), "/external-test ");
    assert!(!app.agent_running && app.session.history().await.is_empty());
}

#[tokio::test]
async fn argument_tab_preserves_draft_and_only_inserts_choices() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = controlled_app(dir.path());
    app.handle_slash("todo", "add first", &mpsc::channel(8).0)
        .await;
    for (prefix, complete) in [
        ("/verify pl", "/verify plan "),
        ("/todo do", "/todo done "),
        ("/todo done ", "/todo done 1 "),
        ("/todo next ", "/todo next 1 "),
        ("/todo split ", "/todo split 1 "),
        ("/index imp", "/index impact "),
        ("/plan app", "/plan approve "),
        ("/btw --no", "/btw --no-context "),
        ("/thinking hi", "/thinking high "),
    ] {
        app.input.set(prefix);
        press(&mut app, K::Tab, M::NONE).await;
        assert_eq!(app.input(), complete);
        assert!(!app.agent_running);
    }
    app.input.set("/todo ed 1 保留 ApiClient");
    app.input.set_cursor("/todo ed".len());
    press(&mut app, K::Tab, M::NONE).await;
    assert_eq!(app.input(), "/todo edit 1 保留 ApiClient");
    app.input.set("/verify ");
    press(&mut app, K::Tab, M::NONE).await;
    assert!(app.menu.is_some());
    press(&mut app, K::Down, M::NONE).await;
    press(&mut app, K::Enter, M::NONE).await;
    assert_eq!(app.input(), "/verify last ");
    assert!(!app.verifying());
    app.input.set("/verfy plan");
    press(&mut app, K::Enter, M::NONE).await;
    assert!(
        app.lines
            .iter()
            .any(|line| matches!(line,ChatLine::System(s) if s.contains("/verify")))
    );
    assert_eq!(app.input(), "/verfy plan");
    assert!(!app.agent_running && app.control.steering.is_empty());
}

#[tokio::test]
async fn help_keeps_search_input_separate_from_late_approval() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path());
    app.open_help("");
    let (reply, mut decision) = tokio::sync::oneshot::channel();
    app.show_confirmation(crate::confirm::ConfirmDialog {
        request: baiji_agent::ConfirmationRequest::new(
            "write",
            serde_json::json!({"path":"x","content":"y"}),
        ),
        reply,
    });
    type_str(&mut app, "ay").await;
    assert!(screen(&mut app, 108, 26).contains("needs approval"));
    assert!(decision.try_recv().is_err());
    press(&mut app, K::Esc, M::NONE).await;
    press(&mut app, K::Char('n'), M::NONE).await;
    assert!(matches!(
        decision.await.unwrap(),
        baiji_agent::ConfirmationDecision::Deny(_)
    ));
}

#[tokio::test]
async fn commands_reject_extra_arguments_and_offer_corrections_without_changing_state() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path());
    for (line, suggestion) in [
        ("/verify paln", "/verify plan"),
        ("/experts onn", "/experts on"),
        ("/todo remvoe 1", "/todo remove"),
        ("/quit now", "/quit"),
    ] {
        app.input.set(line);
        assert!(!press(&mut app, K::Enter, M::NONE).await);
        assert_eq!(app.input(), line);
        assert!(matches!(app.lines.last(),Some(ChatLine::System(s)) if s.contains(suggestion)));
        assert!(!app.session.info().unwrap().experts && !app.agent_running);
    }
}

#[tokio::test]
async fn help_and_completion_stay_local_across_languages_and_pending_plans() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = controlled_app(dir.path());
    let env = baiji_tools::ExecutionEnv::new(dir.path());
    app.session = app.session.with_change_history(env.change_history());
    app.session
        .change_history()
        .unwrap()
        .checkpoint("中文 checkpoint")
        .unwrap();
    app.strings = crate::i18n::Strings::for_lang(crate::i18n::Lang::Zh);
    app.awaiting_plan = true;
    app.input.set("/help verify");
    press(&mut app, K::Enter, M::NONE).await;
    let text = screen(&mut app, 110, 34);
    assert!(
        text.contains("命令") && text.contains("/verify") && text.contains("验证"),
        "{text}"
    );
    press(&mut app, K::Esc, M::NONE).await;
    assert!(app.awaiting_plan);
    app.input.set("/restore 中");
    press(&mut app, K::Tab, M::NONE).await;
    assert_eq!(app.input(), "/restore 中文 checkpoint ");
    assert!(!app.agent_running && app.changes.is_none());
    app.input.set("/");
    press(&mut app, K::Enter, M::NONE).await;
    assert!(app.menu.is_some() && app.session.history().await.is_empty());
}

#[tokio::test]
async fn completion_uses_tracked_paths_even_after_a_read_only_task() {
    let root = tempfile::tempdir().unwrap();
    let mut app = super::input_tests::changes_app(root.path()).await;
    app.session.change_history().unwrap().begin_task();
    app.input.set("/diff new");
    press(&mut app, K::Tab, M::NONE).await;
    assert_eq!(app.input(), "/diff new file.rs ");
    app.input.set("/undo a");
    press(&mut app, K::Tab, M::NONE).await;
    assert!(app.menu.is_some());
    press(&mut app, K::Down, M::NONE).await;
    press(&mut app, K::Enter, M::NONE).await;
    assert_eq!(app.input(), "/undo a.rs ");
    assert!(app.changes.is_none());
    assert!(root.path().join("new file.rs").exists());
}

#[tokio::test]
async fn context_picker_marks_multiple_paths_and_preserves_suffix_and_draft() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path());
    app.workdir = dir.path().to_owned();
    for name in ["first note.rs", "second note.rs"] {
        std::fs::write(dir.path().join(name), "one\ntwo\n").unwrap();
    }
    let draft = "查看 @nte#L2 后面";
    for cancel in [true, false] {
        app.input.set(draft);
        app.input.set_cursor(draft.find('#').unwrap());
        press(&mut app, K::Tab, M::NONE).await;
        finish_references(&mut app).await;
        for k in [K::Char(' '), K::Down, K::Char(' ')] {
            press(&mut app, k, M::NONE).await;
        }
        assert!(screen(&mut app, 90, 22).contains("2/8"));
        press(&mut app, if cancel { K::Esc } else { K::Enter }, M::NONE).await;
        assert!(!app.agent_running);
        if cancel {
            assert_eq!(app.input(), draft);
        }
    }
    assert_eq!(
        app.input(),
        "查看 @\"first note.rs\"#L2 @\"second note.rs\"#L2 后面"
    );
}

#[tokio::test]
async fn context_preview_reduces_exact_snapshot_and_reloads_only_confirmed_pins() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(Probe::default());
    let mut app = app_with_provider(dir.path(), provider.clone());
    app.workdir = dir.path().to_owned();
    std::fs::write(dir.path().join("one"), "outside\nORIGINAL\noutside").unwrap();
    std::fs::write(dir.path().join("two"), "OMITTED").unwrap();
    let (tx, mut rx) = mpsc::channel(UI_EVENT_CAPACITY);
    let draft = "read @one#L2 @two";
    app.input.set(draft);
    app.submit_input(&tx).await;
    finish_references(&mut app).await;
    std::fs::write(dir.path().join("one"), "outside\nREPLACED\noutside").unwrap();
    for key in [K::Char('p'), K::Right, K::Char('d'), K::Char('c')] {
        press(&mut app, key, M::NONE).await;
    }
    let view = screen(&mut app, 98, 32);
    for label in [
        "Project instructions",
        "System prompt",
        "Attachments",
        "Tool results",
        "Pinned (1)",
        "@one#L2",
    ] {
        assert!(view.contains(label), "{view}");
    }
    press(&mut app, K::Char('y'), M::NONE).await;
    assert!(!app.agent_running);
    press(&mut app, K::Char('c'), M::NONE).await;
    let view = screen(&mut app, 90, 20);
    assert!(view.contains("ORIGINAL") && !view.contains("OMITTED"));
    app.handle_key(KeyEvent::new(K::Char('y'), M::NONE), &tx)
        .await;
    wait_for_control(&mut app, &tx, &mut rx).await;
    assert_eq!(app.selection.recent(), ["one"]);
    assert_eq!(app.session.history().await[0].content, draft);
    {
        let reqs = provider.0.lock().unwrap();
        let msg = &reqs[0].messages.last().unwrap().content;
        assert!(
            msg.contains("ORIGINAL")
                && !msg.contains("outside")
                && !msg.contains("REPLACED")
                && !msg.contains("OMITTED")
        );
    }
    app.input.set("review again");
    app.submit_input(&tx).await;
    finish_references(&mut app).await;
    assert!(screen(&mut app, 90, 20).contains("REPLACED"));
    press(&mut app, K::Char('d'), M::NONE).await;
    assert!(screen(&mut app, 90, 20).contains("All attachments removed"));
    app.handle_key(KeyEvent::new(K::Char('y'), M::NONE), &tx)
        .await;
    wait_for_control(&mut app, &tx, &mut rx).await;
    assert_eq!(
        provider.0.lock().unwrap()[1]
            .messages
            .last()
            .unwrap()
            .content,
        "review again"
    );
    assert_eq!(app.selection.pins(), ["@one#L2"]);
}

#[tokio::test]
async fn context_preferences_are_local_reversible_and_cleared_on_new_session() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path());
    app.workdir = dir.path().to_owned();
    app.awaiting_plan = true;
    std::fs::write(dir.path().join("test.txt"), "TESTONLY").unwrap();
    for args in [
        "pin @test.txt",
        "unpin @test.txt",
        "pin @test.txt",
        "exclude @test.txt",
        "include @test.txt",
        "pin @test.txt",
    ] {
        let input = format!("/context {args}");
        app.input.set(&input);
        press(&mut app, K::Enter, M::NONE).await;
        finish_references(&mut app).await;
        assert!(matches!(
            app.reference_panel,
            Some(references::Panel::Context { .. })
        ));
        assert!(!screen(&mut app, 104, 30).contains("TESTONLY"));
        let _tiny = screen(&mut app, 22, 7);
        assert!(app.awaiting_plan && !app.history.contains(&input));
        assert_eq!(
            app.selection.pins().len(),
            usize::from(args.starts_with("pin "))
        );
        assert_eq!(
            app.selection.exclusions().len(),
            usize::from(args.starts_with("exclude "))
        );
        press(&mut app, K::Esc, M::NONE).await;
    }
    for text in [
        "/plan off",
        "/goal off",
        "/spec list",
        "/btw local",
        "/continue",
        "/help",
        "/context",
        "/goal edit text",
    ] {
        assert!(!app.review_references(text), "{text}");
    }
    app.input.set("inspect");
    press(&mut app, K::Enter, M::NONE).await;
    finish_references(&mut app).await;
    press(&mut app, K::Char('x'), M::NONE).await;
    press(&mut app, K::Esc, M::NONE).await;
    assert_eq!(app.input(), "inspect");
    assert_eq!(app.selection.exclusions().len(), 1);
    assert!(app.selection.pins().is_empty());
    app.input.set("/context include ");
    press(&mut app, K::Tab, M::NONE).await;
    assert_eq!(app.input(), "/context include @test.txt ");
    assert!(app.session.history().await.is_empty());
    app.input.set("/new");
    press(&mut app, K::Enter, M::NONE).await;
    assert!(app.selection.exclusions().is_empty());
}

#[tokio::test]
async fn context_while_running_is_local_and_cannot_approve_a_tool() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = controlled_app(dir.path());
    let (tx, mut rx) = mpsc::channel(UI_EVENT_CAPACITY);
    app.spawn_run("work".into(), tx.clone());
    wait_for_start(&mut rx).await;
    app.input.set("/context");
    app.submit_input(&tx).await;
    assert!(screen(&mut app, 92, 26).contains("Session busy"));
    let (reply, mut decision) = tokio::sync::oneshot::channel();
    app.show_confirmation(crate::confirm::ConfirmDialog {
        request: baiji_agent::ConfirmationRequest::new(
            "write",
            serde_json::json!({"path":"target"}),
        ),
        reply,
    });
    press(&mut app, K::Char('y'), M::NONE).await;
    assert!(screen(&mut app, 105, 25).contains("needs approval"));
    assert!(decision.try_recv().is_err());
    press(&mut app, K::Esc, M::NONE).await;
    press(&mut app, K::Char('n'), M::NONE).await;
    assert!(matches!(
        decision.await.unwrap(),
        baiji_agent::ConfirmationDecision::Deny(_)
    ));
    assert!(app.agent_running && app.control.steering.is_empty());
    app.control.cancel.cancel();
    wait_for_control(&mut app, &tx, &mut rx).await;
}

fn approval(
    app: &mut App,
    request: baiji_agent::ConfirmationRequest,
) -> tokio::sync::oneshot::Receiver<baiji_agent::ConfirmationDecision> {
    let (reply, rx) = tokio::sync::oneshot::channel();
    app.show_confirmation(crate::confirm::ConfirmDialog { request, reply });
    rx
}

#[tokio::test]
async fn permissions_pending_scopes_require_separate_confirmation_and_preserve_draft() {
    use baiji_agent::{ConfirmationDecision as Decision, ConfirmationRequest};
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path());
    app.input.set("user draft");
    for (key, expected) in [
        ('t', Decision::AllowTask),
        ('c', Decision::AllowCommand),
        ('d', Decision::AllowDirectory),
    ] {
        let mut request = ConfirmationRequest::new(
            if key == 'd' { "write" } else { "bash" },
            serde_json::json!({"command":"cargo test"}),
        );
        request.task_scope = true;
        if key == 'd' {
            request.directory = Some(dir.path().to_owned());
        } else {
            request.command_class = Some("cargo test");
        }
        let mut rx = approval(&mut app, request);
        press(&mut app, K::Char('p'), M::NONE).await;
        let panel = screen(&mut app, 108, 27);
        assert!(
            panel.contains("Active permissions") && panel.contains("automatic continuations"),
            "{panel}"
        );
        press(&mut app, K::Char(key), M::NONE).await;
        assert!(screen(&mut app, 90, 18).contains("Grant this scope"));
        app.handle_paste("y".to_string());
        press(&mut app, K::Char('y'), M::CONTROL).await;
        press(&mut app, K::Esc, M::NONE).await;
        assert!(rx.try_recv().is_err());
        press(&mut app, K::Char('p'), M::NONE).await;
        press(&mut app, K::Char(key), M::NONE).await;
        press(&mut app, K::Char('y'), M::NONE).await;
        assert_eq!(rx.await.unwrap(), expected);
        assert!(app.pending.is_none());
        assert_eq!(app.input(), "user draft");
    }
}

#[tokio::test]
async fn permissions_history_does_not_capture_drafts_or_grant_late_or_escalated_approvals() {
    use baiji_agent::{ConfirmationDecision, ConfirmationRequest};
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path());
    app.awaiting_plan = true;
    app.input.set("/permissions history");
    press(&mut app, K::Enter, M::NONE).await;
    assert!(app.awaiting_plan && !app.history.contains("/permissions history"));
    let mut request =
        ConfirmationRequest::new("bash", serde_json::json!({"command":"private-command"}));
    request.reason = Some("mandatory".into());
    let mut rx = approval(&mut app, request);
    type_str(&mut app, "tday").await;
    let display = screen(&mut app, 105, 32);
    assert!(display.contains("needs approval") && !display.contains("private-command"));
    assert!(rx.try_recv().is_err());
    press(&mut app, K::Esc, M::NONE).await;
    type_str(&mut app, "/permissions revoke all").await;
    press(&mut app, K::Enter, M::NONE).await;
    assert!(screen(&mut app, 108, 26).contains("No matching active permission"));
    type_str(&mut app, "tcy").await;
    assert!(rx.try_recv().is_err());
    press(&mut app, K::Esc, M::NONE).await;
    press(&mut app, K::Char('a'), M::NONE).await;
    assert_eq!(rx.await.unwrap(), ConfirmationDecision::Allow);
    assert!(app.session.history().await.is_empty());
}

#[tokio::test]
async fn permissions_unknown_and_project_edits_while_running_are_local() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path());
    app.agent_running = true;
    for cmd in [
        "/permissions grant all",
        "/permissions revoke xx",
        "/permissions trust",
        "/permissions disable server",
    ] {
        app.input.set(cmd);
        press(&mut app, K::Enter, M::NONE).await;
        assert_eq!(app.input(), cmd);
        assert!(app.permissions_panel.is_none() && app.control.steering.is_empty());
    }
    app.strings = crate::i18n::Strings::zh();
    app.input.set("/permissions");
    press(&mut app, K::Enter, M::NONE).await;
    let _ = screen(&mut app, 16, 6);
    assert!(screen(&mut app, 95, 24).contains("有效授权"));
    press(&mut app, K::Right, M::NONE).await;
    assert!(screen(&mut app, 95, 24).contains("审批记录"));
    press(&mut app, K::Right, M::NONE).await;
    assert!(screen(&mut app, 95, 24).contains("项目信任"));
}

#[tokio::test]
async fn granular_undo_and_redo_only_apply_the_reviewed_direction() {
    let root = tempfile::tempdir().unwrap();
    let mut app = super::input_tests::changes_app(root.path()).await;
    let history = app.session.change_history().unwrap().clone();
    let id = history
        .operations()
        .iter()
        .find(|op| op.path == "a.rs")
        .unwrap()
        .id;
    app.input.set("/changes history");
    press(&mut app, K::Enter, M::NONE).await;
    assert!(screen(&mut app, 110, 24).contains("a.rs"));
    app.input.set(format!("/undo hunk {id} "));
    press(&mut app, K::Tab, M::NONE).await;
    assert_eq!(app.input(), format!("/undo hunk {id} 1 "));
    press(&mut app, K::Enter, M::NONE).await;
    assert!(app.changes.as_ref().unwrap().reverse);
    press(&mut app, K::Char('y'), M::NONE).await;
    let read = || std::fs::read_to_string(root.path().join("a.rs")).unwrap();
    assert_eq!(read(), "from user\n");
    app.input.set("/redo");
    press(&mut app, K::Enter, M::NONE).await;
    let before = screen(&mut app, 100, 24);
    assert!(before.contains("Redo") && before.contains("from agent"));
    press(&mut app, K::Esc, M::NONE).await;
    assert_eq!(read(), "from user\n");
    app.input.set("/redo");
    press(&mut app, K::Enter, M::NONE).await;
    press(&mut app, K::Char('y'), M::NONE).await;
    assert_eq!(read(), "from agent\n");
    assert_eq!(history.storage_stats().redo, 0);
}
#[tokio::test]
async fn checkpoint_storage_and_deletion_are_explicit_and_disabled_in_plan_mode() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = super::input_tests::changes_app(dir.path()).await;
    let history = app.session.change_history().unwrap().clone();
    app.input.set("/checkpoint persist on");
    press(&mut app, K::Enter, M::NONE).await;
    assert!(screen(&mut app, 98, 24).contains("Plaintext"));
    app.handle_paste("y".into());
    press(&mut app, K::Char('y'), M::CONTROL).await;
    assert!(!history.storage_stats().active);
    press(&mut app, K::Char('y'), M::NONE).await;
    assert!(history.storage_stats().active);
    app.set_plan_mode(true).await;
    app.input.set("/checkpoint persist off");
    press(&mut app, K::Enter, M::NONE).await;
    assert!(app.storage_prompt.is_none());
    assert!(history.storage_stats().active);
    app.set_plan_mode(false).await;
    app.input.set("/checkpoint drop ");
    press(&mut app, K::Tab, M::NONE).await;
    assert_eq!(app.input(), "/checkpoint drop before work ");
    press(&mut app, K::Enter, M::NONE).await;
    press(&mut app, K::Esc, M::NONE).await;
    assert_eq!(history.checkpoints().len(), 1);
    app.input.set("/checkpoint persist off");
    press(&mut app, K::Enter, M::NONE).await;
    press(&mut app, K::Char('y'), M::NONE).await;
    assert!(!history.storage_stats().active);
    assert_eq!(history.checkpoints().len(), 1);
}

fn local_git(dir: &std::path::Path, args: &[&str]) {
    let ok = std::process::Command::new("git")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .current_dir(dir)
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@example.invalid",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        ok.status.success(),
        "{args:?} {}",
        String::from_utf8_lossy(&ok.stderr)
    );
}

async fn finish_git(app: &mut App) {
    let result = tokio::time::timeout(Duration::from_secs(12), App::receive_git(&mut app.git))
        .await
        .unwrap();
    app.show_git(result);
}
async fn query_git(app: &mut App, cmd: &str) -> String {
    app.input.set(cmd);
    press(app, K::Enter, M::NONE).await;
    finish_git(app).await;
    screen(app, 120, 29)
}

#[tokio::test]
async fn git_status_attributes_preexisting_changes_and_agent_writes_without_sending_a_prompt() {
    use baiji_agent::AgentTool;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut app = test_app(root);
    app.workdir = root.to_owned();
    let env = Arc::new(baiji_tools::ExecutionEnv::new(root));
    let history = env.change_history();
    app.session = app.session.with_change_history(history.clone());
    local_git(root, &["init", "-b", "main"]);
    std::fs::write(root.join("test.txt"), "original\n").unwrap();
    local_git(root, &["add", "test.txt"]);
    local_git(root, &["commit", "-m", "first revision"]);
    std::fs::write(root.join("test.txt"), "mine\n").unwrap();
    local_git(root, &["add", "test.txt"]);
    app.awaiting_plan = true;
    let _ = query_git(&mut app, "/git").await;
    press(&mut app, K::Esc, M::NONE).await;
    history.begin_task();
    let tool = baiji_tools::tools::WriteTool::new(env);
    let written = tool
        .execute(serde_json::json!({"path":"test.txt","content":"mine\nadded\n"}))
        .await
        .unwrap();
    assert!(!written.is_error);
    let status = query_git(&mut app, "/git status").await;
    assert!(
        status.contains("MM") && status.contains("Pre-existing") && status.contains("Baiji"),
        "{status}"
    );
    assert!(app.awaiting_plan && app.git_branch() == Some("main"));
    press(&mut app, K::Right, M::NONE).await;
    finish_git(&mut app).await;
    assert!(screen(&mut app, 96, 21).contains("+added"));
    press(&mut app, K::Right, M::NONE).await;
    finish_git(&mut app).await;
    let staged = screen(&mut app, 96, 21);
    assert!(staged.contains("+mine") && !staged.contains("+added"));
    press(&mut app, K::Esc, M::NONE).await;
    std::fs::write(root.join("test.txt"), "external\n").unwrap();
    let changed = query_git(&mut app, "/git").await;
    assert!(changed.contains("Changed since Baiji"), "{changed}");
    press(&mut app, K::Esc, M::NONE).await;
    for (cmd, needle) in [
        ("/history test.txt", "first revision"),
        ("/blame test.txt#L1", "external"),
    ] {
        let view = query_git(&mut app, cmd).await;
        assert!(view.contains(needle), "{view}");
        assert!(!app.history.contains(cmd));
        press(&mut app, K::Esc, M::NONE).await;
    }
    assert!(!app.agent_running && app.session.history().await.is_empty());
}

#[tokio::test]
async fn git_branch_creation_switch_and_cancellation_require_explicit_fresh_confirmation() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    local_git(root, &["init", "-b", "main"]);
    std::fs::write(root.join("a"), "first\n").unwrap();
    local_git(root, &["add", "a"]);
    local_git(root, &["commit", "-m", "initial"]);
    let app_dir = tempfile::tempdir().unwrap();
    let mut app = test_app(app_dir.path());
    app.workdir = root.into();
    let repo = baiji_app::git::Repository::open(root).unwrap();
    app.set_plan_mode(true).await;
    for cmd in ["/branch create demo", "/branch switch demo"] {
        app.input.set(cmd);
        press(&mut app, K::Enter, M::NONE).await;
        assert!(app.git.panel.is_none());
        assert_eq!(app.input(), cmd);
    }
    app.set_plan_mode(false).await;
    app.agent_running = true;
    app.input.set("/branch create demo");
    press(&mut app, K::Enter, M::NONE).await;
    assert!(app.git.panel.is_none() && app.control.steering.is_empty());
    app.agent_running = false;
    assert!(
        query_git(&mut app, "/branch create demo")
            .await
            .contains("Create a local branch")
    );
    app.handle_paste("y".into());
    press(&mut app, K::Char('y'), M::CONTROL).await;
    press(&mut app, K::Enter, M::NONE).await;
    press(&mut app, K::Esc, M::NONE).await;
    assert_eq!(repo.branches().unwrap().len(), 1);
    query_git(&mut app, "/branch create demo").await;
    press(&mut app, K::Char('y'), M::NONE).await;
    finish_git(&mut app).await;
    assert_eq!(repo.branches().unwrap().len(), 2);
    assert_eq!(app.git_branch(), Some("main"));
    press(&mut app, K::Esc, M::NONE).await;
    app.input.set("/branch switch de");
    press(&mut app, K::Tab, M::NONE).await;
    assert_eq!(app.input(), "/branch switch demo ");
    press(&mut app, K::Enter, M::NONE).await;
    finish_git(&mut app).await;
    press(&mut app, K::Char('y'), M::NONE).await;
    finish_git(&mut app).await;
    assert_eq!(repo.status().unwrap().branch.as_deref(), Some("demo"));
    assert_eq!(app.git_branch(), Some("demo"));
    assert!(!app.history.contains("/branch create demo"));
}

#[tokio::test]
async fn git_reference_preview_and_late_approval_stay_isolated() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    local_git(root, &["init", "-b", "main"]);
    std::fs::write(root.join("file"), "before").unwrap();
    local_git(root, &["add", "file"]);
    local_git(root, &["commit", "-m", "before"]);
    std::fs::write(root.join("file"), "after").unwrap();
    let app_dir = tempfile::tempdir().unwrap();
    let mut app = test_app(app_dir.path());
    app.workdir = root.into();
    app.input.set("review @git:di");
    press(&mut app, K::Tab, M::NONE).await;
    finish_references(&mut app).await;
    assert_eq!(app.input(), "review @git:diff ");
    press(&mut app, K::Enter, M::NONE).await;
    finish_references(&mut app).await;
    assert!(screen(&mut app, 112, 26).contains("+after"));
    press(&mut app, K::Esc, M::NONE).await;
    assert_eq!(app.input(), "review @git:diff ");
    app.agent_running = true;
    query_git(&mut app, "/history").await;
    let mut rx = approval(
        &mut app,
        baiji_agent::ConfirmationRequest::new("write", serde_json::json!({})),
    );
    type_str(&mut app, "ay").await;
    assert!(rx.try_recv().is_err());
    assert!(screen(&mut app, 95, 24).contains("needs approval"));
    press(&mut app, K::Esc, M::NONE).await;
    press(&mut app, K::Char('n'), M::NONE).await;
    assert!(matches!(
        rx.await.unwrap(),
        baiji_agent::ConfirmationDecision::Deny(_)
    ));
    assert!(app.control.steering.is_empty());
}

async fn finish_advice(app: &mut App) {
    let result = tokio::time::timeout(
        Duration::from_secs(12),
        advice::Panel::receive(&mut app.advice),
    )
    .await
    .expect("analysis worker timed out");
    app.show_advice(result);
}

fn advice_app(root: &std::path::Path, stage: &str) -> (App, Arc<Probe>) {
    let provider = Arc::new(Probe::default());
    let mut app = app_with_provider(root, provider.clone());
    app.workdir = root.into();
    local_git(root, &["init", "-b", "main"]);
    local_git(root, &["config", "user.name", "fixture"]);
    local_git(root, &["config", "user.email", "fixture@example.invalid"]);
    std::fs::write(root.join("cart"), stage).unwrap();
    std::fs::write(root.join("ledger"), "UNSELECTED").unwrap();
    std::fs::write(root.join(".env"), "SENSITIVE").unwrap();
    local_git(root, &["add", "cart", "ledger", ".env"]);
    std::fs::write(root.join("cart"), "UNSTAGED").unwrap();
    (app, provider)
}

#[tokio::test]
async fn review_previews_the_selection_and_keeps_main_state_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, probe) = advice_app(dir.path(), "STAGED");
    app.awaiting_plan = true;
    app.input.set("/review staged");
    press(&mut app, K::Enter, M::NONE).await;
    finish_advice(&mut app).await;
    assert!(screen(&mut app, 110, 26).contains("STAGED"));
    press(&mut app, K::Right, M::NONE).await;
    press(&mut app, K::Char(' '), M::NONE).await;
    app.handle_paste("y".into());
    press(&mut app, K::Char('y'), M::CONTROL).await;
    assert!(probe.0.lock().unwrap().is_empty());
    press(&mut app, K::Char('y'), M::NONE).await;
    finish_advice(&mut app).await;
    let report = screen(&mut app, 96, 22);
    assert!(
        report.contains("cart:1")
            && report.contains("Invalid index")
            && report.contains("Check length"),
        "{report}"
    );
    assert!(!report.contains("SECRET-REASONING"));
    assert!(app.session.history().await.is_empty());
    assert!(!app.history.contains("/review staged") && app.awaiting_plan && !app.agent_running);
    assert_eq!(app.session.task_usage().turns, 0);
    let requests = probe.0.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.messages.len(), 2);
    let body = &request.messages[1].content;
    assert!(request.tools.is_none() && body.contains("N1 +STAGED"));
    assert!(
        !body.contains("SENSITIVE") && !body.contains("UNSELECTED") && !body.contains("UNSTAGED")
    );
}

#[tokio::test]
async fn invalid_review_or_cancellation_cannot_dispatch_actions() {
    for input in ["BAD-ANCHOR", "TOOL-ATTEMPT", "NEVER-REPLY"] {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, _) = advice_app(dir.path(), input);
        app.input.set("/review staged");
        press(&mut app, K::Enter, M::NONE).await;
        finish_advice(&mut app).await;
        press(&mut app, K::Char('y'), M::NONE).await;
        if input != "NEVER-REPLY" {
            finish_advice(&mut app).await;
            assert!(screen(&mut app, 95, 21).contains("invalid result"));
            press(&mut app, K::Char('c'), M::NONE).await;
            assert!(app.advice.as_ref().unwrap().step == advice::Step::Failed);
        }
        press(&mut app, K::Esc, M::NONE).await;
        assert!(app.advice.is_none() && !app.control.cancel.is_cancelled());
        assert!(
            baiji_app::git::Repository::open(dir.path())
                .unwrap()
                .status()
                .unwrap()
                .head
                .is_none()
        );
    }
}

#[tokio::test]
async fn each_split_commit_requires_its_own_local_confirmation_and_plan_mode_blocks_publication() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, probe) = advice_app(dir.path(), "SPLIT-DRAFT");
    let repo = baiji_app::git::Repository::open(dir.path()).unwrap();
    let original = repo.status().unwrap();
    app.set_plan_mode(true).await;
    app.input.set("/commit split zh");
    press(&mut app, K::Enter, M::NONE).await;
    finish_advice(&mut app).await;
    press(&mut app, K::Char('y'), M::NONE).await;
    finish_advice(&mut app).await;
    let view = screen(&mut app, 108, 27);
    assert!(
        view.contains("feat(cart): 新增购物车") && view.contains("feat(cart): add cart"),
        "{view}"
    );
    press(&mut app, K::Char('c'), M::NONE).await;
    assert!(app.advice.as_ref().unwrap().step == advice::Step::Results);
    app.set_plan_mode(false).await;
    press(&mut app, K::Char('y'), M::NONE).await;
    press(&mut app, K::Char('c'), M::NONE).await;
    finish_advice(&mut app).await;
    assert!(screen(&mut app, 115, 30).contains("unsigned local commit"));
    app.handle_paste("y".into());
    press(&mut app, K::Enter, M::NONE).await;
    press(&mut app, K::Esc, M::NONE).await;
    assert_eq!(repo.status().unwrap(), original);
    press(&mut app, K::Char('e'), M::NONE).await;
    press(&mut app, K::Char('u'), M::CONTROL).await;
    type_str(&mut app, "invalid").await;
    press(&mut app, K::Enter, M::NONE).await;
    assert!(app.advice.as_ref().unwrap().step == advice::Step::Editing);
    press(&mut app, K::Char('u'), M::CONTROL).await;
    app.handle_paste("feat(cart): 支持购物车下单".into());
    press(&mut app, K::Tab, M::NONE).await;
    press(&mut app, K::Char('u'), M::CONTROL).await;
    type_str(&mut app, "处理订单").await;
    press(&mut app, K::Enter, M::NONE).await;
    assert_eq!(repo.status().unwrap(), original);
    for step in 0..2 {
        if step == 1 {
            press(&mut app, K::Char('l'), M::NONE).await;
        }
        press(&mut app, K::Char('c'), M::NONE).await;
        finish_advice(&mut app).await;
        press(&mut app, K::Char('y'), M::NONE).await;
        finish_advice(&mut app).await;
        let h = repo.history(None).unwrap().content;
        assert_eq!(h.lines().count(), step + 1);
        assert!(h.contains("feat(cart): 支持购物车下单"));
        assert_eq!(h.contains("fix(ledger): round totals"), step == 1);
    }
    assert_eq!(probe.0.lock().unwrap().len(), 1);
    assert!(app.session.history().await.is_empty());
    let status = repo.status().unwrap();
    assert!(
        status
            .changes
            .iter()
            .any(|c| c.path == std::path::Path::new(".env") && c.staged())
    );
    assert!(
        status
            .changes
            .iter()
            .any(|c| c.path == std::path::Path::new("cart") && !c.staged() && c.unstaged())
    );
}

fn settings_app(dir: &std::path::Path) -> App {
    let mut app = test_app(dir);
    app.workdir = dir.to_owned();
    std::fs::write(&app.config_path,r#"{"vendor":"glm","api_key":"initial-secret","model":"glm-4.7","ui":{"theme":"dark"},"preserve":42}"#).unwrap();
    app
}

#[tokio::test]
async fn settings_search_preview_confirm_and_reset_project_locally() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = settings_app(dir.path());
    let project = dir.path().join(".baiji/config.json");
    app.awaiting_plan = true;
    app.input.set("/settings project ui");
    press(&mut app, K::Enter, M::NONE).await;
    let page = screen(&mut app, 110, 25);
    assert!(
        page.contains("Project") && page.contains("ui.theme") && page.contains("Running"),
        "{page}"
    );
    assert!(!project.exists());
    press(&mut app, K::Enter, M::NONE).await;
    press(&mut app, K::Down, M::NONE).await;
    press(&mut app, K::Enter, M::NONE).await;
    assert!(screen(&mut app, 74, 20).contains("y save"));
    app.handle_paste("y".into());
    press(&mut app, K::Enter, M::NONE).await;
    press(&mut app, K::Char('y'), M::CONTROL).await;
    assert!(!project.exists());
    assert_eq!(app.theme, Theme::dark());
    type_str(&mut app, "y").await;
    assert_eq!(app.theme, Theme::light());
    let json =
        || serde_json::from_slice::<serde_json::Value>(&std::fs::read(&project).unwrap()).unwrap();
    assert_eq!(json(), serde_json::json!({"ui":{"theme":"light"}}));
    type_str(&mut app, "rn").await;
    assert_eq!(app.theme, Theme::light());
    type_str(&mut app, "ry").await;
    assert_eq!(app.theme, Theme::dark());
    assert!(json()["ui"].get("theme").is_none());
    type_str(&mut app, "/language").await;
    for code in [K::Enter, K::Enter, K::Down, K::Enter, K::Char('y')] {
        press(&mut app, code, M::NONE).await;
    }
    assert_eq!(json()["ui"]["language"], "zh");
    assert!(screen(&mut app, 92, 24).contains("配置中心"));
    for _ in 0..2 {
        press(&mut app, K::Esc, M::NONE).await;
    }
    assert!(app.preferences.is_none() && app.awaiting_plan);
    assert!(!app.history.contains("/settings project ui"));
    assert!(app.session.history().await.is_empty());
}

#[tokio::test]
async fn settings_key_editor_is_private_and_project_restrictions_precede_validation() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = settings_app(dir.path());
    let initial = std::fs::read(&app.config_path).unwrap();
    app.input.set("/settings project api_key");
    press(&mut app, K::Enter, M::NONE).await;
    press(&mut app, K::Enter, M::NONE).await;
    assert!(screen(&mut app, 85, 21).contains("Global only"));
    press(&mut app, K::Tab, M::NONE).await;
    press(&mut app, K::Enter, M::NONE).await;
    app.handle_paste("new-secret".into());
    for code in [K::End, K::Enter] {
        press(&mut app, code, M::NONE).await;
        let page = screen(&mut app, 110, 25);
        assert!(
            !page.contains("initial-secret")
                && !page.contains("new-secret")
                && page.contains("••••")
        );
    }
    assert_eq!(std::fs::read(&app.config_path).unwrap(), initial);
    type_str(&mut app, "y").await;
    assert_eq!(app.settings.api_key, "new-secret");
    assert!(
        std::fs::read_to_string(&app.config_path)
            .unwrap()
            .contains("new-secret")
    );
    assert!(!screen(&mut app, 100, 24).contains("new-secret"));
    type_str(&mut app, "e").await;
    press(&mut app, K::Char('u'), M::CONTROL).await;
    type_str(&mut app, "BAIJI_UNSET_FAKE_KEY").await;
    press(&mut app, K::Enter, M::NONE).await;
    assert!(screen(&mut app, 94, 25).contains("Variable is missing"));
    for _ in 0..2 {
        press(&mut app, K::Esc, M::NONE).await;
    }
    let bad = "/settings api_key forbidden-secret";
    app.input.set(bad);
    press(&mut app, K::Enter, M::NONE).await;
    assert!(app.input.text().is_empty() && !app.history.contains(bad));
    assert!(!screen(&mut app, 110, 27).contains("secret"));
    assert!(app.session.history().await.is_empty());
}

#[tokio::test]
async fn settings_invalid_range_stale_file_reload_and_shortcuts() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = settings_app(dir.path());
    app.input.set("/settings project policy.verify_repair_at");
    assert!(app.complete_argument());
    assert_eq!(
        app.input.text().trim(),
        "/settings project policy.verify_repair_attempts"
    );
    app.input.set("/settings policy.verify_repair_attempts");
    press(&mut app, K::Enter, M::NONE).await;
    press(&mut app, K::Enter, M::NONE).await;
    press(&mut app, K::Char('u'), M::CONTROL).await;
    type_str(&mut app, "3").await;
    press(&mut app, K::Enter, M::NONE).await;
    assert!(screen(&mut app, 86, 22).contains("integer in range"));
    press(&mut app, K::Backspace, M::NONE).await;
    type_str(&mut app, "1").await;
    press(&mut app, K::Enter, M::NONE).await;
    std::fs::write(
        &app.config_path,
        r#"{"vendor":"glm","api_key":"initial-secret","model":"glm-4.7","preserve":77}"#,
    )
    .unwrap();
    type_str(&mut app, "y").await;
    assert!(screen(&mut app, 110, 25).contains("Settings changed"));
    assert_eq!(app.session.verification().repairs, 0);
    for code in [
        K::F(5),
        K::Enter,
        K::Char('u'),
        K::Char('2'),
        K::Enter,
        K::Char('y'),
        K::Esc,
    ] {
        press(
            &mut app,
            code,
            if code == K::Char('u') {
                M::CONTROL
            } else {
                M::NONE
            },
        )
        .await;
    }
    assert_eq!(app.session.verification().repairs, 2);
    let data: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&app.config_path).unwrap()).unwrap();
    assert_eq!(data["preserve"], 77);
    app.input.set("/settings mcp");
    press(&mut app, K::Enter, M::NONE).await;
    let _ = screen(&mut app, 30, 9);
    press(&mut app, K::Enter, M::NONE).await;
    assert!(app.preferences.is_none() && app.permissions_panel.is_some());
    press(&mut app, K::Esc, M::NONE).await;
    app.input.set("/settings vendor");
    press(&mut app, K::Enter, M::NONE).await;
    press(&mut app, K::Enter, M::NONE).await;
    assert!(app.wizard_active() && app.preferences.is_none());
}

#[tokio::test]
async fn settings_saves_only_when_idle_and_preserves_plan_mode() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = settings_app(dir.path());
    app.agent_running = true;
    app.input.set("/settings");
    press(&mut app, K::Enter, M::NONE).await;
    assert!(app.preferences.is_none());
    app.agent_running = false;
    app.plan_mode = true;
    app.input.set("/settings project ui");
    press(&mut app, K::Enter, M::NONE).await;
    press(&mut app, K::Enter, M::NONE).await;
    assert!(screen(&mut app, 90, 19).contains("Exit plan mode"));
    assert!(!dir.path().join(".baiji").exists());
    assert!(app.plan_mode);
}

#[tokio::test]
async fn settings_hot_switches_scoped_overrides_and_json_editor() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = settings_app(dir.path());
    for (command, value) in [
        ("project policy.auto_continue", true),
        ("global policy.auto_continue", true),
        ("project policy.auto_continue", false),
    ] {
        app.input.set(format!("/settings {command}"));
        for key in [K::Enter, K::Enter, K::Char('y'), K::Esc] {
            press(&mut app, key, M::NONE).await;
        }
        assert_eq!(app.auto.enabled, value);
    }
    app.input.set("/settings hooks.tool_call");
    for _ in 0..2 {
        press(&mut app, K::Enter, M::NONE).await;
    }
    app.handle_paste("[\n{\"command\": \"never-execute\", \"timeout_secs\": 5}\n]".into());
    press(&mut app, K::Enter, M::NONE).await;
    let page = screen(&mut app, 110, 26);
    assert!(page.contains("y save") && !page.contains("never-execute"));
    type_str(&mut app, "y").await;
    assert!(!screen(&mut app, 110, 26).contains("never-execute"));
    let data: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&app.config_path).unwrap()).unwrap();
    assert_eq!(data["hooks"]["tool_call"][0]["command"], "never-execute");
    press(&mut app, K::Esc, M::NONE).await;
    app.input.set("/settings policy.auto_verify");
    for key in [K::Enter, K::Enter, K::Char('y'), K::Esc] {
        press(&mut app, key, M::NONE).await;
    }
    assert!(!app.verification.automatic);
    assert!(app.session.history().await.is_empty());
}

#[tokio::test]
async fn models_form_is_private_and_only_one_plain_y_can_persist() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = settings_app(dir.path());
    app.awaiting_plan = true;
    let original = std::fs::read(&app.config_path).unwrap();
    app.input.set("/models add");
    press(&mut app, K::Enter, M::NONE).await;
    for s in [
        "lab",
        "",
        "",
        "https://gateway.invalid/private-path",
        "chat",
        "private-credential",
        "beta",
        "",
    ] {
        type_str(&mut app, s).await;
        let view = screen(&mut app, 105, 26);
        for marker in ["private-credential", "private-path", "initial-secret"] {
            assert!(!view.contains(marker));
        }
        press(&mut app, K::Enter, M::NONE).await;
    }
    let view = screen(&mut app, 110, 24);
    assert!(view.contains("Save new profile") && view.contains("https://gateway.invalid"));
    app.handle_paste("y".into());
    press(&mut app, K::Char('y'), M::CONTROL).await;
    press(&mut app, K::Enter, M::NONE).await;
    assert_eq!(std::fs::read(&app.config_path).unwrap(), original);
    type_str(&mut app, "y").await;
    assert!(screen(&mut app, 100, 24).contains("Saved locally"));
    assert_eq!(app.settings.api_key, "k");
    press(&mut app, K::Esc, M::NONE).await;
    app.input.set("/models use la");
    assert!(app.complete_argument());
    assert_eq!(app.input.text().trim(), "/models use lab");
    press(&mut app, K::Enter, M::NONE).await;
    assert!(screen(&mut app, 72, 20).contains("Switch globally"));
    type_str(&mut app, "n").await;
    assert_eq!(app.settings.model.as_deref(), Some("glm-4.7"));
    press(&mut app, K::Enter, M::NONE).await;
    type_str(&mut app, "y").await;
    assert_eq!(app.session.provider().model(), "beta");
    assert_eq!(app.settings.api_key, "private-credential");
    assert_eq!(app.settings.vendor, "openai");
    assert!(app.awaiting_plan);
    assert!(!app.history.contains("/models add") && !app.history.contains("/models use lab"));
    assert!(app.session.history().await.is_empty());
}

#[tokio::test]
async fn models_invalid_command_busy_state_settings_entry_and_manual_switch() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = settings_app(dir.path());
    let bad = "/models add private-secret";
    app.input.set(bad);
    press(&mut app, K::Enter, M::NONE).await;
    assert!(app.profiles.is_none() && !app.history.contains(bad));
    assert!(!screen(&mut app, 110, 26).contains("private-secret"));
    app.agent_running = true;
    app.input.set("/models");
    press(&mut app, K::Enter, M::NONE).await;
    assert!(app.profiles.is_none());
    app.agent_running = false;
    app.input.set("/settings model");
    for key in [K::Enter, K::End, K::Enter] {
        press(&mut app, key, M::NONE).await;
    }
    assert!(app.profiles.is_some() && app.preferences.is_none());
    let _ = screen(&mut app, 27, 8);
    type_str(&mut app, "mmanual").await;
    press(&mut app, K::Enter, M::NONE).await;
    type_str(&mut app, "y").await;
    assert_eq!(app.settings.model.as_deref(), Some("manual"));
    assert_eq!(app.session.provider().model(), "manual");
    type_str(&mut app, "x").await;
    assert!(screen(&mut app, 110, 26).contains("Switch to another profile"));
    press(&mut app, K::Esc, M::NONE).await;
    assert!(app.session.history().await.is_empty());
}

#[tokio::test]
async fn models_probe_is_opt_in_and_escape_drops_an_unpolled_request() {
    use super::profiles::Mode;
    let dir = tempfile::tempdir().unwrap();
    let mut app = settings_app(dir.path());
    let initial = std::fs::read(&app.config_path).unwrap();
    app.input.set("/models");
    press(&mut app, K::Enter, M::NONE).await;
    for action in ["r", "t"] {
        type_str(&mut app, action).await;
        assert!(matches!(
            app.profiles.as_ref().unwrap().mode,
            Mode::Consent(_)
        ));
        app.handle_paste("y".into());
        press(&mut app, K::Char('y'), M::CONTROL).await;
        assert!(matches!(
            app.profiles.as_ref().unwrap().mode,
            Mode::Consent(_)
        ));
        type_str(&mut app, "y").await;
        assert!(matches!(app.profiles.as_ref().unwrap().mode, Mode::Waiting));
        press(&mut app, K::Esc, M::NONE).await;
        assert!(matches!(app.profiles.as_ref().unwrap().mode, Mode::Browse));
        assert_eq!(std::fs::read(&app.config_path).unwrap(), initial);
        assert!(app.session.history().await.is_empty());
    }
    type_str(&mut app, "t").await;
    std::fs::write(
        &app.config_path,
        r#"{"vendor":"glm","api_key":"another","model":"outside"}"#,
    )
    .unwrap();
    type_str(&mut app, "y").await;
    assert!(matches!(app.profiles.as_ref().unwrap().mode, Mode::Browse));
    assert!(screen(&mut app, 110, 26).contains("Settings changed"));
}

async fn load_test_images(app: &mut App) {
    let loaded = tokio::time::timeout(Duration::from_secs(5), app.images.receive())
        .await
        .unwrap();
    app.show_images(loaded);
}

#[tokio::test]
async fn image_mentions_are_snapshots_with_separate_review_and_task_model() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = settings_app(dir.path());
    let png = image::RgbImage::from_pixel(32, 20, image::Rgb([128, 190, 255]));
    png.save(dir.path().join("a b.png")).unwrap();
    png.save(dir.path().join("other.png")).unwrap();
    app.input.set(r#"compare @"a b.png" @other.png"#);
    press(&mut app, K::Enter, M::NONE).await;
    load_test_images(&mut app).await;
    let page = screen(&mut app, 104, 26);
    assert!(
        page.contains("Review before sending") && page.contains("a b.png") && page.contains("▀"),
        "{page}"
    );
    assert!(app.images.batch.items().len() == 2 && app.input.text() == "compare");
    assert!(!app.agent_running && !app.history.contains("compare"));
    press(&mut app, K::Right, M::NONE).await;
    type_str(&mut app, "d").await;
    assert_eq!(app.images.batch.items().len(), 1);
    app.handle_paste("y".into());
    press(&mut app, K::Char('y'), M::CONTROL).await;
    press(&mut app, K::Enter, M::NONE).await;
    assert!(!app.agent_running);
    type_str(&mut app, "y").await;
    assert!(screen(&mut app, 96, 22).contains("Set vision_model"));
    type_str(&mut app, "mvision-test").await;
    press(&mut app, K::Enter, M::NONE).await;
    assert_eq!(app.image_model().as_deref(), Some("vision-test"));
    let _ = screen(&mut app, 24, 6);
    press(&mut app, K::Esc, M::NONE).await;
    assert_eq!(app.input.text(), "compare");
    assert!(app.images.panel.is_none());
    press(&mut app, K::F(4), M::NONE).await;
    type_str(&mut app, "x").await;
    assert!(app.images.batch.is_empty() && app.image_model().is_none());
    assert!(app.session.history().await.is_empty());
}

#[tokio::test]
async fn image_controls_block_steering_and_session_changes_and_keep_failed_batches_atomic() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = settings_app(dir.path());
    image::RgbImage::new(2, 2)
        .save(dir.path().join("ok.png"))
        .unwrap();
    app.input.set("/image add ok.png");
    press(&mut app, K::Enter, M::NONE).await;
    load_test_images(&mut app).await;
    press(&mut app, K::Esc, M::NONE).await;
    assert!(!app.history.contains("/image add ok.png"));
    app.input.set("ask @ok.png @missing.png");
    press(&mut app, K::Enter, M::NONE).await;
    load_test_images(&mut app).await;
    assert_eq!(app.images.batch.items().len(), 1);
    assert!(app.input.text().contains("missing.png"));
    let id = app.session_id.clone();
    app.input.set("/new");
    press(&mut app, K::Enter, M::NONE).await;
    assert_eq!(app.session_id, id);
    press(&mut app, K::Char('o'), M::CONTROL).await;
    assert!(app.picker.is_none());
    app.input.set("/image clear");
    press(&mut app, K::Enter, M::NONE).await;
    assert!(app.images.batch.is_empty());
    app.agent_running = true;
    app.input.set("steer @ok.png");
    press(&mut app, K::Enter, M::NONE).await;
    assert!(app.control.steering.drain().is_empty());
    assert!(app.images.panel.is_none());
}

#[tokio::test]
async fn image_capture_shortcuts_are_explicit_and_cancellable_before_polling() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = settings_app(dir.path());
    app.input.set("keep draft");
    for shortcut in ['g', 'v'] {
        press(&mut app, K::Char(shortcut), M::CONTROL).await;
        assert!(app.images.panel.as_ref().unwrap().busy);
        press(&mut app, K::Esc, M::NONE).await;
        assert!(app.images.panel.is_none() && app.images.batch.is_empty());
        assert_eq!(app.input.text(), "keep draft");
    }
}

#[tokio::test]
async fn routing_is_local_completable_and_blocked_while_running() {
    use baiji_app::routing::Purpose;
    let dir = tempfile::tempdir().unwrap();
    let mut app = settings_app(dir.path());
    app.awaiting_plan = true;
    app.input.set("/route arch");
    assert!(app.complete_argument());
    assert_eq!(app.input.text().trim(), "/route architecture");
    press(&mut app, K::Enter, M::NONE).await;
    assert_eq!(app.session.route_purpose(false), Purpose::Architecture);
    assert_eq!(app.session.route_purpose(true), Purpose::Vision);
    assert!(app.awaiting_plan && !app.history.contains("/route architecture"));
    assert!(app.session.history().await.is_empty());
    app.agent_running = true;
    app.input.set("/route chat");
    press(&mut app, K::Enter, M::NONE).await;
    assert_eq!(app.session.route_purpose(false), Purpose::Architecture);
    app.agent_running = false;
    app.input.set("/route auto");
    press(&mut app, K::Enter, M::NONE).await;
    assert_eq!(app.session.route_purpose(false), Purpose::Coding);
    app.session.set_plan_mode(true);
    assert_eq!(app.session.route_purpose(false), Purpose::Architecture);
    app.input.set("/route secret-marker");
    press(&mut app, K::Enter, M::NONE).await;
    assert!(!screen(&mut app, 112, 26).contains("secret-marker"));
}

#[tokio::test]
async fn routing_settings_validate_global_rules_and_default_to_no_cross_profile() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = settings_app(dir.path());
    let old = std::fs::read(&app.config_path).unwrap();
    app.input.set("/settings project routing.routes");
    for code in [K::Enter, K::Enter] {
        press(&mut app, code, M::NONE).await;
    }
    assert!(screen(&mut app, 108, 26).contains("Global only"));
    for code in [K::Tab, K::Enter] {
        press(&mut app, code, M::NONE).await;
    }
    press(&mut app, K::Char('u'), M::CONTROL).await;
    app.handle_paste(r#"{"coding":{"primary":{"profile":"parked"}}}"#.into());
    press(&mut app, K::Enter, M::NONE).await;
    assert_eq!(std::fs::read(&app.config_path).unwrap(), old);
    press(&mut app, K::Char('u'), M::CONTROL).await;
    app.handle_paste(
        r#"{"coding":{"primary":{"model":"engine"},"fallbacks":[{"model":"spare"}]}}"#.into(),
    );
    press(&mut app, K::Enter, M::NONE).await;
    let view = screen(&mut app, 110, 26);
    assert!(
        view.contains("y save") && view.contains("Applies on restart"),
        "{view}"
    );
    type_str(&mut app, "y").await;
    let value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&app.config_path).unwrap()).unwrap();
    assert_eq!(
        value["routing"]["routes"]["coding"]["primary"]["model"],
        "engine"
    );
    assert_eq!(value["api_key"], "initial-secret");
    assert!(!dir.path().join(".baiji").exists());
    assert!(app.session.routing_status().is_none());
}

fn memory_app(dir: &std::path::Path) -> App {
    let mut app = test_app(dir);
    let runtime = Arc::new(baiji_agent::AgentRuntime::new(Arc::new(Probe::default())));
    let mut harness = AgentHarness::new(runtime, dir.join("sessions")).unwrap();
    harness.set_workdir(dir);
    harness.set_memory(
        Arc::new(baiji_harness::MemoryStore::open(dir.join("mem"))),
        baiji_harness::project_key(dir),
    );
    app.session = harness.into();
    app.workdir = dir.into();
    app
}

async fn memory_cmd(app: &mut App, text: &str) {
    app.input.set(text);
    press(app, K::Enter, M::NONE).await;
    assert!(app.input.text().is_empty());
    assert!(!app.history.contains(text));
}

#[tokio::test]
async fn memory_editor_keeps_private_text_out_of_chat_and_requires_plain_confirmation() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = memory_app(dir.path());
    app.awaiting_plan = true;
    memory_cmd(&mut app, "/memory add decision").await;
    app.handle_paste("使用本地构建 secret-marker".into());
    for key in [K::Char('l'), K::Char('p')] {
        press(&mut app, key, M::CONTROL).await;
    }
    press(&mut app, K::Enter, M::NONE).await;
    type_str(&mut app, "-2").await;
    press(&mut app, K::Enter, M::NONE).await;
    assert!(screen(&mut app, 104, 24).contains("future RFC 3339"));
    press(&mut app, K::Char('u'), M::CONTROL).await;
    type_str(&mut app, "30").await;
    press(&mut app, K::Enter, M::NONE).await;
    let screen_text = screen(&mut app, 110, 28);
    assert!(
        screen_text.contains("y confirm all")
            && screen_text.contains("Local only")
            && screen_text.contains("Pinned"),
        "{screen_text}"
    );
    app.handle_paste("y".into());
    press(&mut app, K::Enter, M::NONE).await;
    press(&mut app, K::Char('y'), M::CONTROL).await;
    assert!(app.session.memory_book().unwrap().entries().is_empty());
    type_str(&mut app, "y").await;
    let book = app.session.memory_book().unwrap();
    let item = &book.entries()[0];
    assert!(item.pinned && item.local_only && item.valid_until.is_some());
    assert_eq!(item.kind, baiji_harness::MemoryKind::Decision);
    press(&mut app, K::Esc, M::NONE).await;
    assert!(app.awaiting_plan && app.session.history().await.is_empty());
    assert!(!screen(&mut app, 110, 24).contains("secret-marker"));
    app.input.set("/memory edit ");
    assert!(app.complete_argument());
    assert!(app.input.text().contains(item.short_id()));
    press(&mut app, K::Enter, M::NONE).await;
    press(&mut app, K::Char('u'), M::CONTROL).await;
    type_str(&mut app, "updated").await;
    press(&mut app, K::Tab, M::NONE).await;
    for key in [K::Enter, K::Enter, K::Char('y')] {
        press(&mut app, key, M::NONE).await;
    }
    let changed = app.session.memory_book().unwrap();
    let current = changed.entry(&item.id).unwrap();
    assert_eq!(current.fact, "updated");
    assert_eq!(current.kind, baiji_harness::MemoryKind::Preference);
    assert_eq!(current.valid_until, item.valid_until);
    assert!(current.local_only && current.pinned);
    app.strings = crate::i18n::Strings::zh();
    assert!(screen(&mut app, 90, 20).contains("项目记忆"));
    let _ = screen(&mut app, 24, 6);
    type_str(&mut app, "dn").await;
    assert_eq!(app.session.memory_book().unwrap().entries().len(), 1);
    type_str(&mut app, "dy").await;
    assert!(app.session.memory_book().unwrap().entries().is_empty());
}

#[tokio::test]
async fn memory_search_reload_and_import_conflict_preserve_reviewed_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = memory_app(dir.path());
    memory_cmd(&mut app, "/memory add fact original").await;
    for key in [K::Enter, K::Enter, K::Char('y')] {
        press(&mut app, key, M::NONE).await;
    }
    let id = app.session.memory_book().unwrap().entries()[0].id.clone();
    type_str(&mut app, "/ORIGINAL").await;
    press(&mut app, K::Enter, M::NONE).await;
    assert_eq!(app.memory_panel.as_ref().unwrap().hits.len(), 1);
    type_str(&mut app, "p").await;
    let store = baiji_harness::MemoryStore::open(dir.path().join("mem"));
    store
        .add(
            &baiji_harness::project_key(dir.path()),
            "concurrent",
            baiji_harness::MemoryKind::Fact,
            None,
            "agent",
        )
        .unwrap();
    type_str(&mut app, "y").await;
    assert!(screen(&mut app, 100, 25).contains("Reload with F5"));
    press(&mut app, K::F(5), M::NONE).await;
    assert_eq!(app.memory_panel.as_ref().unwrap().book.entries().len(), 2);
    for _ in 0..2 {
        press(&mut app, K::Esc, M::NONE).await;
    }
    let file = dir.path().join("import data.json");
    std::fs::write(
        &file,
        serde_json::json!([{"id":id,"fact":"replacement","kind":"decision"}]).to_string(),
    )
    .unwrap();
    memory_cmd(&mut app, "/memory import import data.json").await;
    assert!(screen(&mut app, 110, 26).contains("Conflict"));
    type_str(&mut app, "y").await;
    assert!(screen(&mut app, 110, 26).contains("Resolve each conflict"));
    std::fs::write(file, "not the reviewed data").unwrap();
    type_str(&mut app, "uy").await;
    assert_eq!(
        app.session.memory_book().unwrap().entry(&id).unwrap().fact,
        "replacement"
    );
    assert!(app.session.history().await.is_empty());
}

#[tokio::test]
async fn memory_export_rejects_existing_paths_links_and_plan_mode() {
    use baiji_app::memory::{Error, Operation};
    let dir = tempfile::tempdir().unwrap();
    let mut app = memory_app(dir.path());
    let base = dir.path();
    memory_cmd(&mut app, "/memory add decision test").await;
    for key in [K::Enter, K::Enter, K::Char('y'), K::Esc] {
        press(&mut app, key, M::NONE).await;
    }
    let book = app.session.memory_book().unwrap();
    for path in [
        "../notes.json",
        ".env.json",
        ".git/notes.json",
        "/outside.json",
        "tmp/data.json",
        "notes.txt",
    ] {
        assert_eq!(
            app.session
                .memory_transfer(&book, Operation::Export, path)
                .err(),
            Some(Error::Path),
            "{path}"
        );
    }
    #[cfg(unix)]
    {
        let child = base.join("child");
        std::fs::create_dir(&child).unwrap();
        std::os::unix::fs::symlink(&child, base.join("alias")).unwrap();
        assert_eq!(
            app.session
                .memory_transfer(&book, Operation::Export, "alias/m.json")
                .err(),
            Some(Error::Path)
        );
    }
    app.session.set_plan_mode(true);
    assert_eq!(
        app.session
            .memory_transfer(&book, Operation::Export, "data.json")
            .err(),
        Some(Error::Plan)
    );
    app.session.set_plan_mode(false);
    memory_cmd(&mut app, "/memory export data.json").await;
    assert!(!base.join("data.json").exists());
    std::fs::write(base.join("data.json"), "keep").unwrap();
    type_str(&mut app, "y").await;
    assert!(screen(&mut app, 96, 20).contains("already exists"));
    assert_eq!(
        std::fs::read_to_string(base.join("data.json")).unwrap(),
        "keep"
    );
    press(&mut app, K::Esc, M::NONE).await;
    app.agent_running = true;
    memory_cmd(&mut app, "/memory search @missing").await;
    assert!(app.memory_panel.is_none() && app.reference_panel.is_none());
}

async fn finish_index(app: &mut App) {
    tokio::time::timeout(
        Duration::from_secs(8),
        super::knowledge::Panel::receive(&mut app.knowledge),
    )
    .await
    .unwrap();
    assert!(!app.knowledge.as_ref().unwrap().loading());
}

#[tokio::test]
async fn index_local_navigation_selects_lines_and_uses_existing_review() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("work");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(
        root.join("checkout.ts"),
        "import { debit } from './lib';\nexport function payOrder(){debit();}\n",
    )
    .unwrap();
    std::fs::write(root.join("lib.ts"), "export function debit(){return 700;}").unwrap();
    let mut app = settings_app(temp.path());
    app.workdir = root;
    app.awaiting_plan = true;
    app.input.set("/index build");
    press(&mut app, K::Enter, M::NONE).await;
    finish_index(&mut app).await;
    let view = screen(&mut app, 106, 26);
    assert!(
        view.contains("Code index") && view.contains("2 files"),
        "{view}"
    );
    assert!(app.awaiting_plan && !app.history.contains("/index build"));
    type_str(&mut app, "/payOrder").await;
    press(&mut app, K::Enter, M::NONE).await;
    finish_index(&mut app).await;
    type_str(&mut app, "f").await;
    finish_index(&mut app).await;
    let page = screen(&mut app, 107, 22);
    assert!(
        page.contains("debit") && page.contains("payOrder"),
        "{page}"
    );
    let _ = screen(&mut app, 24, 6);
    press(&mut app, K::Enter, M::NONE).await;
    assert!(app.knowledge.is_none());
    assert!(app.input.text().contains("@checkout.ts#L2-2"));
    assert!(!app.agent_running && app.session.history().await.is_empty());
    app.input.set("fix payOrder");
    press(&mut app, K::F(6), M::NONE).await;
    finish_index(&mut app).await;
    assert_eq!(app.knowledge.as_ref().unwrap().marked.len(), 2);
    press(&mut app, K::Down, M::NONE).await;
    type_str(&mut app, " ").await;
    press(&mut app, K::Enter, M::NONE).await;
    finish_references(&mut app).await;
    let Some(references::Panel::Review { text, refs, .. }) = app.reference_panel.as_ref() else {
        panic!("no review")
    };
    assert_eq!(text, "fix payOrder");
    assert_eq!(refs.items().len(), 1);
    assert_eq!(refs.items()[0].path, "checkout.ts");
    assert!(refs.context().contains("payOrder") && !refs.context().contains("700"));
    press(&mut app, K::Esc, M::NONE).await;
    assert_eq!(app.input.text(), "fix payOrder");
    assert!(!app.history.contains("fix payOrder"));
    assert!(app.session.history().await.is_empty());
}

#[tokio::test]
async fn index_rejects_busy_tasks_respects_exclusions_and_preserves_cancelled_drafts() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = settings_app(dir.path());
    std::fs::write(dir.path().join("lib.rs"), "pub fn invoke(){}").unwrap();
    app.input.set("/index rel");
    assert!(app.complete_argument());
    assert_eq!(app.input.text().trim(), "/index related");
    app.input.set("fix invoke");
    press(&mut app, K::F(6), M::NONE).await;
    press(&mut app, K::Esc, M::NONE).await;
    assert_eq!(app.input.text(), "fix invoke");
    assert!(app.knowledge.is_none());
    app.selection
        .update(dir.path(), "exclude", "@lib.rs")
        .unwrap();
    press(&mut app, K::F(6), M::NONE).await;
    finish_index(&mut app).await;
    assert!(app.knowledge.as_ref().unwrap().current().is_none());
    press(&mut app, K::Esc, M::NONE).await;
    app.agent_running = true;
    app.input.set("/index search @missing");
    press(&mut app, K::Enter, M::NONE).await;
    assert!(app.knowledge.is_none() && app.reference_panel.is_none());
    assert!(app.control.steering.drain().is_empty());
    assert!(app.session.history().await.is_empty());
}
