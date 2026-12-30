//! 会话级任务清单（todo）——长程任务的状态外置
//!
//! 计划只活在对话流里会被压缩摘要丢掉；本模块把任务清单外置到稳定结构：
//! - `TodoTool` 供 LLM 增删改查（plan / split / replan / add / update / list / clear）
//! - 当前清单渲染进**系统提示**（`## Task list` 段）——系统提示永不参与压缩，
//!   这是"目标外置"的关键性质；resume 会话后自动恢复定位
//! - 每次变更由 harness 在 run 结束时落盘（`Record::Todo`，重放取最后状态）
//!
//! 参照：Claude Code 的 TodoWrite、pi 的 todo 扩展、lean-ctx 的 ctx_task。

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// 任务状态
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    Pending,
    InProgress,
    Done,
}

impl TodoStatus {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "pending" | "todo" => Some(Self::Pending),
            "in_progress" | "inprogress" | "doing" => Some(Self::InProgress),
            "done" | "complete" | "completed" => Some(Self::Done),
            _ => None,
        }
    }

    /// 渲染标记：`[ ]` 待办 / `[~]` 进行中 / `[x]` 完成
    pub fn marker(&self) -> &'static str {
        match self {
            Self::Pending => "[ ]",
            Self::InProgress => "[~]",
            Self::Done => "[x]",
        }
    }
}

/// 一条任务
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TodoItem {
    pub id: usize,
    /// Split children keep their original parent as a separate integration check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<usize>,
    pub content: String,
    pub status: TodoStatus,
    /// 附注（进展、阻塞原因等；可选）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl TodoItem {
    pub fn waiting_for_children(&self, items: &[Self]) -> bool {
        items
            .iter()
            .any(|child| child.parent_id == Some(self.id) && child.status != TodoStatus::Done)
    }
}

/// 会话级任务清单存储：harness（注入/落盘）与 `TodoTool` 共享同一 Arc。
/// `dirty` 标记变更，harness 在工具批次完成或 run 收尾时据此落盘。
#[derive(Default)]
pub struct TodoStore {
    items: Mutex<Vec<TodoItem>>,
    dirty: AtomicBool,
    last_id: AtomicUsize,
    plan_locked: AtomicBool,
}

impl TodoStore {
    pub fn new() -> Self {
        Self::default()
    }

    // Saved or approved work retains its own scope. The harness sets this
    // at the start of each run, including after a switch or explicit resume.
    pub(crate) fn lock_planning(&self, locked: bool) {
        self.plan_locked.store(locked, Ordering::Relaxed);
    }

