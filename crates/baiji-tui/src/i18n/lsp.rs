use super::Lang;
use baiji_app::lsp::{Action, Error};

#[derive(Clone, Copy)]
pub(crate) enum Word {
    Title,
    Busy,
    Usage,
    Confirm,
    Loading,
    Automatic,
    Manual,
    Missing,
    Running,
    Ready,
    Disabled,
    Keys,
    ReportKeys,
    Pending,
    Empty,
    ErrorCount,
    WarningCount,
    Omitted,
    Documents,
    SourceKeys,
    Unversioned,
}
impl Lang {
    pub(crate) fn lsp_word(self, word: Word) -> &'static str {
        use Word::*;
        let (en, zh) = match word {
            Title => ("Language servers", "语言服务器"),
            Busy => (
                "Finish the current task before using LSP.",
                "请等待当前任务结束后使用 LSP。",
            ),
            Usage => (
                "/lsp [status|start|stop|restart <language>] · /lsp <definition|references|type|hover|signature> file:line:column · /lsp diagnostics file",
                "/lsp [status|start|stop|restart <语言>] · /lsp <definition|references|type|hover|signature> 文件:行:列 · /lsp diagnostics 文件",
            ),
            Confirm => (
                "Start this server? It may execute project code. Allow model queries and configured post-edit checks for this language in this session. y confirm · n/Esc cancel",
                "启动此服务器？它可能执行项目代码。本会话将允许模型查询此语言，并按配置在编辑后复查。y 确认 · n/Esc 取消",
            ),
            Loading => (
                "Waiting for the server…  Esc cancel",
                "正在等待语言服务器…  Esc 取消",
            ),
            Automatic => ("automatic", "已授权"),
            Manual => ("manual", "需确认"),
            Missing => ("missing", "未找到"),
            Running => ("running", "运行中"),
            Ready => ("available", "可启动"),
            Disabled => ("disabled", "已禁用"),
            Keys => (
                "↑↓ select · Enter start · r restart · s stop · F5 refresh · Esc close",
                "↑↓ 选择 · Enter 启动 · r 重启 · s 停止 · F5 刷新 · Esc 关闭",
            ),
            ReportKeys => (
                "↑↓ select · Enter source · PgUp/PgDn scroll · F5 refresh · Esc close",
                "↑↓ 选择 · Enter 跳转源码 · PgUp/PgDn 滚动 · F5 刷新 · Esc 关闭",
            ),
            Pending => (
                "No current report yet. Retry with F5 after indexing.",
                "暂未收到当前诊断，等待索引完成后按 F5 重试。",
            ),
            Empty => ("No result", "未找到结果"),
            ErrorCount => ("errors", "错误"),
            WarningCount => ("warnings", "警告"),
            Omitted => ("omitted", "已略过"),
            Documents => ("open files", "已打开文件"),
            SourceKeys => ("↑↓ scroll · Esc back", "↑↓ 滚动 · Esc 返回"),
            Unversioned => (
                "Server did not report a document version",
                "服务器未标注文件版本",
            ),
        };
        if self == Self::Zh { zh } else { en }
    }
    pub(crate) fn lsp_action(self, a: Action) -> &'static str {
        if self == Self::En {
            return a.name();
        }
        match a {
            Action::Definition => "定义",
            Action::References => "引用",
            Action::Type => "类型定义",
            Action::Hover => "悬浮文档",
            Action::Signature => "签名",
            Action::Diagnostics => "诊断",
        }
    }
    pub(crate) fn lsp_error(self, e: Error) -> String {
        if self == Self::En {
            return e.to_string();
        }
        match e {
            Error::Arguments => self.lsp_word(Word::Usage),
            Error::Config => "请检查全局 LSP 配置。",
            Error::Disabled => "语言服务器已禁用。",
            Error::Untrusted => "请先在本地授权此语言服务器。",
            Error::Language => "支持 Rust、Java、TypeScript/TSX 和 Python。",
            Error::Unavailable => "未找到语言服务器或启动失败。",
            Error::Path => "请选择项目内不超过 1 MiB 的 UTF-8 常规源码文件。",
            Error::Position => "行或列超出文件范围。",
            Error::Unsupported => "此语言服务器不支持该操作。",
            Error::Timeout => "语言服务器响应超时。",
            Error::Protocol => "语言服务器响应格式有误。",
            Error::Stopped => "语言服务器已退出，可按 F5 重试。",
            Error::Request => "语言服务器拒绝了请求。",
            Error::Changed => "文件或分析状态已更新，按 F5 重试。",
        }
        .into()
    }
}
