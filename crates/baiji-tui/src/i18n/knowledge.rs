use super::Lang;
use baiji_app::knowledge::{Action, Stats};

#[derive(Clone, Copy)]
pub(crate) enum Word {
    Title,
    Ambiguous,
    Scoped,
    Groups,
    Direct,
    Indirect,
    Tests,
    Unindexed,
    NoChanges,
    Busy,
    Failure,
    Usage,
    Empty,
    Limit,
    Loading,
    Keys,
    Input,
    Insert,
    Review,
    Mark,
    Partial,
    Rebuilt,
    Unresolved,
    Transient,
    Stored,
    NotBuilt,
    Static,
    Modules,
    Flows,
    Links,
    More,
    Plain,
}
impl Lang {
    pub(crate) fn index_word(self, word: Word) -> &'static str {
        use Word::*;
        let (en, zh) = match word {
            Ambiguous => (
                "Multiple targets. Select one and press i.",
                "存在同名目标，请选择后按 i。",
            ),
            Scoped => (
                "Scope only · other modules omitted",
                "仅当前范围 · 未包含其他模块",
            ),
            Groups => ("Review groups", "调查分组"),
            Direct => ("Direct files", "直接影响文件"),
            Indirect => ("Indirect files", "间接影响文件"),
            Tests => ("Candidate tests", "候选测试"),
            NoChanges => ("No changed paths in scope.", "当前范围内没有 Git 变更。"),
            Unindexed => ("Unindexed targets", "未索引目标"),
            Title => ("Code index", "项目代码索引"),
            Busy => (
                "Finish the task or clear attached images before indexing.",
                "请等待任务结束或清空图片附件后再查询索引。",
            ),
            Failure => (
                "Cannot read or update the index. Check access and retry with F5.",
                "无法读取或更新索引，请检查权限或稍后按 F5 重试。",
            ),
            Usage => (
                "Use /index [status|build|refresh|rebuild|overview] or /index impact [target] or /index <search|related|migration|flow|task> <query>",
                "用法 /index [status|build|refresh|rebuild|overview] 或 /index impact [目标] 或 /index <search|related|migration|flow|task> <关键词>",
            ),
            Empty => (
                "No selected results. Try a symbol or path.",
                "没有选中的匹配项，请尝试符号名或路径。",
            ),
            Limit => ("Select up to eight locations.", "最多选择八个代码位置。"),
            Loading => (
                "Updating project index…  Esc cancel",
                "正在刷新项目索引…  Esc 取消",
            ),
            Keys => (
                "b save/update  R rebuild  o overview  / search  r related  i impact  f flow  t task  F5 refresh  Esc close",
                "b 保存更新  R 重建  o 概览  / 搜索  r 关联  i 影响面  f 调用链  t 任务  F5 刷新  Esc 关闭",
            ),
            Input => (
                "Enter search  Ctrl+U clear  Esc back",
                "Enter 查询  Ctrl+U 清空  Esc 返回",
            ),
            Insert => ("Enter insert references", "Enter 插入引用"),
            Review => ("Enter preview selected snippets", "Enter 预览所选代码"),
            Mark => (
                "↑↓ choose  Space mark  a toggle first 8  PgUp/PgDn scroll",
                "↑↓ 选择  空格 标记  a 切换前八项  PgUp/PgDn 滚动",
            ),
            Partial => (
                "Index incomplete · safety limit reached",
                "索引不完整 · 已达到安全上限",
            ),
            Unresolved => (
                "Check unresolved entries in .baiji/flows.json",
                "请检查 .baiji/flows.json 中未解析的入口",
            ),
            Rebuilt => (
                "Invalid or outdated snapshot rebuilt",
                "已重建损坏或过期的索引",
            ),
            Transient => ("In memory", "仅内存"),
            Stored => ("Saved locally", "本地索引"),
            NotBuilt => (
                "No saved index. Press b to build one.",
                "尚无持久化索引，按 b 构建。",
            ),
            Static => (
                "Static candidates · verify against source",
                "静态分析候选 · 请核对源码",
            ),
            Modules => ("Module dependencies", "模块依赖"),
            Flows => ("Possible call paths", "可能的调用流程"),
            Links => ("Related code", "关联代码"),
            More => (
                "Narrow your query for more results.",
                "还有其他结果，请缩小查询范围。",
            ),
            Plain => (
                "F6 requires a regular text draft without images.",
                "F6 仅适用于不带图片的普通文字草稿。",
            ),
        };
        if self == Self::Zh { zh } else { en }
    }
    pub(crate) fn index_action(self, a: Action) -> &'static str {
        let (en, zh) = match a {
            Action::Build => ("Update", "增量更新"),
            Action::Rebuild => ("Rebuild", "重建"),
            Action::Status => ("Last snapshot", "上次快照"),
            Action::Overview => ("Overview", "架构概览"),
            Action::Migration => ("API migration", "接口迁移"),
            Action::Impact => ("Impact", "变更影响"),
            Action::Related => ("Related", "关联搜索"),
            Action::Search => ("Search", "符号搜索"),
            Action::Flow => ("Flow", "调用流程"),
            Action::Task => ("Task", "按任务选代码"),
        };
        if self == Self::Zh { zh } else { en }
    }
    pub(crate) fn migration_summary(self, status: &str, old: usize, new: usize) -> String {
        let label = match status {
            "unresolved" => ("Target not found", "未找到目标声明"),
            "ambiguous" => ("Ambiguous declaration", "存在多个候选声明"),
            "replacement_missing" => ("Replacement missing", "缺少新声明"),
            "compatibility_missing" => ("Legacy entry missing", "缺少兼容入口"),
            "stale_candidates" => ("Check stale references", "检查残留引用"),
            "review_compatibility" => ("Review both contracts", "复核新旧契约"),
            "old_declaration_present" => ("Old declaration present", "旧声明仍在"),
            "no_known_old_users" => ("No known legacy users", "未发现已知旧引用"),
            _ => ("Incomplete analysis", "分析范围不完整"),
        };
        if self == Self::Zh {
            format!("{} · 旧引用 {old} · 新引用 {new}", label.1)
        } else {
            format!("{} · old users {old} · new users {new}", label.0)
        }
    }
    pub(crate) fn index_stats(self, s: &Stats) -> [String; 2] {
        let storage = self.index_word(if s.persisted {
            Word::Stored
        } else {
            Word::Transient
        });
        if self == Self::Zh {
            [
                format!(
                    "{storage} · {} 文件 · {} 符号 · {} 条关联",
                    s.files, s.symbols, s.edges
                ),
                format!(
                    "解析 {} · 复用 {} · 新增 {} · 变更 {} · 移出 {} · 跳过 {}",
                    s.parsed, s.reused, s.added, s.changed, s.removed, s.skipped
                ),
            ]
        } else {
            [
                format!(
                    "{storage} · {} files · {} symbols · {} edges",
                    s.files, s.symbols, s.edges
                ),
                format!(
                    "Parsed {} · reused {} · added {} · changed {} · removed {} · skipped {}",
                    s.parsed, s.reused, s.added, s.changed, s.removed, s.skipped
                ),
            ]
        }
    }
}
