//! 配置向导：WizardStep / ConfigWizard 状态机与 App 的向导键处理、应用。

use super::{App, ChatLine, InputBuffer, UiEvent};
use crate::settings::{self, RuntimeSettings};
use crossterm::event::{KeyCode, KeyEvent};
use tokio::sync::mpsc;

/// 输入步骤的按键拦截：Enter/Esc 不进输入框（确认/返回语义）
pub(crate) fn wizard_input_step_intercept(code: KeyCode) -> bool {
    matches!(code, KeyCode::Enter | KeyCode::Esc)
}

// ===== /config 配置向导 =====

/// 向导步骤（选厂商 → 选端点 → 输 Key → 选模型 → 生效）
#[derive(Debug, Clone, PartialEq)]
pub enum WizardStep {
    Vendor,
    Endpoint,
    Key,
    Model,
    ModelManual,
}

impl WizardStep {
    pub(crate) fn is_list(&self) -> bool {
        matches!(self, Self::Vendor | Self::Endpoint | Self::Model)
    }

    pub(crate) fn is_input(&self) -> bool {
        matches!(self, Self::Key | Self::ModelManual)
    }
}

type ModelDiscovery = futures::future::BoxFuture<'static, Result<Vec<baiji_ai::ModelInfo>, String>>;

pub struct ConfigWizard {
    pub step: WizardStep,
    pub vendor: String,
    pub endpoint: Option<String>,
    /// 向导输入的 Key（空 = 沿用现有配置）
    pub api_key: String,
    pub model: Option<String>,
    pub models: Vec<baiji_ai::ModelInfo>,
    pub models_error: Option<String>,
    pub(super) input: InputBuffer,
    pub(super) discovery: Option<ModelDiscovery>,
    pub selected: usize,
}

impl ConfigWizard {
    pub(crate) fn new(vendor: &str, endpoint: Option<&str>) -> Self {
        Self {
            step: WizardStep::Vendor,
            vendor: vendor.to_string(),
            endpoint: endpoint.map(String::from),
            api_key: String::new(),
            model: None,
            models: Vec::new(),
            models_error: None,
            input: InputBuffer::new(),
            discovery: None,
            selected: 0,
        }
    }

    /// 由当前向导独占发现请求。事件循环切走时保留进度，关闭向导时直接取消。
    pub(super) async fn receive_models(active: &mut Option<Self>) {
        let Some(wizard) = active else {
            return std::future::pending().await;
        };
        let Some(request) = &mut wizard.discovery else {
            return std::future::pending().await;
        };
        let result = request.await;
        wizard.discovery = None;
        match result {
            Ok(models) => {
                wizard.models = models;
                wizard.selected = 0;
            }
            Err(error) => wizard.models_error = Some(error),
        }
    }

    pub(crate) fn move_up(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    pub(crate) fn move_down(&mut self, len: usize) {
        if self.selected + 1 < len {
            self.selected += 1;
        }
    }
}

pub(super) fn vendor_rows() -> Vec<String> {
    baiji_ai::all_vendors()
        .iter()
        .map(|v| {
            format!(
                "{}  ·  {}  ·  {}",
                v.id,
                v.display_name,
                if v.subscription() {
                    "codex login"
                } else {
                    v.api_key_env
                }
            )
        })
        .collect()
}

pub(super) fn endpoint_rows(
    vendor: &baiji_ai::VendorPreset,
    strings: &crate::Strings,
) -> Vec<String> {
    let mut rows = vec![crate::i18n::fill(
        strings.wizard_api_endpoint_tpl,
        &[&vendor.base_url],
    )];
    rows.extend(vendor.variants.iter().map(|v| {
        let note = match strings.lang {
            crate::Lang::Zh => v.note,
            crate::Lang::En => v.protocol.as_str(),
        };
        format!("{}  ·  {}  ·  {}", v.name, note, v.base_url)
    }));
    rows
}

pub(super) fn masked_input(input: &InputBuffer, width: usize) -> String {
    let (before, after) = input.text().split_at(input.cursor());
    let available = width.saturating_sub(1);
    let left = before.chars().count().min(available);
    let right = after.chars().count().min(available - left);
    format!("{}▏{}", "•".repeat(left), "•".repeat(right))
}

/// 向导输入步骤的按键路由：Enter/Esc 由向导拦截，其余（字符/退格/粘贴）
/// 落入正常输入处理进输入框。
impl App {
    pub(crate) async fn handle_wizard_key(
        &mut self,
        key: KeyEvent,
        ui_tx: &mpsc::Sender<UiEvent>,
    ) -> bool {
        let is_list = match &self.wizard {
            Some(w) => w.step.is_list(),
            None => return false,
        };

        match key.code {
            KeyCode::Esc => {
                // 任意步骤直接关闭向导（重开成本低，避免多级回退）
                self.wizard = None;
            }
            KeyCode::Up | KeyCode::Char('k') if is_list => {
                if let Some(w) = &mut self.wizard {
                    w.move_up();
                }
            }
            KeyCode::Down | KeyCode::Char('j') if is_list => {
                let len = self.wizard_rows().map(|r| r.len()).unwrap_or(0);
                if let Some(w) = &mut self.wizard {
                    w.move_down(len);
                }
            }
            KeyCode::Enter => self.wizard_enter(ui_tx).await,
            _ => {}
        }
        false
    }

