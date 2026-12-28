use super::Lang;
use baiji_app::git::{BranchAction, Error};

#[derive(Clone, Copy)]
pub(crate) struct GitStrings {
    pub status: &'static str,
    pub work: &'static str,
    pub staged: &'static str,
    pub untracked: &'static str,
    pub conflicts: &'static str,
    pub before: &'static str,
    pub other: &'static str,
    pub mixed: &'static str,
    pub changed: &'static str,
    pub legend: &'static str,
    pub clean: &'static str,
    pub empty: &'static str,
    pub omitted: &'static str,
    pub branches: &'static str,
    pub history: &'static str,
    pub blame: &'static str,
    pub initial: &'static str,
    pub detached: &'static str,
    pub loading: &'static str,
    pub applying: &'static str,
    pub usage: &'static str,
    pub navigation: &'static str,
    pub tabs: &'static str,
    pub plan: &'static str,
    pub updated: &'static str,
    pub reload: &'static str,
    pub created: &'static str,
    pub confirm: &'static str,
}

impl Lang {
    pub(crate) fn git(self) -> GitStrings {
        match self {
            Self::En => GitStrings {
                status: "Git status",
                work: "Working tree",
                staged: "Staged",
                untracked: "Untracked",
                conflicts: "Conflicts",
                before: "Pre-existing",
                other: "Other / unknown",
                mixed: "Mixed",
                changed: "Changed since Baiji",
                legend: "XY · X index, Y worktree. Sources are file-level observations only.",
                clean: "No pending changes in this workspace.",
                empty: "No matching entries.",
                omitted: "Filtered or omitted paths",
                branches: "Local branches",
                history: "Recent commits",
                blame: "Line authors",
                initial: "No commits",
                detached: "Detached HEAD",
                loading: "Reading Git… Esc cancel",
                applying: "Updating local branch…",
                usage: "/git [status|diff [path]|staged [path]] · /branch [create|switch <name>] · /history [path|show <id>] · /blame <file>[#L10-20]",
                navigation: "↑↓ PgUp/PgDn scroll · r refresh · Esc close",
                tabs: "←→ status / diff / staged",
                plan: "Branch changes require leaving plan mode.",
                updated: "Switched branch",
                created: "Created local branch",
                reload: "Reopen Baiji to reload project instructions and settings.",
                confirm: "y confirm · n/Esc cancel",
            },
            Self::Zh => GitStrings {
                status: "Git 状态",
                work: "工作区",
                staged: "已暂存",
                untracked: "未跟踪",
                conflicts: "冲突",
                before: "已有改动",
                other: "其他来源或未知",
                mixed: "混合修改",
                changed: "Baiji 写入后又有变化",
                legend: "XY · X 表示暂存区，Y 表示工作区。来源按文件标注，不代表每一行的作者。",
                clean: "当前工作区没有待处理的变更。",
                empty: "没有匹配的记录。",
                omitted: "已过滤或略过路径",
                branches: "本地分支",
                history: "最近提交",
                blame: "逐行来源",
                initial: "尚无提交",
                detached: "分离头指针",
                loading: "正在读取 Git… Esc 取消",
                applying: "正在更新本地分支…",
                usage: "/git [status|diff [路径]|staged [路径]] · /branch [create|switch <名称>] · /history [路径|show <提交号>] · /blame <文件>[#L10-20]",
                navigation: "↑↓ PgUp/PgDn 滚动 · r 刷新 · Esc 关闭",
                tabs: "←→ 状态 / 工作区差异 / 暂存差异",
                plan: "先退出计划模式才能更改分支。",
                updated: "已切换分支",
                created: "已创建本地分支",
                reload: "重新打开 Baiji 可加载新分支的项目指令和配置。",
                confirm: "y 确认 · n/Esc 取消",
            },
        }
    }

    pub(crate) fn branch_question(self, action: BranchAction) -> &'static str {
        match (self, action) {
            (Self::En, BranchAction::Create) => {
                "Create a local branch at the reviewed commit? The current checkout stays in place."
            }
            (Self::En, BranchAction::Switch) => {
                "Switch local branches? This changes HEAD, the index and working files. No force or automatic stash."
            }
            (Self::Zh, BranchAction::Create) => "在下列提交上创建本地分支？当前检出分支保持不变。",
            (Self::Zh, BranchAction::Switch) => {
                "切换到下列本地分支？将更新 HEAD、暂存区和工作区文件，不强制覆盖，不自动暂存工作进度。"
            }
        }
    }

    pub(crate) fn git_error(self, error: Error) -> String {
        if self == Self::En {
            return error.to_string();
        }
        match error {
            Error::Incomplete => "补丁不完整或不适用于本地提交，请重新检查暂存内容。",
            Error::CommitPolicy => {
                "本地提交需要仓库级作者配置、当前本地分支，且不能依赖签名或提交钩子。"
            }
            Error::NotRepository => "当前目录不在 Git 工作树中。",
            Error::Unavailable => "未找到可用的 Git 程序。",
            Error::InvalidPath => "路径无效、受保护或超出工作区。",
            Error::UnsafeConfig => "仓库配置了外部过滤程序，已停止 Git 操作。",
            Error::TooLarge => "Git 输出超出读取上限，请缩小范围。",
            Error::Encoding => "Git 输出不是有效的 UTF-8 文本。",
            Error::Timeout => "Git 操作超时，请核实仓库状态。",
            Error::Failed => "Git 操作失败，请检查路径、文件占用及仓库状态。",
            Error::NoCommit => "当前分支尚无提交。",
            Error::InvalidBranch => "本地分支名无效、重复或不可用。",
            Error::Dirty => "切换分支前请处理暂存、未暂存和未跟踪文件。",
            Error::Stale => "预览后仓库已发生变化，请重新检查。",
            Error::RootOnly => "请在仓库根目录进行分支变更。",
            Error::Operation => "请先完成正在进行的 Git 操作。",
            Error::InvalidRevision => "需要有效的十六进制提交号。",
            Error::NoChanges => "没有可引用的 Git 差异。",
        }
        .to_owned()
    }
}
