//! 斜杠命令分发：App::handle_slash 巨型 match（从 mod.rs 拆出）。
//! 静态命令与外部 agent 动态命令。

use super::wizard::{ConfigWizard, WizardStep};
use super::{App, ChatLine, UiEvent};
use tokio::sync::mpsc;

impl App {
    pub(super) fn route_command(&mut self, args: &str) {
        self.input.clear();
        let lang = self.strings.lang;
        if !args.is_empty() {
            if self.agent_running || self.lifecycle.pending.is_some() || self.verification.running {
                self.lines
                    .push(ChatLine::System(self.strings.cmd_blocked_running.into()));
                return;
            }
            let selection = if args == "auto" {
                None
            } else if let Some(task) = baiji_app::routing::Purpose::parse_task(args) {
                Some(task)
            } else {
                self.lines.push(ChatLine::System(lang.route_usage().into()));
                return;
            };
            if self.session.set_route(selection).is_err() {
                return;
            }
        }
        let text = lang.routes(&self.session, &self.settings);
        self.lines.push(ChatLine::System(text));
        self.jump_to_bottom();
    }

    pub(super) fn task_error(&mut self, error: anyhow::Error) {
        self.lines.push(ChatLine::System(crate::i18n::fill(
            self.strings.lang.task_error(),
            &[&crate::markdown::sanitize(&error.to_string())],
        )));
    }

    pub(super) fn show_task_progress(&mut self) {
        if let Some(task) = self.session.task_progress() {
            self.lines
                .push(ChatLine::System(self.strings.lang.task_summary(&task)));
        }
    }
    #[cfg(test)]
    pub(crate) async fn handle_slash(
        &mut self,
        cmd: &str,
        args: &str,
        ui_tx: &mpsc::Sender<UiEvent>,
    ) -> bool {
        self.dispatch_slash(cmd, args, ui_tx, None).await
    }