    /// Validate the whole ordered plan before reserving any IDs. Repeating
    /// it after a retry preserves progress, notes and unrelated work.
    fn merge_plan(&self, args: &serde_json::Value) -> Result<Vec<TodoItem>, &'static str> {
        if self.plan_locked.load(Ordering::Relaxed) {
            return Err(
                "Planning is unavailable during read-only planning, a spec or paused work. Review the current task list.",
            );
        }
        let steps = args["steps"]
            .as_array()
            .filter(|s| (1..=12).contains(&s.len()))
            .ok_or("plan requires 1-12 ordered steps")?;
        let mut labels = Vec::new();
        for value in steps.iter().chain(std::iter::once(&args["check"])) {
            let text = value
                .as_str()
                .map(str::trim)
                .filter(|v| {
                    !v.is_empty() && v.chars().count() <= 240 && !v.chars().any(char::is_control)
                })
                .ok_or("each step and the final check must be a single line of 1-240 characters")?;
            if labels.contains(&text) {
                return Err("steps and the final check must be distinct");
            }
            labels.push(text);
        }
        let mut items = self.items.lock().unwrap();
        let mut id = self.last_id();
        let mut added = Vec::new();
        let mut planned = Vec::new();
        for text in labels {
            if let Some(existing) = items.iter().find(|t| t.content.trim() == text) {
                planned.push(existing.clone());
            } else {
                id = id.checked_add(1).ok_or("todo ID overflow")?;
                let item = TodoItem {
                    parent_id: None,
                    id,
                    content: text.to_owned(),
                    status: TodoStatus::Pending,
                    note: None,
                };
                planned.push(item.clone());
                added.push(item);
            }
        }
        if !added.is_empty() {
            items.extend(added);
            self.last_id.store(id, Ordering::Relaxed);
            self.mark_dirty();
        }
        Ok(planned)
    }

    /// Decompose one open item in place. Validate everything before allocating
    /// IDs, including on a replay after the preceding tool result was lost.
    fn split(&self, args: &serde_json::Value) -> Result<String, &'static str> {
        if self.plan_locked.load(Ordering::Relaxed) {
            return Err("Cannot split a paused, read-only or spec task");
        }
        let id = args["id"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or("Missing parent ID")?;
        let steps = args["steps"]
            .as_array()
            .filter(|a| (2..=8).contains(&a.len()))
            .ok_or("Split requires 2–8 distinct steps")?;
        let steps = steps
            .iter()
            .map(|s| s.as_str().map(str::to_owned).ok_or("Expected a text step"))
            .collect::<Result<Vec<_>, _>>()?;
        let mut items = self.items.lock().unwrap();
        let Some(end) = Self::split_items(&mut items, self.last_id(), id, &steps)? else {
            return Ok(todo_section(&items).unwrap_or_default());
        };
        self.last_id.store(end, Ordering::Relaxed);
        self.mark_dirty();
        Ok(format!(
            "Complete the children before reviewing parent #{id}. Preserve the final acceptance check.\n{}",
            todo_section(&items).unwrap_or_default()
        ))
    }

    pub(crate) fn split_items(
        items: &mut Vec<TodoItem>,
        floor: usize,
        id: usize,
        steps: &[String],
    ) -> Result<Option<usize>, &'static str> {
        if !(2..=8).contains(&steps.len()) {
            return Err("Split requires 2–8 distinct steps");
        }
        Self::insert_children(items, floor, id, steps)
    }

    fn insert_children(
        items: &mut Vec<TodoItem>,
        floor: usize,
        id: usize,
        steps: &[String],
    ) -> Result<Option<usize>, &'static str> {
        let mut labels = Vec::new();
        for step in steps {
            let text = step.trim();
            if text.is_empty() || text.chars().count() > 240 || text.chars().any(char::is_control) {
                return Err("Each step requires one line of 1–240 characters");
            }
            if labels.contains(&text) {
                return Err("Duplicate step");
            }
            labels.push(text);
        }
        let at = items
            .iter()
            .position(|t| t.id == id && t.status != TodoStatus::Done && t.parent_id.is_none())
            .ok_or("Choose an open top-level task")?;
        let mut existing = items
            .iter()
            .filter(|t| t.parent_id == Some(id))
            .collect::<Vec<_>>();
        if !existing.is_empty() {
            existing.sort_by_key(|t| t.id);
            if existing
                .iter()
                .map(|t| t.content.as_str())
                .eq(labels.iter().copied())
            {
                return Ok(None);
            }
            return Err("Already split. List the current tasks before continuing.");
        }
        if labels
            .iter()
            .any(|name| items.iter().any(|t| t.content.trim() == *name))
        {
            return Err("Choose distinct steps that do not duplicate existing tasks");
        }
        let start = floor.max(items.iter().map(|item| item.id).max().unwrap_or(0));
        let end = start.checked_add(labels.len()).ok_or("todo ID overflow")?;
        let children = labels.into_iter().enumerate().map(|(i, name)| TodoItem {
            id: start + i + 1,
            parent_id: Some(id),
            content: name.into(),
            status: TodoStatus::Pending,
            note: None,
        });
        items[at].status = TodoStatus::Pending;
        items.splice(at..at, children);
        Ok(Some(end))
    }

    /// Check the full open ID set under the same lock as publication. A stale
    /// proposal must not drop a new task, reopen completed work or change notes.
    fn replan(&self, args: &serde_json::Value) -> Result<String, &'static str> {
        if self.plan_locked.load(Ordering::Relaxed) {
            return Err("Cannot replan a paused task, a spec or read-only planning session");
        }
        let reason = args["reason"]
            .as_str()
            .map(str::trim)
            .filter(|s| {
                !s.is_empty() && s.chars().count() <= 240 && !s.chars().any(char::is_control)
            })
            .ok_or("Provide a short reason for changing the execution order")?;
        let order = args["order"]
            .as_array()
            .filter(|ids| !ids.is_empty())
            .ok_or("Provide all open task IDs in execution order")?;
        let mut items = self.items.lock().unwrap();
        let mut open = items
            .iter()
            .filter(|t| t.status != TodoStatus::Done)
            .map(|t| (t.id, t))
            .collect::<std::collections::HashMap<_, _>>();
        let stale = "Open tasks changed or IDs are invalid. List tasks and include every open ID exactly once.";
        if order.len() != open.len() {
            return Err(stale);
        }
        let mut ordered = Vec::with_capacity(open.len());
        for value in order {
            let id = value
                .as_u64()
                .and_then(|i| usize::try_from(i).ok())
                .ok_or(stale)?;
            ordered.push(open.remove(&id).ok_or(stale)?.clone());
        }
        let mut earlier = std::collections::HashSet::new();
        for item in &ordered {
            if item
                .parent_id
                .is_some_and(|parent| earlier.contains(&parent))
            {
                return Err("Keep all open children ahead of their parent");
            }
            earlier.insert(item.id);
        }
        // Validate any new prerequisite steps against the reordered copy.
        // Publish the entire plan only after ID allocation and every check succeeds.
        let mut candidate = items.clone();
        let mut changed = false;
        for (i, (slot, mut replacement)) in candidate
            .iter_mut()
            .filter(|t| t.status != TodoStatus::Done)
            .zip(ordered)
            .enumerate()
        {
            // A postponed task stays open. Reordering alone is not progress.
            if i > 0 {
                replacement.status = TodoStatus::Pending;
            }
            changed |= slot.id != replacement.id || slot.status != replacement.status;
            *slot = replacement;
        }
        if args.get("id").is_some() || args.get("steps").is_some() {
            let id = args["id"]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .ok_or("Supply the open parent ID with steps")?;
            let steps = args["steps"]
                .as_array()
                .filter(|s| (1..=8).contains(&s.len()))
                .ok_or("Supply 1–8 new prerequisite steps with id")?
                .iter()
                .map(|s| s.as_str().map(str::to_owned).ok_or("Expected a text step"))
                .collect::<Result<Vec<_>, _>>()?;
            if let Some(last) = Self::insert_children(&mut candidate, self.last_id(), id, &steps)? {
                self.last_id.store(last, Ordering::Relaxed);
                changed = true;
            }
        }
        let next = candidate
            .iter()
            .find(|t| t.status != TodoStatus::Done)
            .unwrap()
            .id;
        if changed {
            *items = candidate;
            self.mark_dirty();
        }
        Ok(format!(
            "Next task #{next}. Reason: {reason}\n{}",
            todo_section(&items).unwrap_or_default()
        ))
    }

    /// 当前清单快照
    pub fn items(&self) -> Vec<TodoItem> {
        self.items.lock().unwrap().clone()
    }

    /// 整体替换（resume/切换会话时由 harness 调用）。
    /// 状态同步不是用户变更：不置 dirty（否则首次 run 会落一条多余快照）
    pub fn replace(&self, items: Vec<TodoItem>) {
        self.restore(items, 0);
    }

    pub(crate) fn last_id(&self) -> usize {
        self.last_id.load(Ordering::Relaxed)
    }

    pub(crate) fn restore(&self, items: Vec<TodoItem>, floor: usize) {
        let mut current = self.items.lock().unwrap();
        self.last_id.store(
            items
                .iter()
                .map(|t| t.id)
                .max()
                .unwrap_or_default()
                .max(floor),
            Ordering::Relaxed,
        );
        *current = items;
        self.dirty.store(false, Ordering::Relaxed);
    }

    pub(crate) fn mark_dirty(&self) {
        self.dirty.store(true, Ordering::Relaxed);
    }

    /// 是否有未完成任务（自动接力的判定条件之一）
    pub fn has_open(&self) -> bool {
        self.items
            .lock()
            .unwrap()
            .iter()
            .any(|t| t.status != TodoStatus::Done)
    }

    /// 取走 dirty 标记（harness 落盘前调用；false = 无变更）
    pub fn take_dirty(&self) -> bool {
        self.dirty.swap(false, Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn add(&self, content: String) -> TodoItem {
        self.try_add(content).unwrap()
    }

    fn try_add(&self, content: String) -> Option<TodoItem> {
        let mut items = self.items.lock().unwrap();
        let id = self.last_id().checked_add(1)?;
        self.last_id.store(id, Ordering::Relaxed);
        let item = TodoItem {
            parent_id: None,
            id,
            content,
            status: TodoStatus::Pending,
            note: None,
        };
        items.push(item.clone());
        self.mark_dirty();
        Some(item)
    }

    /// 按 id 更新（只改出现的字段）；返回更新后的条目
    pub(crate) fn update(
        &self,
        id: usize,
        status: Option<TodoStatus>,
        content: Option<String>,
        note: Option<Option<String>>,
    ) -> Option<TodoItem> {
        let mut items = self.items.lock().unwrap();
        let at = items.iter().position(|t| t.id == id)?;
        if status.is_some_and(|s| s != TodoStatus::Pending)
            && items[at].waiting_for_children(&items)
        {
            return None;
        }
        if status.is_some_and(|s| s != TodoStatus::Done)
            && let Some(parent) = items[at].parent_id
            && items
                .iter()
                .any(|t| t.id == parent && t.status != TodoStatus::Pending)
        {
            return None;
        }
        let item = &mut items[at];
        if let Some(status) = status {
            item.status = status;
        }
        if let Some(content) = content {
            item.content = content;
        }
        if let Some(note) = note {
            item.note = note;
        }
        let updated = item.clone();
        self.mark_dirty();
        Some(updated)
    }

    fn clear(&self) -> Option<usize> {
        let mut items = self.items.lock().unwrap();
        let parents = items
            .iter()
            .filter_map(|t| t.parent_id)
            .collect::<std::collections::HashSet<_>>();
        if items.iter().any(|t| {
            (t.parent_id.is_some() || parents.contains(&t.id)) && t.status != TodoStatus::Done
        }) {
            return None;
        }
        let count = items.len();
        items.clear();
        self.mark_dirty();
        Some(count)
    }
}

/// 渲染任务清单（系统提示注入与工具返回共用）。
/// 空清单返回 None（不注入）。
pub fn todo_section(items: &[TodoItem]) -> Option<String> {
    if items.is_empty() {
        return None;
    }
    let mut out = String::from("## Task list\n");
    for item in items {
        out.push_str(&format!(
            "{} {}. {}",
            item.status.marker(),
            item.id,
            item.content
        ));
        if let Some(parent) = item.parent_id {
            out.push_str(&format!(" [part of #{parent}]"));
        }
        if let Some(note) = item.note.as_deref().filter(|n| !n.trim().is_empty()) {
            out.push_str(&format!(" — {note}"));
        }
        out.push('\n');
    }
    out.pop(); // 去掉末尾换行
    Some(out)
}

/// `todo` 工具：LLM 维护任务清单（状态外置，抗压缩）
pub struct TodoTool {
    store: Arc<TodoStore>,
}

impl TodoTool {
    pub fn new(store: Arc<TodoStore>) -> Self {
        Self { store }
    }
}

#[async_trait::async_trait]
impl baiji_agent::AgentTool for TodoTool {
    fn name(&self) -> &str {
        "todo"
    }

    fn concise_description(&self) -> Option<&str> {
        Some(
            "Persistent plan. plan once with 1–12 ordered steps and a separate check appended last (each ≤240 chars). split id into 2–8 steps, finish children first. replan with reason and order of all existing open IDs once, check last. Optional id + 1–8 prerequisite steps. add content or update id with status and evidence note. One in_progress.",
        )
    }

    fn description(&self) -> &str {
        "Manage the session task list — the plan lives OUTSIDE the conversation and is \
         never lost to context compaction. Use 'plan' once for a new complex task with ordered steps \
         and a separate final check. Each entry in steps creates one todo. The check creates \
         one additional todo automatically. For N changes plus acceptance, supply exactly N steps. \
         Never repeat the acceptance work in steps. Exact task names keep their existing status. \
         If one open task is too broad, use 'split' with its id and 2-8 concrete steps. \
         Finish the children before marking the original item done. \
         When a new dependency or failure changes the order, use 'replan' with all open IDs \
         in order and a short reason. To add prerequisites in the same replan, supply the open parent id and steps. Use only existing IDs in order. Preserve the acceptance check as the last step. \
         Other actions: 'add' (content), 'update' (id + \
         status: pending/in_progress/done, optional content/note), 'list', 'clear'. \
         Workflow: before a multi-step task, add the steps; mark one in_progress when \
         you start it and done when finished — the current list is always visible to \
         you in the system prompt."
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["plan", "split", "replan", "add", "update", "list", "clear"]},
                "order": {"type":"array","items":{"type":"integer"},"description":"replan: every open ID once, next task first"},
                "reason": {"type":"string","description":"replan: evidence or dependency that changed the order"},
                "steps": {"type":"array","items":{"type":"string"},"description":"replan: optional 1-8 new prerequisites for id. split: 2-8 children for id. plan: 1-12 implementation steps in dependency order, excluding the final check. Max 240 characters each"},
                "check": {"type":"string","description":"plan: one separate final acceptance task or command, appended after steps. Max 240 characters"},
                "content": {"type": "string", "description": "Task text (action=add)"},
                "id": {"type": "integer", "description": "Task id to modify (action=update)"},
                "status": {"type": "string", "enum": ["pending", "in_progress", "done"]},
                "note": {"type": "string", "description": "Short note on progress/blockers (action=update, optional)"}
            },
            "required": ["action"]
        })
    }

    async fn execute(&self, args: serde_json::Value) -> anyhow::Result<baiji_agent::ToolOutput> {
        use baiji_agent::ToolOutput;
        let action = args["action"].as_str().unwrap_or_default();
        let render = |items: &[TodoItem]| {
            todo_section(items).unwrap_or_else(|| "(task list is empty)".to_string())
        };
        match action {
            "split" => Ok(match self.store.split(&args) {
                Ok(summary) => ToolOutput::ok(summary),
                Err(error) => ToolOutput::err(format!("[Invalid split] {error}")),
            }),
            "replan" => Ok(match self.store.replan(&args) {
                Ok(summary) => ToolOutput::ok(summary),
                Err(error) => ToolOutput::err(format!("[Invalid plan] {error}")),
            }),
            "plan" => Ok(match self.store.merge_plan(&args) {
                Ok(items) => ToolOutput::ok(format!(
                    "Plan saved. The last item is the acceptance check.\n{}",
                    render(&items)
                )),
                Err(reason) => ToolOutput::err(format!("[Invalid plan] {reason}")),
            }),
            "add" => {
                let Some(content) = args["content"]
                    .as_str()
                    .map(str::trim)
                    .filter(|c| !c.is_empty())
                else {
                    return Ok(ToolOutput::err(
                        "[Error] action=add requires a non-empty 'content'",
                    ));
                };
                let Some(item) = self.store.try_add(content.to_string()) else {
                    return Ok(ToolOutput::err("[Error] todo ID overflow"));
                };
                Ok(ToolOutput::ok(format!(
                    "added task #{}: {}\n\n{}",
                    item.id,
                    item.content,
                    render(&self.store.items())
                )))
            }
            "update" => {
                let Some(id) = args["id"].as_u64() else {
                    return Ok(ToolOutput::err("[Error] action=update requires an 'id'"));
                };
                let status = match args["status"].as_str() {
                    Some(s) => match TodoStatus::parse(s) {
                        Some(st) => Some(st),
                        None => {
                            return Ok(ToolOutput::err(format!(
                                "[Error] invalid status '{s}' (pending/in_progress/done)"
                            )));
                        }
                    },
                    None => None,
                };
                let content = args["content"]
                    .as_str()
                    .map(str::trim)
                    .filter(|c| !c.is_empty())
                    .map(str::to_string);
                let note = if args.get("note").is_some() {
                    Some(args["note"].as_str().map(str::to_string))
                } else {
                    None
                };
                match self.store.update(id as usize, status, content, note) {
                    Some(item) => Ok(ToolOutput::ok(format!(
                        "updated task #{}: {} {}\n\n{}",
                        item.id,
                        item.status.marker(),
                        item.content,
                        render(&self.store.items())
                    ))),
                    None => Ok(ToolOutput::err(format!(
                        "[Error] no task with id {id} or invalid dependency order. List tasks, finish children first and reset the parent to pending before reopening a child."
                    ))),
                }
            }
            "list" => Ok(ToolOutput::ok(render(&self.store.items()))),
            "clear" => {
                let Some(removed) = self.store.clear() else {
                    return Ok(ToolOutput::err(
                        "Complete the open split steps before clearing the task list.",
                    ));
                };
                Ok(ToolOutput::ok(format!(
                    "cleared {removed} task(s) — the task list is now empty"
                )))
            }
            other => Ok(ToolOutput::err(format!(
                "[Error] unknown action '{other}' (plan/split/replan/add/update/list/clear)"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use baiji_agent::AgentTool;

    fn store_with(items: &[(&str, TodoStatus)]) -> Arc<TodoStore> {
        let store = Arc::new(TodoStore::new());
        for (content, status) in items {
            let item = store.add(content.to_string());
            store.update(item.id, Some(*status), None, None).unwrap();
        }
        store
    }

    #[test]
    fn prerequisites_and_reordering_are_published_together() {
        use serde_json::json;
        let store = store_with(&[
            ("caller", TodoStatus::InProgress),
            ("producer", TodoStatus::Pending),
            ("done", TodoStatus::Done),
            ("test", TodoStatus::Pending),
        ]);
        let args = json!({"order":[2,1,4],"reason":"contract","id":2,"steps":["schema"]});
        for bad in [
            json!(["caller"]),
            json!([""]),
            json!([]),
            json!(["schema", "schema"]),
        ] {
            let mut proposal = args.clone();
            proposal["steps"] = bad;
            assert!(store.replan(&proposal).is_err());
            assert_eq!(store.items()[0].id, 1);
            assert_eq!(store.items()[0].status, TodoStatus::InProgress);
            assert_eq!(store.last_id(), 4);
        }
        store.lock_planning(true);
        assert!(store.replan(&args).is_err());
        store.lock_planning(false);
        assert!(store.replan(&args).unwrap().contains("Next task #5"));
        assert!(store.replan(&args).is_err());
        let items = store.items();
        assert_eq!(
            items.iter().map(|t| t.id).collect::<Vec<_>>(),
            [5, 2, 1, 3, 4]
        );
        assert_eq!(items[0].parent_id, Some(2));
        assert_eq!(items[3].status, TodoStatus::Done);
        assert!(
            store
                .update(2, Some(TodoStatus::Done), None, None)
                .is_none()
        );
    }

    #[test]
    fn splitting_is_atomic_idempotent_and_orders_children_before_parent() {
        use serde_json::json;
        let store = store_with(&[
            ("contract", TodoStatus::InProgress),
            ("test", TodoStatus::Pending),
        ]);
        let split = json!({"id":1,"steps":["api","callers"]});
        for invalid in [
            json!({"id":1,"steps":["api","test"]}),
            json!({"id":1,"steps":["api","api"]}),
            json!({"id":1,"steps":["x"]}),
            json!({"id":7,"steps":["api","callers"]}),
        ] {
            assert!(store.split(&invalid).is_err());
            assert_eq!(store.last_id(), 2);
        }
        store.lock_planning(true);
        assert!(store.split(&split).is_err());
        store.lock_planning(false);
        store.split(&split).unwrap();
        assert!(store.items().iter().map(|i| i.id).eq([3, 4, 1, 2]));
        assert!(store.clear().is_none());
        assert!(store.split(&json!({"id":3,"steps":["a","b"]})).is_err());
        assert!(
            store
                .update(1, Some(TodoStatus::Done), None, None)
                .is_none()
        );
        assert!(
            store
                .replan(&json!({"reason":"early","order":[3,1,4,2]}))
                .is_err()
        );
        store
            .update(
                3,
                Some(TodoStatus::Done),
                None,
                Some(Some("evidence".into())),
            )
            .unwrap();
        store.take_dirty();
        store.split(&split).unwrap();
        assert!(!store.take_dirty());
        assert_eq!(store.items()[0].note.as_deref(), Some("evidence"));
        store.update(4, Some(TodoStatus::Done), None, None).unwrap();
        store.update(1, Some(TodoStatus::Done), None, None).unwrap();
        assert!(
            store
                .update(3, Some(TodoStatus::InProgress), None, None)
                .is_none()
        );
        let legacy: TodoItem =
            serde_json::from_value(json!({"id":1,"content":"first","status":"pending"})).unwrap();
        assert!(legacy.parent_id.is_none());
    }

    #[test]
    fn replanning_preserves_completed_positions_and_refuses_a_stale_order() {
        use serde_json::json;
        let store = store_with(&[
            ("old", TodoStatus::InProgress),
            ("keep", TodoStatus::Done),
            ("dependency", TodoStatus::Pending),
            ("check", TodoStatus::Pending),
        ]);
        store
            .update(1, None, None, Some(Some("preserve evidence".into())))
            .unwrap();
        let proposal = json!({"order":[3,1,4],"reason":"dependency must land first"});
        store.replan(&proposal).unwrap();
        let now = store.items();
        assert_eq!(now.iter().map(|i| i.id).collect::<Vec<_>>(), [3, 2, 1, 4]);
        assert_eq!(now[1].status, TodoStatus::Done);
        assert_eq!(now[2].note.as_deref(), Some("preserve evidence"));
        assert_eq!(now[2].status, TodoStatus::Pending);
        assert!(store.take_dirty());
        store.replan(&proposal).unwrap();
        assert!(!store.take_dirty());
        for invalid in [
            json!([3, 1, 1]),
            json!([3, 2, 4]),
            json!([4, 3]),
            json!([1, 0, 3]),
        ] {
            assert!(
                store
                    .replan(&json!({"order":invalid,"reason":"test"}))
                    .is_err()
            );
        }
        assert!(!store.take_dirty());
        store.add("new".to_string());
        assert!(store.replan(&proposal).is_err());
        store.lock_planning(true);
        assert!(
            store
                .replan(&json!({"order":[3,1,4,5],"reason":"test"}))
                .is_err()
        );
    }

    #[tokio::test]
    async fn plans_are_atomic_retryable_and_preserve_existing_evidence() {
        use serde_json::json;
        let store = store_with(&[("existing", TodoStatus::Done)]);
        store
            .update(1, None, None, Some(Some("evidence".into())))
            .unwrap();
        let tool = TodoTool::new(store.clone());
        let plan =
            json!({"action":"plan","steps":[" existing ","change callers"],"check":"run tests"});
        assert!(!tool.execute(plan.clone()).await.unwrap().is_error);
        assert!(store.take_dirty());
        assert!(!tool.execute(plan).await.unwrap().is_error);
        assert!(!store.take_dirty());
        let items = store.items();
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].note.as_deref(), Some("evidence"));
        assert_eq!(items[0].status, TodoStatus::Done);
        assert_eq!((items[1].id, items[2].id), (2, 3));
        assert_eq!(items[2].content, "run tests");
        for bad in [
            json!({"action":"plan","steps":["new"]}),
            json!({"action":"plan","steps":["new","new"],"check":"verify"}),
            json!({"action":"plan","steps":["new",""],"check":"verify"}),
            json!({"action":"plan","steps":["new"],"check":"new"}),
        ] {
            assert!(tool.execute(bad).await.unwrap().is_error);
        }
        store.lock_planning(true);
        assert!(
            tool.execute(json!({"action":"plan","steps":["new"],"check":"verify"}))
                .await
                .unwrap()
                .is_error
        );
        assert_eq!(store.last_id(), 3);
        assert!(!store.take_dirty());
    }

    #[test]
    fn test_store_crud_and_dirty() {
        let store = TodoStore::new();
        assert!(!store.take_dirty());
        assert!(!store.has_open());

        let a = store.add("first".into());
        let b = store.add("second".into());
        assert_eq!((a.id, b.id), (1, 2));
        assert!(store.take_dirty()); // add 置脏
        assert!(!store.take_dirty()); // 取走后清零

        store
            .update(b.id, Some(TodoStatus::InProgress), None, None)
            .unwrap();
        assert!(store.take_dirty());
        assert!(store.has_open());

        store
            .update(
                a.id,
                Some(TodoStatus::Done),
                None,
                Some(Some("done early".into())),
            )
            .unwrap();
        store
            .update(b.id, Some(TodoStatus::Done), None, None)
            .unwrap();
        assert!(!store.has_open());

        // 不存在的 id
        assert!(
            store
                .update(99, Some(TodoStatus::Done), None, None)
                .is_none()
        );

        // 整体替换（resume 语义）
        store.replace(vec![TodoItem {
            parent_id: None,
            id: 1,
            content: "resumed".into(),
            status: TodoStatus::Pending,
            note: None,
        }]);
        assert!(store.has_open());
        assert_eq!(store.items().len(), 1);
    }

    #[test]
    fn test_todo_section_rendering() {
        assert!(todo_section(&[]).is_none());
        let store = store_with(&[
            ("setup project", TodoStatus::Done),
            ("implement parser", TodoStatus::InProgress),
            ("write tests", TodoStatus::Pending),
        ]);
        let section = todo_section(&store.items()).unwrap();
        assert!(section.starts_with("## Task list"), "{section}");
        assert!(section.contains("[x] 1. setup project"), "{section}");
        assert!(section.contains("[~] 2. implement parser"), "{section}");
        assert!(section.contains("[ ] 3. write tests"), "{section}");
    }

    #[tokio::test]
    async fn test_todo_tool_actions() {
        let store = Arc::new(TodoStore::new());
        let tool = TodoTool::new(store.clone());

        // add
        let out = tool
            .execute(serde_json::json!({"action": "add", "content": "refactor module"}))
            .await
            .unwrap();
        assert!(!out.is_error);
        assert!(
            out.content.contains("added task #1: refactor module"),
            "{}",
            out.content
        );
        assert!(out.content.contains("[ ] 1. refactor module"));

        // update 状态
        let out = tool
            .execute(serde_json::json!({"action": "update", "id": 1, "status": "in_progress", "note": "wip"}))
            .await
            .unwrap();
        assert!(!out.is_error);
        assert!(
            out.content.contains("[~] 1. refactor module — wip"),
            "{}",
            out.content
        );

        // list
        let out = tool
            .execute(serde_json::json!({"action": "list"}))
            .await
            .unwrap();
        assert!(out.content.contains("[~] 1. refactor module — wip"));

        // 错误路径：非法状态 / 未知 id / 空 content / 未知 action
        let out = tool
            .execute(serde_json::json!({"action": "update", "id": 1, "status": "bogus"}))
            .await
            .unwrap();
        assert!(out.is_error);
        let out = tool
            .execute(serde_json::json!({"action": "update", "id": 42, "status": "done"}))
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("no task with id 42"));
        let out = tool
            .execute(serde_json::json!({"action": "add", "content": "  "}))
            .await
            .unwrap();
        assert!(out.is_error);
        let out = tool
            .execute(serde_json::json!({"action": "destroy"}))
            .await
            .unwrap();
        assert!(out.is_error);

        // clear
        let out = tool
            .execute(serde_json::json!({"action": "clear"}))
            .await
            .unwrap();
        assert!(!out.is_error);
        assert!(out.content.contains("cleared 1 task"));
        assert!(!store.has_open());
    }
}