    /// 向导内 Enter：按步骤推进或生效
    pub(crate) async fn wizard_enter(&mut self, ui_tx: &mpsc::Sender<UiEvent>) {
        let _ = ui_tx;
        // 先取只读快照，避免与下方可变借用冲突
        let Some(wizard) = self.wizard.as_ref() else {
            return;
        };
        let step = wizard.step.clone();
        let selected = wizard.selected;

        match step {
            WizardStep::Vendor => {
                let Some(vendors) = baiji_ai::all_vendors().get(selected) else {
                    return;
                };
                let id = vendors.id.to_string();
                // 自定义网关属于当前厂商，不能把新厂商的 Key 发给旧网关。
                if id != self.settings.vendor
                    && self
                        .settings
                        .base_url
                        .as_deref()
                        .is_some_and(|url| !url.trim().is_empty())
                {
                    self.wizard = None;
                    self.lines.push(ChatLine::System(
                        self.strings.cmd_custom_url_vendor.to_string(),
                    ));
                    return;
                }
                let wizard = self.wizard.as_mut().unwrap();
                wizard.vendor = id;
                wizard.endpoint = None;
                if vendors.subscription() {
                    wizard.api_key.clear();
                    wizard.step = WizardStep::Model;
                    wizard.models = vec![baiji_ai::ModelInfo {
                        id: baiji_ai::chatgpt::DEFAULT_MODEL.into(),
                        ..Default::default()
                    }];
                    wizard.discovery = None;
                    wizard.models_error = None;
                } else {
                    wizard.step = WizardStep::Endpoint;
                }
                wizard.selected = 0;
            }
            WizardStep::Endpoint => {
                let endpoint = self
                    .wizard
                    .as_ref()
                    .and_then(|w| baiji_ai::find_vendor(&w.vendor))
                    .and_then(|preset| {
                        preset.endpoint_names().get(selected).map(|n| {
                            if *n == "api" {
                                None
                            } else {
                                Some(n.to_string())
                            }
                        })
                    });
                let Some(endpoint) = endpoint else {
                    return;
                };
                let wizard = self.wizard.as_mut().unwrap();
                wizard.endpoint = endpoint;
                wizard.step = WizardStep::Key;
                wizard.selected = 0;
            }
            WizardStep::Key => {
                // 输入框内容为 Key；空 = 沿用现有
                let typed = wizard.input.text().trim().to_string();
                self.wizard.as_mut().unwrap().input.clear();
                {
                    let wizard = self.wizard.as_mut().unwrap();
                    if !typed.is_empty() {
                        wizard.api_key = typed;
                    }
                    wizard.step = WizardStep::Model;
                    wizard.selected = 0;
                    wizard.models.clear();
                    wizard.models_error = None;
                }
                self.start_model_discovery();
            }
            WizardStep::Model => {
                // 最后一项固定为「手动输入」
                let rows_len = self.wizard_rows().map(|r| r.len()).unwrap_or(0);
                let manual = wizard.models.is_empty() || selected + 1 >= rows_len;
                if manual {
                    let wizard = self.wizard.as_mut().unwrap();
                    wizard.discovery = None;
                    wizard.step = WizardStep::ModelManual;
                    wizard.selected = 0;
                    return;
                }
                let model = self
                    .wizard
                    .as_ref()
                    .and_then(|w| w.models.get(selected))
                    .map(|m| m.id.clone());
                if let Some(model) = model {
                    self.wizard.as_mut().unwrap().model = Some(model);
                    self.apply_wizard().await;
                }
            }
            WizardStep::ModelManual => {
                let typed = wizard.input.text().trim().to_string();
                self.wizard.as_mut().unwrap().input.clear();
                if typed.is_empty() {
                    return;
                }
                if let Some(w) = &mut self.wizard {
                    w.model = Some(typed);
                }
                self.apply_wizard().await;
            }
        }
    }