    pub(super) async fn dispatch_slash(
        &mut self,
        cmd: &str,
        args: &str,
        ui_tx: &mpsc::Sender<UiEvent>,
        references: Option<baiji_app::references::References>,
    ) -> bool {
        if super::lifecycle::local(cmd)
            || (cmd == "goal"
                && (args.starts_with("edit ")
                    || (self.agent_running
                        && !args.is_empty()
                        && !matches!(args.to_ascii_lowercase().as_str(), "off" | "done"))))
        {
            self.lifecycle_command(cmd, args);
            return false;
        }
        // 运行中不能在事件循环里排队等待会话写锁，否则审批和 Esc 都收不到。
        if self.agent_running && matches!(cmd, "goal" | "experts" | "spec" | "continue") {
            self.lines.push(ChatLine::System(
                self.strings.cmd_blocked_running.to_string(),
            ));
            return false;
        }
        match cmd {
            "quit" => return true,
            _ if super::advice::local(cmd) => self.advice_command(cmd, args),
            _ if super::git::local(cmd) => self.git_command(cmd, args),
            "context" => self.open_context(args),
            "projects" => {
                self.input.clear();
                self.open_projects(args);
            }
            "skills" => self.open_skills(args),
            "lsp" => self.open_lsp(args),
            "index" => self.open_index(args),
            "memory" => self.open_memory(args),
            "route" => self.route_command(args),
            "models" => self.open_profiles(args),
            "settings" => self.open_settings(args),
            "permissions" => self.permissions_command(args),
            "continue" => {
                if !args.trim().is_empty() {
                    self.lines
                        .push(ChatLine::System(self.strings.lang.continue_usage().into()));
                } else if self.session.task_progress().is_some_and(|p| {
                    matches!(
                        p.status,
                        baiji_harness::TaskStatus::Paused | baiji_harness::TaskStatus::Interrupted
                    ) && p.blocker == Some(baiji_harness::TaskBlock::Verification)
                }) {
                    self.verify_command("", ui_tx);
                } else {
                    match self.session.continue_task().await {
                        Ok(prompt) => {
                            self.lines.push(ChatLine::user("/continue"));
                            self.auto_turns = 0;
                            self.spawn_run(prompt.into(), ui_tx.clone());
                        }
                        Err(e) => self.task_error(e),
                    }
                }
            }
            "help" => self.open_help(args),
            "fork" => {
                if self.agent_running {
                    self.lines.push(ChatLine::System(
                        self.strings.cmd_blocked_running.to_string(),
                    ));
                } else {
                    match args.trim() {
                        "" => self.fork_session(0).await,
                        n => match n.parse::<usize>() {
                            Ok(turns) => self.fork_session(turns).await,
                            Err(_) => self
                                .lines
                                .push(ChatLine::System(self.strings.cmd_fork_usage.to_string())),
                        },
                    }
                }
            }
            "status" => {
                let s = &self.settings;
                let workflow = {
                    let w = self
                        .session
                        .info()
                        .map(|info| info.workflow)
                        .unwrap_or_default();
                    if w.is_empty() {
                        String::new()
                    } else {
                        format!("\nworkflow: {w}")
                    }
                };
                let external = if self.external_commands.is_empty() {
                    String::new()
                } else {
                    format!(
                        "\nexternal agents: {}",
                        self.external_commands
                            .iter()
                            .map(|name| format!("/{name}"))
                            .collect::<Vec<_>>()
                            .join(" ")
                    )
                };
                self.lines.push(ChatLine::System(format!(
                    "vendor: {} · endpoint: {} · model: {} · thinking: {} · session: {}\nplan mode: {} · {}{workflow}{external}",
                    s.vendor,
                    s.endpoint.as_deref().unwrap_or("api"),
                    s.model.as_deref().unwrap_or("auto"),
                    s.thinking.map(|l| l.effort()).unwrap_or("off"),
                    self.session_id,
                    if self.plan_mode { self.strings.plan_on_label } else { self.strings.plan_off_label },
                    self.session.startup_settings_summary(self.auto).as_deref().unwrap_or(&self.settings_summary)
                )));
            }
            "config" => {
                if self.agent_running {
                    self.lines.push(ChatLine::System(
                        self.strings.cmd_blocked_config.to_string(),
                    ));
                    return false;
                }
                let s = &self.settings;
                self.wizard = Some(ConfigWizard::new(&s.vendor, s.endpoint.as_deref()));
            }
            "model" => {
                if self.agent_running {
                    self.lines.push(ChatLine::System(
                        self.strings.cmd_blocked_config.to_string(),
                    ));
                    return false;
                }
                if args.is_empty() {
                    // 直接进入模型选择（沿用当前厂商与 Key）
                    let s = &self.settings;
                    let mut wizard = ConfigWizard::new(&s.vendor, s.endpoint.as_deref());
                    wizard.step = WizardStep::Model;
                    self.wizard = Some(wizard);
                    self.start_model_discovery();
                } else {
                    let mut wizard =
                        ConfigWizard::new(&self.settings.vendor, self.settings.endpoint.as_deref());
                    wizard.step = WizardStep::ModelManual;
                    wizard.model = Some(args.to_string());
                    self.wizard = Some(wizard);
                    self.apply_wizard().await;
                }
            }
            "verify" => self.verify_command(args, ui_tx),
            cmd if super::changes::is_command(cmd) => self.review_changes(cmd, args),
            "resume" => self.open_picker(args.trim()),
            "new" => {
                if self.agent_running {
                    self.lines.push(ChatLine::System(
                        self.strings.cmd_blocked_running.to_string(),
                    ));
                } else {
                    let result = self.session.new_session().await;
                    match result {
                        Ok(id) => {
                            self.session_id = id.clone();
                            self.rebuild_lines(&[]);
                            self.reset_session_state();
                            self.lines.push(ChatLine::System(crate::i18n::fill(
                                self.strings.cmd_new_done_tpl,
                                &[&id],
                            )));
                        }
                        Err(e) => {
                            self.lines.push(ChatLine::System(crate::i18n::fill(
                                self.strings.cmd_new_fail_tpl,
                                &[&e],
                            )));
                        }
                    }
                }
            }
            "session" => match self.session.info() {
                Some(info) => {
                    let baiji_harness::SessionMeta {
                        id,
                        parent_id: parent,
                        created_at: created,
                        title,
                        project,
                    } = info.meta;
                    let msgs = info.message_count;
                    let todos = info.todo_count;
                    self.lines.push(ChatLine::System(crate::i18n::fill(
                        self.strings.cmd_session_info_tpl,
                        &[
                            &id,
                            &created,
                            &title.unwrap_or_else(|| "-".into()),
                            &project.unwrap_or_else(|| "-".into()),
                            &parent.unwrap_or_else(|| "-".into()),
                            &msgs.to_string(),
                            &todos.to_string(),
                        ],
                    )));
                    self.show_task_progress();
                }
                None => self
                    .lines
                    .push(ChatLine::System(self.strings.cmd_busy.to_string())),
            },
            "compact" => {
                if self.agent_running {
                    self.lines.push(ChatLine::System(
                        self.strings.cmd_blocked_running.to_string(),
                    ));
                } else {
                    let (stubbed, summary, messages) = match self.session.compact().await {
                        Ok(result) => result,
                        Err(error) => {
                            self.lines.push(ChatLine::System(crate::i18n::fill(
                                self.strings.cmd_compact_fail_tpl,
                                &[&error],
                            )));
                            return false;
                        }
                    };
                    self.rebuild_lines(&messages);
                    match summary {
                        Some(s) => {
                            let chars = s.chars().count().to_string();
                            let stubbed = stubbed.to_string();
                            self.lines.push(ChatLine::System(crate::i18n::fill(
                                self.strings.cmd_compact_done_tpl,
                                &[&chars, &stubbed],
                            )))
                        }
                        None if stubbed > 0 => {
                            let stubbed = stubbed.to_string();
                            self.lines.push(ChatLine::System(crate::i18n::fill(
                                self.strings.cmd_compact_stubbed_tpl,
                                &[&stubbed],
                            )))
                        }
                        None => self.lines.push(ChatLine::System(
                            self.strings.cmd_compact_nothing.to_string(),
                        )),
                    }
                }
            }
            "todos" => {
                let items = self.todo_items();
                if items.is_empty() {
                    self.lines
                        .push(ChatLine::System(self.strings.cmd_todos_empty.to_string()));
                } else {
                    let rows: Vec<String> = items
                        .iter()
                        .map(|t| format!("{} {}", t.status.marker(), t.content))
                        .collect();
                    self.lines.push(ChatLine::System(crate::i18n::fill(
                        self.strings.cmd_todos_tpl,
                        &[&rows.join("\n")],
                    )));
                }
            }
            "chat" | "copy" | "prompts" | "keys" => {
                self.input.clear();
                self.open_reader(cmd, args);
            }
            "ui" => {
                let target = if args.is_empty() {
                    "ui".to_owned()
                } else {
                    format!("ui.{args}")
                };
                self.open_settings(&target);
            }
            "usage" => {
                self.input.clear();
                self.open_usage(args);
            }
            "tasks" => match self.jobs.as_ref() {
                None => self.lines.push(ChatLine::System(
                    self.strings.cmd_tasks_disabled.to_string(),
                )),
                Some(registry) => {
                    let snapshot = registry.snapshot();
                    if snapshot.is_empty() {
                        self.lines
                            .push(ChatLine::System(self.strings.cmd_tasks_empty.to_string()));
                    } else {
                        let rows: Vec<String> = snapshot
                            .iter()
                            .map(|(id, command, log, state)| {
                                format!(" #{id} [{}] {command}（{log}）", state.label())
                            })
                            .collect();
                        self.lines.push(ChatLine::System(crate::i18n::fill(
                            self.strings.cmd_tasks_tpl,
                            &[&rows.join("\n")],
                        )));
                    }
                }
            },
            "kill" => {
                let Some(registry) = self.jobs.as_ref() else {
                    self.lines.push(ChatLine::System(
                        self.strings.cmd_tasks_disabled.to_string(),
                    ));
                    return false;
                };
                match args.trim().parse::<u32>() {
                    Ok(id) => {
                        let id_s = id.to_string();
                        if registry.stop(id) {
                            self.lines.push(ChatLine::System(crate::i18n::fill(
                                self.strings.cmd_kill_done_tpl,
                                &[&id_s],
                            )));
                        } else {
                            self.lines.push(ChatLine::System(crate::i18n::fill(
                                self.strings.cmd_kill_missing_tpl,
                                &[&id_s],
                            )));
                        }
                    }
                    Err(_) => self
                        .lines
                        .push(ChatLine::System(self.strings.cmd_kill_usage.to_string())),
                }
            }
            // 思考级别：/thinking <minimal|low|medium|high|off>，热生效（下一次请求）
            // 并落盘；不带参数显示当前级别
            "thinking" => {
                let arg = args.trim().to_ascii_lowercase();
                if arg.is_empty() {
                    let current = self
                        .settings
                        .thinking
                        .map(|l| l.effort().to_string())
                        .unwrap_or_else(|| "off".to_string());
                    self.lines.push(ChatLine::System(crate::i18n::fill(
                        self.strings.cmd_thinking_status_tpl,
                        &[&current],
                    )));
                } else {
                    let level = if arg == "off" || arg == "none" {
                        None
                    } else {
                        match baiji_ai::ThinkingLevel::parse(&arg) {
                            Some(level) => Some(level),
                            None => {
                                self.lines.push(ChatLine::System(
                                    self.strings.cmd_thinking_usage.to_string(),
                                ));
                                return false;
                            }
                        }
                    };
                    if let Err(e) = self.session.update_thinking(&self.config_path, level) {
                        self.lines.push(ChatLine::System(crate::i18n::fill(
                            self.strings.cmd_config_save_fail_tpl,
                            &[&self.settings_error(&e)],
                        )));
                    } else {
                        let shown = level
                            .map(|l| l.effort().to_string())
                            .unwrap_or_else(|| "off".to_string());
                        self.settings.thinking = level;
                        self.lines.push(ChatLine::System(crate::i18n::fill(
                            self.strings.cmd_thinking_set_tpl,
                            &[&shown],
                        )));
                    }
                }
            }
            // 计划模式：/plan 开关（热切换，运行中亦可）；/plan <目标> = 开启并开始规划。
            // 开关真值在 runtime（工具门控 + 系统提示段随之生效），此处镜像仅驱动渲染
            "plan" => {
                let arg = args.trim();
                match arg.to_ascii_lowercase().as_str() {
                    "" => self.set_plan_mode(!self.plan_mode).await,
                    "on" => self.set_plan_mode(true).await,
                    "off" => self.set_plan_mode(false).await,
                    "approve" => self.approve_plan(ui_tx.clone()).await,
                    _ => {
                        let goal = arg;
                        if !self.plan_mode {
                            self.set_plan_mode(true).await;
                        }
                        if self.agent_running {
                            // 运行中：目标作为 steering 注入当前 run
                            // （写工具立即被计划模式门控拒绝，本轮即可转入规划）
                            self.control.steering.push(goal);
                            self.lines.push(ChatLine::System(crate::i18n::fill(
                                self.strings.plan_steering_tpl,
                                &[&goal],
                            )));
                        } else {
                            self.lines.push(ChatLine::user(goal));
                            self.auto_turns = 0;
                            self.spawn_referenced(goal.to_string(), ui_tx.clone(), references);
                        }
                    }
                }
            }
            "subagents" => {
                self.input.clear();
                self.open_subagents(args);
            }
            // spec 驱动：<描述> 起草 → approve（任务种子进 todo 并开跑）→ done
            "spec" => {
                let arg = args.trim();
                match arg.to_ascii_lowercase().as_str() {
                    "" => self
                        .lines
                        .push(ChatLine::System(self.strings.cmd_spec_usage.to_string())),
                    "check" => match self.session.review_spec().await {
                        Ok(report) => {
                            self.lines
                                .push(ChatLine::System(self.strings.lang.design_report(
                                    &report,
                                    self.session.verification().has_spec_runner(),
                                )))
                        }
                        Err(e) => {
                            if let Some(questions) =
                                e.downcast_ref::<baiji_harness::design::PendingQuestions>()
                            {
                                self.lines.push(ChatLine::System(
                                    self.strings.lang.design_questions(&questions.0),
                                ));
                            } else {
                                self.task_error(e);
                            }
                        }
                    },
                    s if s.starts_with("answer ") => {
                        let answer = arg.split_once(' ').unwrap().1;
                        match self.session.clarify_spec(answer).await {
                            Ok(input) => {
                                self.auto_turns = 0;
                                self.spawn_referenced(input, ui_tx.clone(), references);
                            }
                            Err(e) => self.task_error(e),
                        }
                    }
                    "answer" | "design" | "stages" => self
                        .lines
                        .push(ChatLine::System(self.strings.cmd_spec_usage.into())),
                    "approve" if self.plan_mode => self
                        .lines
                        .push(ChatLine::System(self.strings.cmd_spec_read_only.into())),
                    "approve" => match self.session.approve_spec_status().await {
                        Ok(baiji_harness::SpecApproval::Approved(slug)) => {
                            self.lines.push(ChatLine::System(crate::i18n::fill(
                                self.strings.cmd_spec_approved_tpl,
                                &[&slug],
                            )));
                            self.auto_turns = 0;
                            self.spawn_run(
                                "Implement the active spec following its task list.".to_string(),
                                ui_tx.clone(),
                            );
                        }
                        Ok(baiji_harness::SpecApproval::NoTasks) => self
                            .lines
                            .push(ChatLine::System(self.strings.cmd_spec_no_tasks.into())),
                        Ok(baiji_harness::SpecApproval::AlreadyComplete) => self
                            .lines
                            .push(ChatLine::System(self.strings.cmd_spec_complete.into())),
                        Ok(baiji_harness::SpecApproval::NoDraft) => self
                            .lines
                            .push(ChatLine::System(self.strings.cmd_spec_none.into())),
                        Ok(baiji_harness::SpecApproval::AlreadyApproved) => self.lines.push(
                            ChatLine::System(self.strings.cmd_spec_already_approved.into()),
                        ),
                        Err(e) => self.lines.push(ChatLine::System(crate::i18n::fill(
                            self.strings.cmd_spec_approve_fail_tpl,
                            &[&e.to_string()],
                        ))),
                    },
                    "show" => match self.session.spec_content().await {
                        Some(content) => {
                            let head: String =
                                content.lines().take(60).collect::<Vec<_>>().join("\n");
                            self.lines.push(ChatLine::System(crate::i18n::fill(
                                self.strings.cmd_spec_show_tpl,
                                &[&head],
                            )));
                            if content.lines().nth(60).is_some() {
                                self.lines.push(ChatLine::System(
                                    self.strings.lang.spec_truncated().into(),
                                ));
                            }
                        }
                        None => self
                            .lines
                            .push(ChatLine::System(self.strings.cmd_spec_none.to_string())),
                    },
                    "list" => {
                        let list = self.session.list_specs().await;
                        self.lines.push(ChatLine::System(if list.is_empty() {
                            self.strings.cmd_spec_list_empty.to_string()
                        } else {
                            list.join(" · ")
                        }));
                    }
                    "done" | "off" => {
                        if let Err(e) = self.session.end_spec().await {
                            self.task_error(e);
                            return false;
                        }
                        self.lines
                            .push(ChatLine::System(self.strings.cmd_spec_cleared.to_string()));
                    }
                    _ if self.plan_mode => self
                        .lines
                        .push(ChatLine::System(self.strings.cmd_spec_read_only.into())),
                    _ => {
                        let stages = arg
                            .split_once(char::is_whitespace)
                            .filter(|(cmd, _)| cmd.eq_ignore_ascii_case("stages"))
                            .map(|(_, s)| s.trim());
                        let design = arg
                            .split_once(char::is_whitespace)
                            .filter(|(cmd, _)| cmd.eq_ignore_ascii_case("design"))
                            .map(|(_, rest)| rest.trim());
                        let description = stages.or(design).unwrap_or(arg);
                        let draft = if stages.is_some() {
                            self.session.draft_stages(description).await
                        } else if design.is_some() {
                            self.session.draft_design(description).await
                        } else {
                            self.session.draft_spec(description).await
                        };
                        match draft {
                            Ok(slug) => {
                                self.lines.push(ChatLine::user(format!("/spec {arg}")));
                                self.lines.push(ChatLine::System(crate::i18n::fill(
                                    self.strings.cmd_spec_drafting_tpl,
                                    &[&slug, &slug],
                                )));
                                self.auto_turns = 0;
                                self.spawn_referenced(
                                    format!("Draft the specification for: {description}"),
                                    ui_tx.clone(),
                                    references,
                                );
                            }
                            Err(e) => self.lines.push(ChatLine::System(crate::i18n::fill(
                                self.strings.cmd_spec_start_fail_tpl,
                                &[&e.to_string()],
                            ))),
                        }
                    }
                }
            }
            // goal 驱动：<目标> 自主推进（todo + 自动接力直到完成）
            "goal" => {
                let arg = args.trim();
                if arg.is_empty() {
                    let active = self.session.info().and_then(|info| info.goal);
                    match active {
                        Some(goal) => self.lines.push(ChatLine::System(crate::i18n::fill(
                            self.strings.cmd_goal_active_tpl,
                            &[&goal],
                        ))),
                        None => self
                            .lines
                            .push(ChatLine::System(self.strings.cmd_goal_usage.to_string())),
                    }
                } else if arg.eq_ignore_ascii_case("off") || arg.eq_ignore_ascii_case("done") {
                    if let Err(e) = self.session.set_goal(None).await {
                        self.task_error(e);
                        return false;
                    }
                    self.lines
                        .push(ChatLine::System(self.strings.cmd_goal_cleared.to_string()));
                } else {
                    if let Err(e) = self.session.set_goal(Some(arg)).await {
                        self.task_error(e);
                        return false;
                    }
                    self.lines.push(ChatLine::user(format!("/goal {arg}")));
                    self.auto_turns = 0;
                    self.spawn_referenced(
                        format!("Pursue this goal: {arg}"),
                        ui_tx.clone(),
                        references,
                    );
                }
            }
            // experts 编排：主代理作为 orchestrator 委派专家子代理
            "experts" => {
                let on = match args.trim().to_ascii_lowercase().as_str() {
                    "on" => true,
                    "off" => false,
                    _ => !self.session.info().is_some_and(|info| info.experts),
                };
                if let Err(e) = self.session.set_experts(on).await {
                    self.task_error(e);
                    return false;
                }
                self.lines.push(ChatLine::System(
                    if on {
                        self.strings.cmd_experts_on
                    } else {
                        self.strings.cmd_experts_off
                    }
                    .to_string(),
                ));
            }
            "btw" => self.start_btw(args),
            other => {
                // 外部 coding agent 动态命令：/codex <任务> /claude <任务> …
                if self.external_commands.iter().any(|name| name == other) {
                    let prompt = args.trim().to_string();
                    if self.agent_running {
                        self.lines
                            .push(ChatLine::System(self.strings.cmd_blocked_running.into()));
                    } else if prompt.is_empty() {
                        self.lines.push(ChatLine::System(crate::i18n::fill(
                            self.strings.cmd_external_usage_tpl,
                            &[&other, &other],
                        )));
                    } else {
                        self.lines
                            .push(ChatLine::user(format!("/{other} {prompt}")));
                        self.spawn_action(
                            baiji_app::SessionAction::ExternalAgent {
                                name: other.to_string(),
                                prompt,
                            },
                            ui_tx.clone(),
                        );
                    }
                    return false;
                }
                self.unknown_command(other);
            }
        }
        false
    }
}
