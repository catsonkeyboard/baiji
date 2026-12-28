//! 会话模型与分支树

use baiji_ai::Message;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

use crate::todo::TodoItem;

/// 会话元信息（JSONL 首条 Started 记录）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionMeta {
    pub id: String,
    /// 分叉来源会话（根会话为 None）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    /// 创建时间（RFC 3339）
    pub created_at: String,
    /// 标题（取首条用户消息摘要）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// 所属项目（project_key = 目录名 + 路径哈希；旧会话为 None）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

impl SessionMeta {
    /// 旧会话没有项目键，沿用当前工作区。已标记的会话只允许在原项目执行。
    pub fn check_project(&self, workspace: Option<&str>) -> anyhow::Result<()> {
        if let (Some(owner), Some(current)) = (self.project.as_deref(), workspace) {
            anyhow::ensure!(
                owner == current,
                "session belongs to project '{owner}', current workspace is '{current}'; open it from its original directory"
            );
        }
        Ok(())
    }
}

/// 按项目分组：Some(key) 组按组内最新会话时间降序；None（旧会话，未记录
/// 项目）固定在最后。组内保持传入顺序（调用方自行排树）。
pub fn group_by_project(metas: Vec<SessionMeta>) -> Vec<(Option<String>, Vec<SessionMeta>)> {
    let mut groups: Vec<(Option<String>, Vec<SessionMeta>)> = Vec::new();
    let mut indices = HashMap::new();
    for meta in metas {
        let index = *indices.entry(meta.project.clone()).or_insert_with(|| {
            groups.push((meta.project.clone(), Vec::new()));
            groups.len() - 1
        });
        groups[index].1.push(meta);
    }
    groups.sort_by_cached_key(|(project, items)| {
        let latest = items
            .iter()
            .map(|m| m.created_at.as_str())
            .max()
            .unwrap_or_default();
        (project.is_none(), std::cmp::Reverse(latest.to_owned()))
    });
    groups
}

/// 会话 = 元信息 + 对话历史（不含 runtime 注入的 system prompt）
#[derive(Debug, Clone)]
pub struct Session {
    pub meta: SessionMeta,
    pub messages: Vec<Message>,
    /// 任务清单（Record::Todo 重放的最终状态；运行期内存态由 harness 维护）
    pub todos: Vec<TodoItem>,
}

impl Session {
    pub fn new(parent_id: Option<String>) -> Self {
        Self {
            meta: SessionMeta {
                id: new_session_id(),
                parent_id,
                created_at: crate::utc_timestamp(time::OffsetDateTime::now_utc()),
                title: None,
                project: None,
            },
            messages: Vec::new(),
            todos: Vec::new(),
        }
    }

    /// 首条用户消息的前 60 字符作为标题
    pub fn derive_title(&mut self) {
        if self.meta.title.is_none() {
            self.meta.title = self
                .messages
                .iter()
                .find(|m| m.role == baiji_ai::Role::User)
                .map(|m| title_from(&m.content));
        }
    }
}

/// 用户消息 → 标题：单行、前 60 字符
pub fn title_from(content: &str) -> String {
    let content = ["Pursue this goal: ", "Draft the specification for: "]
        .into_iter()
        .find_map(|p| content.strip_prefix(p))
        .unwrap_or(content);
    let flat = content.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut title: String = flat.chars().take(60).collect();
    if flat.chars().count() > 60 {
        title.push('…');
    }
    title
}

/// 生成会话 ID：时间戳 + 随机后缀
pub fn new_session_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let ts = time::OffsetDateTime::now_utc()
        .format(time::macros::format_description!(
            "[year][month][day]_[hour][minute][second]"
        ))
        .expect("UTC session timestamp");
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let noise = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    format!("sess_{ts}_{:04x}{:04x}", n & 0xffff, noise & 0xffff)
}

/// 会话元信息的只读索引。父节点缺失或成环时只调整索引，不改原始记录。
#[derive(Debug, Default)]
pub struct SessionTree {
    metas: Vec<SessionMeta>,
    by_id: HashMap<String, usize>,
    parents: Vec<Option<usize>>,
    children: Vec<Vec<usize>>,
    roots: Vec<usize>,
}

impl SessionTree {
    pub fn from_metas(metas: Vec<SessionMeta>) -> Self {
        Self::with_pins(metas, |_| false)
    }

