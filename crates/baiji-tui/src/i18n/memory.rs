use super::Lang;
use baiji_app::memory::{Choice, Error, Filter, Kind, Operation};

macro_rules! labels {
    ($($name:ident: $en:literal, $zh:literal;)*) => {
        #[derive(Clone, Copy)]
        pub(crate) enum Word { $($name,)* }
        impl Lang {
            pub(crate) fn memory(self,word:Word)->&'static str{
                let (en,zh)=match word{$(Word::$name=>($en,$zh),)*};
                if self==Self::Zh{zh}else{en}
            }
        }
    };
}
labels! {
    Title:"Project memory","项目记忆";
    All:"All","全部";
    Active:"Shared & valid","有效且共享";
    Local:"Local only","仅本地";
    Shared:"Shared with model","模型可见";
    Expired:"Expired","已过期";
    Pinned:"Pinned","已固定";
    Normal:"Unpinned","未固定";
    Category:"Category","分类";
    Learned:"Created","创建时间";
    Updated:"Updated","更新时间";
    Source:"Source","来源";
    Expiry:"Expires","有效期至";
    Never:"Never","永久";
    Fact:"Fact","事实";
    Decision:"Decision","决策";
    Preference:"Preference","偏好";
    Gotcha:"Gotcha","踩坑记录";
    Search:"Search","搜索";
    Empty:"No matching entries. Press n to add a note.","没有匹配条目。按 n 新增记忆。";
    Text:"Note","内容";
    Path:"Workspace file","工作区文件";
    Current:"Current","原条目";
    Proposed:"Proposed","待写入";
    Resolved:"Result after resolution","解决后的结果";
    Conflict:"Conflict","冲突";
    Keep:"Keep current","保留原条目";
    Replace:"Use incoming","使用新内容";
    Both:"Keep both","两条都保留";
    Merge:"Merge","合并";
    Create:"Add","新增";
    Edit:"Edit","修改";
    Pin:"Change pin","更改固定状态";
    Privacy:"Change visibility","更改可见性";
    Delete:"Delete","删除";
    Purge:"Remove expired unpinned entries","清理未固定的过期条目";
    Dedupe:"Merge duplicates","合并重复记忆";
    Import:"Import","导入";
    Export:"Export","导出";
    Ready:"Ready","待确认";
    Skipped:"Skipped","已跳过";
    Pending:"Unresolved","未解决";
    Done:"Completed","操作完成";
    Prompt:"Next prompt","下次注入";
    PrivateHint:"Local notes stay out of prompts, the memory tool and exports. Files are plain text.","仅本地条目不进入提示词、记忆工具和导出文件。本地文件为明文。";
    ShareHint:"Shared notes may be sent to the model. Check for sensitive information.","共享记忆可能发送给模型。请检查敏感内容。";
    ExportHint:"Creates a plain-text workspace file with all valid shared entries, independent of filters.","将全部有效共享条目导出为工作区明文文件，不受当前筛选限制。";
    ImportHint:"Review every entry. Valid shared notes may enter the next model request.","请逐条核对。有效的共享记忆可能进入下次模型请求。";
    MergeHint:"Merge keeps the current text and category, retains pins and privacy and takes the earlier expiry.","合并保留本地内容和分类，保留固定和隐私标记，使用较早的到期时间。";
    RemoveHint:"This affects the reviewed entries across sessions. There is no undo.","将影响本项目所有会话中的这些记忆，无法撤销。";
    Usage:"Use /memory, /memory search <text>, /memory add [kind] or /memory import|export <file>.","用法 /memory、/memory search <关键词>、/memory add [分类]、/memory import 或 export <文件>。";
    Keys:"↑↓ select  Tab category  s filter  / search  n add  e edit  t expiry  p pin  l local  d delete  i import  o export  m merge  x purge  F5 reload  Esc back","↑↓ 选择  Tab 分类  s 筛选  / 搜索  n 新增  e 编辑  t 有效期  p 固定  l 仅本地  d 删除  i 导入  o 导出  m 合并  x 清理  F5 重读  Esc 返回";
    FormKeys:"Tab category  Ctrl+P pin  Ctrl+L local  Ctrl+U clear  Enter next  Esc cancel","Tab 分类  Ctrl+P 固定  Ctrl+L 仅本地  Ctrl+U 清空  Enter 继续  Esc 取消";
    DateKeys:"Enter review  Shift+Tab edit text  Tab category  Ctrl+P pin  Ctrl+L local  Esc cancel","Enter 预览  Shift+Tab 返回内容  Tab 分类  Ctrl+P 固定  Ctrl+L 仅本地  Esc 取消";
    DateHint:"Blank keeps expiry. Enter days, never, or a future RFC 3339 date.","留空保留原有效期。可输入天数、never 或未来的 RFC 3339 时间。";
    SimpleKeys:"Enter accept  Ctrl+U clear  Esc cancel","Enter 确定  Ctrl+U 清空  Esc 取消";
    ReviewKeys:"←→ inspect  PgUp/PgDn scroll  y confirm all  n / Esc cancel","←→ 逐条查看  PgUp/PgDn 滚动  y 确认全部  n / Esc 取消";
    MergeKeys:"k keep  u use incoming  m merge","k 保留原条目  u 使用新内容  m 合并";
    BothKeys:"k keep  u use incoming  b keep both","k 保留原条目  u 使用新内容  b 两条都保留";
    FileHint:"Relative .json or .jsonl path. Existing files are never overwritten.","输入工作区相对路径，支持 .json、.jsonl，不覆盖现有文件。";
}
use Word::*;
impl Lang {
    pub(crate) fn memory_kind(self, kind: Option<Kind>) -> &'static str {
        self.memory(match kind {
            None => All,
            Some(Kind::Fact) => Fact,
            Some(Kind::Decision) => Decision,
            Some(Kind::Preference) => Preference,
            Some(Kind::Gotcha) => Gotcha,
        })
    }
    pub(crate) fn memory_filter(self, filter: Filter) -> &'static str {
        self.memory(match filter {
            Filter::All => All,
            Filter::Active => Active,
            Filter::Local => Local,
            Filter::Expired => Expired,
            Filter::Pinned => Pinned,
        })
    }
    pub(crate) fn memory_op(self, op: Operation) -> &'static str {
        self.memory(match op {
            Operation::Add => Create,
            Operation::Edit => Edit,
            Operation::Pin => Pin,
            Operation::Privacy => Privacy,
            Operation::Delete => Delete,
            Operation::Merge => Dedupe,
            Operation::Purge => Purge,
            Operation::Import => Import,
            Operation::Export => Export,
        })
    }
    pub(crate) fn memory_choice(self, ch: Choice) -> &'static str {
        self.memory(match ch {
            Choice::Apply => Ready,
            Choice::Pending => Conflict,
            Choice::Keep => Keep,
            Choice::Replace => Replace,
            Choice::Merge => Merge,
            Choice::Both => Both,
        })
    }
    pub(crate) fn memory_error(self, e: Error) -> String {
        if self == Self::En {
            return e.to_string();
        }
        match e {
            Error::Busy => "项目记忆正在使用中，请稍后再试。",
            Error::Changed => "项目记忆已变更，按 F5 重读后重新核对。",
            Error::Read => "无法读取项目记忆，请检查 JSONL 和时间字段。",
            Error::Write => "写入失败，原文件未替换。",
            Error::Invalid => "请输入 1～2000 个字符，不允许控制字符。",
            Error::Expiry => "有效期应为正整数天数、keep、never 或未来的 RFC 3339 时间。",
            Error::NotFound => "未找到对应的记忆。",
            Error::Ambiguous => "编号或内容存在歧义，请先处理重复项。",
            Error::Empty => "没有可处理的条目或变更。",
            Error::Full => "项目最多保留 200 条，请先检查过期记忆。",
            Error::Unresolved => "请先逐条解决冲突。",
            Error::Path => "使用现有工作区目录内的 JSON 或 JSONL 文件，不支持符号链接。",
            Error::Exists => "目标文件已存在，请换一个文件名。",
            Error::Format => "导入格式错误，请检查字段、类别和时间。",
            Error::Limit => "超出记忆文件大小或导入数量限制。",
            Error::Plan => "请退出计划模式后再写入工作区文件。",
            Error::Unavailable => "当前会话没有可用的项目记忆。",
        }
        .into()
    }
}