    /// 渲染器只接收遮蔽后的密钥，保留字符边界上的光标位置。
    pub(crate) fn wizard_input_line(&self, width: usize) -> Option<String> {
        let wizard = self.wizard.as_ref()?;
        let (before, after) = wizard.input.text().split_at(wizard.input.cursor());
        match wizard.step {
            WizardStep::Key => Some(masked_input(&wizard.input, width)),
            WizardStep::ModelManual => Some(format!("{before}▏{after}")),
            _ => None,
        }
    }

    /// 向导当前应使用的 Key：新输入优先；同厂商沿用现有；
    /// 切换了厂商则只取新厂商的环境变量——旧厂商的 Key 绝不外发给新厂商
    fn wizard_key(&self, wizard: &ConfigWizard) -> String {
        if !wizard.api_key.is_empty() {
            baiji_ai::expand_env_vars(&wizard.api_key)
        } else if wizard.vendor == self.settings.vendor {
            self.settings.api_key.clone()
        } else {
            settings::key_for_vendor(&wizard.vendor)
        }
    }

    pub(super) fn settings_error(&self, error: &anyhow::Error) -> String {
        match error.downcast_ref::<baiji_app::ConfigConflict>() {
            Some(baiji_app::ConfigConflict::Busy) => self.strings.cmd_config_busy.to_string(),
            Some(baiji_app::ConfigConflict::Changed) => self.strings.cmd_config_changed.to_string(),
            None => error.to_string(),
        }
    }

    /// 事件循环直接轮询，不向后来的向导投递旧请求结果。
    pub(crate) fn start_model_discovery(&mut self) {
        let Some(wizard) = &self.wizard else { return };
        let settings = RuntimeSettings {
            vendor: wizard.vendor.clone(),
            endpoint: wizard.endpoint.clone(),
            base_url: self.settings.base_url.clone(),
            protocol: self.settings.protocol.clone(),
            model: None,
            api_key: self.wizard_key(wizard),
            thinking: self.settings.thinking,
            external_agents: Vec::new(),
        };
        self.wizard.as_mut().unwrap().discovery = Some(Box::pin(async move {
            settings::discover_models_async(&settings)
                .await
                .map_err(|e| e.to_string())
        }));
    }

    /// 验证并构建 Provider，保存成功后切换模型及预算。
    pub(crate) async fn apply_wizard(&mut self) {
        let Some(wizard) = self.wizard.take() else {
            return;
        };
        let api_key = self.wizard_key(&wizard);
        // 只有用户显式输入的 Key 才落盘；展开后的明文（来自 $ENV）绝不回写
        let typed_key = wizard.api_key;
        let key_update = if !typed_key.is_empty() {
            settings::KeyUpdate::Set(&typed_key)
        } else if wizard.vendor != self.settings.vendor {
            settings::KeyUpdate::Remove
        } else {
            settings::KeyUpdate::Keep
        };
        let new_settings = RuntimeSettings {
            vendor: wizard.vendor.clone(),
            endpoint: wizard.endpoint,
            base_url: self.settings.base_url.clone(),
            protocol: if wizard.vendor == "chatgpt" {
                None
            } else {
                self.settings.protocol.clone()
            },
            model: wizard.model,
            api_key,
            // 向导不动思考级别与外部 agent，保留当前运行中的值。
            thinking: self.settings.thinking,
            external_agents: self.settings.external_agents.clone(),
        };

        if let Err(e) =
            self.session
                .switch_model(&self.config_path, &new_settings, key_update, &wizard.models)
        {
            self.lines.push(ChatLine::System(crate::i18n::fill(
                self.strings.cmd_swap_fail_tpl,
                &[&self.settings_error(&e)],
            )));
            self.scroll_to_bottom();
            return;
        }
        self.context_budget = self.session.context_budget() as u64;
        self.context_tokens = 0;
        self.status_hint = settings::status_hint(&new_settings);
        let endpoint = new_settings.endpoint.as_deref().unwrap_or("api");
        let model_label = new_settings.model.as_deref().unwrap_or("?");
        self.lines.push(ChatLine::System(crate::i18n::fill(
            self.strings.cmd_applied_tpl,
            &[&new_settings.vendor, &endpoint, &model_label],
        )));
        self.settings = new_settings;
        self.scroll_to_bottom();
    }
}