    /// 置顶分支只在视图中提升为根，不改变原始分叉关系。
    pub fn with_pins(metas: Vec<SessionMeta>, pinned: impl Fn(&str) -> bool) -> Self {
        let mut by_id = HashMap::with_capacity(metas.len());
        for (index, meta) in metas.iter().enumerate() {
            by_id.entry(meta.id.clone()).or_insert(index);
        }
        let mut parents: Vec<_> = metas
            .iter()
            .map(|m| m.parent_id.as_ref().and_then(|id| by_id.get(id).copied()))
            .collect();
        Self::break_cycles(&mut parents);
        for (meta, parent) in metas.iter().zip(&mut parents) {
            if pinned(&meta.id) {
                *parent = None;
            }
        }
        let mut children = vec![Vec::new(); metas.len()];
        let mut roots = Vec::new();
        for (index, parent) in parents.iter().enumerate() {
            // 同一 ID 只展示一次，保持第一次出现的记录。
            if by_id[&metas[index].id] != index {
                continue;
            }
            match parent {
                Some(p) => children[*p].push(index),
                None => roots.push(index),
            }
        }
        roots.sort_by_key(|&i| {
            (
                !pinned(&metas[i].id),
                std::cmp::Reverse(&metas[i].created_at),
            )
        });
        for group in &mut children {
            group.sort_by(|&a, &b| metas[a].created_at.cmp(&metas[b].created_at));
        }
        Self {
            metas,
            by_id,
            parents,
            children,
            roots,
        }
    }

    /// 每个节点至多一个父节点。沿未访问的链向上走，碰到本链已访问的节点就将它作为根。
    fn break_cycles(parents: &mut [Option<usize>]) {
        #[derive(Clone, Copy)]
        enum Visit {
            New,
            Visiting,
            Done,
        }
        let mut state = vec![Visit::New; parents.len()];
        let mut path = Vec::new();
        for seed in 0..parents.len() {
            let mut next = Some(seed);
            while let Some(index) = next {
                match state[index] {
                    Visit::Done => break,
                    Visit::Visiting => {
                        parents[index] = None;
                        break;
                    }
                    Visit::New => {
                        state[index] = Visit::Visiting;
                        path.push(index);
                        next = parents[index];
                    }
                }
            }
            for index in path.drain(..) {
                state[index] = Visit::Done;
            }
        }
    }

    pub fn all(&self) -> &[SessionMeta] {
        &self.metas
    }

    pub fn roots(&self) -> Vec<&SessionMeta> {
        self.roots.iter().map(|&i| &self.metas[i]).collect()
    }

    pub fn children_of(&self, id: &str) -> Vec<&SessionMeta> {
        let Some(&index) = self.by_id.get(id) else {
            return Vec::new();
        };
        self.children[index]
            .iter()
            .map(|&i| &self.metas[i])
            .collect()
    }

    fn order(&self) -> Vec<(usize, usize)> {
        let mut stack: Vec<_> = self.roots.iter().rev().map(|&i| (0, i)).collect();
        let mut out = Vec::with_capacity(self.by_id.len());
        while let Some((depth, index)) = stack.pop() {
            out.push((depth, index));
            stack.extend(
                self.children[index]
                    .iter()
                    .rev()
                    .map(|&child| (depth + 1, child)),
            );
        }
        out
    }

    /// 深度优先，根按创建时间降序，子节点升序。极深分叉也不依赖递归栈。
    pub fn flattened(&self) -> Vec<(usize, &SessionMeta)> {
        self.order()
            .into_iter()
            .map(|(depth, i)| (depth, &self.metas[i]))
            .collect()
    }

    /// 列表调用方直接接管元信息，避免将完整的标题和项目键再克隆一次。
    pub fn into_flattened(self) -> Vec<(usize, SessionMeta)> {
        let order = self.order();
        let mut items: Vec<_> = self.metas.into_iter().map(Some).collect();
        order
            .into_iter()
            .map(|(depth, i)| (depth, items[i].take().expect("one entry per session")))
            .collect()
    }

