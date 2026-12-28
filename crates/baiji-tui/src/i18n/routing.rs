use super::Lang;
use baiji_app::{RuntimeSettings, SessionManager, routing::Report};

impl Lang {
    pub(crate) fn route_usage(self) -> &'static str {
        match self {
            Self::En => {
                "Use /route [auto|chat|coding|architecture]. Configure global rules with /settings routing."
            }
            Self::Zh => {
                "用法 /route [auto|chat|coding|architecture]。用 /settings routing 编辑全局规则。"
            }
        }
    }
    pub(crate) fn route_result(self, r: &Report) -> String {
        let selected = r
            .selected
            .as_ref()
            .map(|d| format!("{}/{}", d.vendor, d.model))
            .unwrap_or_else(|| "—".into());
        let reason = r.last_failure.unwrap_or("—");
        let limit = if r.limit == 0 {
            "∞".into()
        } else {
            r.limit.to_string()
        };
        match self {
            Self::En => format!(
                "{} · {selected} · {} of {limit} requests · {} backup calls · last error {reason}",
                r.purpose.name(),
                r.requests,
                r.fallbacks
            ),
            Self::Zh => format!(
                "{} · {selected} · 请求 {}/{limit} · 备用调用 {} 次 · 最近错误 {reason}",
                r.purpose.name(),
                r.requests,
                r.fallbacks
            ),
        }
    }
    pub(crate) fn routes(self, session: &SessionManager, settings: &RuntimeSettings) -> String {
        let zh = self == Self::Zh;
        let purpose = session.route_purpose(false);
        let mut lines = vec![format!(
            "{}  ·  {}",
            if zh {
                "当前会话路由"
            } else {
                "Conversation route"
            },
            purpose.name()
        )];
        if let Some(status) = session.routing_status() {
            let cross = match (zh, status.cross_provider) {
                (true, true) => "允许跨供应商",
                (true, false) => "禁止跨供应商",
                (false, true) => "Cross-provider enabled",
                (false, false) => "Cross-provider disabled",
            };
            let limit = if status.limit == 0 {
                "∞".into()
            } else {
                status.limit.to_string()
            };
            lines.push(if zh {
                format!(
                    "{cross} · 默认 {} · 每任务最多 {limit} 次请求",
                    status.default_task.name()
                )
            } else {
                format!(
                    "{cross} · default {} · task request cap {limit}",
                    status.default_task.name()
                )
            });
            for route in status.routes {
                let names = route
                    .targets
                    .into_iter()
                    .map(|(d, seconds)| {
                        let mut item = format!("{}/{}", d.vendor, d.model);
                        if let Some(name) = d.profile {
                            item = format!("[{name}] {item}");
                        }
                        if seconds > 0 {
                            item.push_str(&if zh {
                                format!(" (冷却 {seconds}s)")
                            } else {
                                format!(" (cooldown {seconds}s)")
                            });
                        }
                        item
                    })
                    .collect::<Vec<_>>()
                    .join(" → ");
                let cap = route
                    .output_limit
                    .map(|n| {
                        if zh {
                            format!(" · 输出 ≤ {n}")
                        } else {
                            format!(" · output ≤ {n}")
                        }
                    })
                    .unwrap_or_default();
                lines.push(format!("{}  {names}{cap}", route.purpose.name()));
            }
            if status.report.requests > 0 {
                lines.push(self.route_result(&status.report));
            }
            if let Some(side) = status.side {
                lines.push(self.route_result(&side));
            }
        } else {
            let name = settings.model.as_deref().unwrap_or("auto");
            lines.push(format!(
                "{}/{name}  ·  {}",
                settings.vendor,
                if zh {
                    "沿用当前配置，未启用自动切换"
                } else {
                    "Active profile, no automatic failover"
                }
            ));
        }
        lines.push(self.route_usage().into());
        lines.join("\n")
    }
}