    pub fn ancestry(&self, id: &str) -> Vec<&SessionMeta> {
        let mut chain = Vec::new();
        let mut current = self.by_id.get(id).copied();
        while let Some(index) = current {
            chain.push(&self.metas[index]);
            current = self.parents[index];
        }
        chain.reverse();
        chain
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_group_by_project_orders_and_pins_legacy() {
        let meta = |id: &str, project: Option<&str>, created: &str| SessionMeta {
            id: id.into(),
            parent_id: None,
            created_at: created.into(),
            title: None,
            project: project.map(str::to_string),
        };
        let metas = vec![
            meta("legacy1", None, "2026-01-05T10:00:00+00:00"),
            meta("a-old", Some("alpha-1111"), "2026-01-01T10:00:00+00:00"),
            meta("legacy2", None, "2026-03-01T10:00:00+00:00"),
            meta("beta-new", Some("beta-2222"), "2026-04-01T10:00:00+00:00"),
            meta("a-new", Some("alpha-1111"), "2026-02-01T10:00:00+00:00"),
        ];
        let groups = group_by_project(metas);
        let keys: Vec<Option<String>> = groups.iter().map(|(k, _)| k.clone()).collect();
        // 最新活动的组在前(beta 4月 > alpha 2月);旧会话(None)即使更新也固定最后
        assert_eq!(
            keys,
            vec![Some("beta-2222".into()), Some("alpha-1111".into()), None]
        );
        assert_eq!(groups[1].1.len(), 2); // 组内保持传入顺序
        assert_eq!(groups[2].1.len(), 2);
    }

    #[test]
    fn test_session_id_unique_and_shaped() {
        let a = new_session_id();
        let b = new_session_id();
        assert_ne!(a, b);
        assert!(a.starts_with("sess_"));
    }

    #[test]
    fn test_derive_title() {
        assert_eq!(title_from("Pursue this goal:  启动\n验收"), "启动 验收");
        assert_eq!(title_from("Draft the specification for: CLI"), "CLI");
        let mut session = Session::new(None);
        session
            .messages
            .push(Message::user("帮我重构这个项目的模块划分结构 blah"));
        session.derive_title();
        let title = session.meta.title.clone().unwrap();
        assert!(title.starts_with("帮我重构"));
    }

    #[test]
    fn parent_cycles_remain_visible_and_do_not_change_original_metadata() {
        let meta = |id: &str, parent: &str| SessionMeta {
            id: id.into(),
            parent_id: Some(parent.into()),
            project: None,
            title: None,
            created_at: id.into(),
        };
        let data = vec![
            meta("a", "b"),
            meta("b", "a"),
            meta("child", "b"),
            meta("self", "self"),
        ];
        let tree = SessionTree::from_metas(data.clone());
        let rows = tree.flattened();
        assert_eq!(rows.len(), data.len());
        assert_eq!(tree.all(), data);
        assert_eq!(tree.ancestry("self").len(), 1);
        let mut ids = rows.iter().map(|(_, m)| m.id.as_str()).collect::<Vec<_>>();
        ids.sort();
        assert_eq!(ids, ["a", "b", "child", "self"]);
        for (depth, meta) in rows {
            assert_eq!(tree.ancestry(&meta.id).len(), depth + 1);
        }
    }

    #[test]
    fn deep_forks_are_iterative_and_owned_order_matches_borrowed() {
        let count = 20_000;
        let data = (0..count)
            .rev()
            .map(|i| SessionMeta {
                id: i.to_string(),
                parent_id: (i > 0).then(|| (i - 1).to_string()),
                title: None,
                project: None,
                created_at: String::new(),
            })
            .collect();
        let tree = SessionTree::from_metas(data);
        assert_eq!(tree.ancestry(&(count - 1).to_string()).len(), count);
        assert_eq!(tree.flattened().last().unwrap().0, count - 1);
        let rows = tree.into_flattened();
        assert_eq!(rows.len(), count);
        assert!(
            rows.into_iter()
                .enumerate()
                .all(|(i, (depth, m))| i == depth && m.id == i.to_string())
        );
    }

    #[test]
    fn test_session_tree_relationships() {
        let root = SessionMeta {
            id: "s1".into(),
            parent_id: None,
            created_at: "t".into(),
            title: None,
            project: None,
        };
        let child = SessionMeta {
            id: "s2".into(),
            parent_id: Some("s1".into()),
            created_at: "t".into(),
            title: None,
            project: None,
        };
        let grand = SessionMeta {
            id: "s3".into(),
            parent_id: Some("s2".into()),
            created_at: "t".into(),
            title: None,
            project: None,
        };
        let pinned =
            SessionTree::with_pins(vec![root.clone(), child.clone(), grand.clone()], |id| {
                id == "s2"
            });
        assert_eq!(pinned.roots()[0], &child);
        assert_eq!(pinned.roots()[0].parent_id.as_deref(), Some("s1"));
        assert_eq!(pinned.children_of("s2"), vec![&grand]);
        let tree = SessionTree::from_metas(vec![root, child.clone(), grand]);

        assert_eq!(tree.roots().len(), 1);
        assert_eq!(tree.children_of("s1"), vec![&child]);
        let ancestry: Vec<_> = tree.ancestry("s3").iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ancestry, vec!["s1", "s2", "s3"]);

        let flat: Vec<(usize, &str)> = tree
            .flattened()
            .iter()
            .map(|(d, m)| (*d, m.id.as_str()))
            .collect();
        assert_eq!(flat, vec![(0, "s1"), (1, "s2"), (2, "s3")]);
    }

    #[test]
    fn test_flattened_orders_roots_and_handles_orphans() {
        let meta = |id: &str, parent: Option<&str>, at: &str| SessionMeta {
            id: id.into(),
            parent_id: parent.map(String::from),
            created_at: at.into(),
            title: None,
            project: None,
        };
        let tree = SessionTree::from_metas(vec![
            meta("old", None, "2026-01-01"),
            meta("new", None, "2026-02-01"),
            meta("fork", Some("old"), "2026-01-02"),
            meta("orphan", Some("deleted"), "2026-03-01"),
        ]);
        let flat: Vec<(usize, &str)> = tree
            .flattened()
            .iter()
            .map(|(d, m)| (*d, m.id.as_str()))
            .collect();
        assert_eq!(
            flat,
            vec![(0, "orphan"), (0, "new"), (0, "old"), (1, "fork")]
        );
    }
}
