//! 多请求客户端的运行登记表。登记、取消和终结在同一临界区排序，锁内没有 await。
//! 每个租约只负责它登记的那次运行。异常退出也会自动释放会话和运行 ID。
use crate::RunControl;
use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::task::JoinHandle;

type Runs = Mutex<HashMap<String, Entry>>;

struct Entry {
    session: Option<String>,
    control: Arc<RunControl>,
    task: JoinHandle<()>,
    phase: Phase,
}

#[derive(PartialEq)]
enum Phase {
    Preparing,
    Active,
    Pausing,
    Finishing,
}

#[derive(Default)]
pub struct RunManager {
    runs: Arc<Runs>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum StartError {
    DuplicateRun,
    SessionBusy,
}

pub struct RunLease {
    runs: Weak<Runs>,
    id: String,
    control: Arc<RunControl>,
}

impl RunManager {
    pub fn start<F, Fut>(
        &self,
        id: String,
        session: Option<String>,
        task: F,
    ) -> Result<(), StartError>
    where
        F: FnOnce(RunLease) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let mut runs = self.runs.lock().unwrap();
        if runs.contains_key(&id) {
            return Err(StartError::DuplicateRun);
        }
        if session.is_some() && runs.values().any(|entry| entry.session == session) {
            return Err(StartError::SessionBusy);
        }
        let control = Arc::new(RunControl::default());
        let lease = RunLease {
            runs: Arc::downgrade(&self.runs),
            id: id.clone(),
            control: control.clone(),
        };
        let task = tokio::spawn(async move { task(lease).await });
        runs.insert(
            id,
            Entry {
                session,
                control,
                task,
                phase: Phase::Preparing,
            },
        );
        Ok(())
    }

    /// 先同步入队取消响应再触发令牌，确保响应不落在终结事件后。回调不得阻塞或重入。
    pub fn cancel(&self, id: &str, acknowledge: impl FnOnce(bool)) {
        let runs = self.runs.lock().unwrap();
        let live = runs.get(id).filter(|entry| {
            entry.phase != Phase::Finishing && !entry.control.cancel.is_cancelled()
        });
        // 客户端回调异常不能污染整个登记表。释放锁后再把 panic 交回调用方。
        if let Err(panic) = catch_unwind(AssertUnwindSafe(|| acknowledge(live.is_some()))) {
            drop(runs);
            resume_unwind(panic);
        }
        if let Some(entry) = live {
            entry.control.cancel.cancel();
        }
    }

    pub fn session_busy(&self, id: &str) -> bool {
        self.runs
            .lock()
            .unwrap()
            .values()
            .any(|entry| entry.session.as_deref() == Some(id))
    }

    /// Pause is cooperative. The owner persists the checkpoint before reporting success.
    pub fn pause(&self, id: &str, acknowledge: impl FnOnce(bool)) {
        let mut runs = self.runs.lock().unwrap();
        let live = runs
            .get_mut(id)
            .filter(|e| e.phase == Phase::Active && !e.control.cancel.is_cancelled());
        if let Err(panic) = catch_unwind(AssertUnwindSafe(|| acknowledge(live.is_some()))) {
            drop(runs);
            resume_unwind(panic);
        }
        if let Some(entry) = live {
            entry.phase = Phase::Pausing;
            entry.control.cancel.cancel();
        }
    }

    pub async fn shutdown(&self, grace: Duration) {
        let entries: Vec<_> = self.runs.lock().unwrap().drain().map(|(_, e)| e).collect();
        let mut tasks = Vec::with_capacity(entries.len());
        for entry in entries {
            entry.control.cancel.cancel();
            tasks.push(entry.task);
        }
        if tokio::time::timeout(grace, futures::future::join_all(tasks.iter_mut()))
            .await
            .is_err()
        {
            for task in tasks {
                if !task.is_finished() {
                    task.abort();
                }
            }
        }
    }
}

impl RunLease {
    pub fn control(&self) -> &RunControl {
        &self.control
    }

    /// Only after the harness has recorded a checkpoint can we accept a pause.
    pub fn enable_pause(&self) {
        self.with_entry(|entry| {
            if entry.phase == Phase::Preparing {
                entry.phase = Phase::Active;
            }
        });
    }

    /// Stop accepting requests before writing the final checkpoint. EOF drains
    /// the registry, so a disconnected client never counts as an explicit stop.
    pub fn finish_intervention(&self) -> Option<crate::Intervention> {
        self.with_entry(
            |entry| match std::mem::replace(&mut entry.phase, Phase::Finishing) {
                Phase::Pausing => Some(crate::Intervention::Pause),
                Phase::Active if entry.control.cancel.is_cancelled() => {
                    Some(crate::Intervention::Stop)
                }
                _ => None,
            },
        )
        .flatten()
    }

    fn with_entry<T>(&self, f: impl FnOnce(&mut Entry) -> T) -> Option<T> {
        let runs = self.runs.upgrade()?;
        let mut runs = runs.lock().unwrap();
        runs.get_mut(&self.id)
            .filter(|e| Arc::ptr_eq(&e.control, &self.control))
            .map(f)
    }

    /// 新建会话在通知客户端前绑定。恢复会话也再检查重放出的真实 id。
    pub fn bind_session(&self, id: &str) -> Result<(), StartError> {
        let Some(runs) = self.runs.upgrade() else {
            return Ok(());
        };
        let mut runs = runs.lock().unwrap();
        if runs
            .iter()
            .any(|(key, entry)| key != &self.id && entry.session.as_deref() == Some(id))
        {
            return Err(StartError::SessionBusy);
        }
        if let Some(entry) = runs.get_mut(&self.id)
            && Arc::ptr_eq(&entry.control, &self.control)
        {
            entry.session = Some(id.to_owned());
        }
        Ok(())
    }

    /// 在释放 ID 前同步入队最后的响应或事件，回调不得阻塞或重入。
    pub fn finish(mut self, emit: impl FnOnce()) {
        if let Some(runs) = self.runs.upgrade() {
            let mut runs = runs.lock().unwrap();
            if runs
                .get(&self.id)
                .is_some_and(|entry| !Arc::ptr_eq(&entry.control, &self.control))
            {
                // 旧租约不能向已经复用的 runId 发送迟到的终结事件。
                self.runs = Weak::new();
                return;
            }
            let sent = catch_unwind(AssertUnwindSafe(emit));
            self.release(&mut runs);
            self.runs = Weak::new();
            drop(runs);
            if let Err(panic) = sent {
                resume_unwind(panic);
            }
        } else {
            emit();
        }
    }

    fn release(&self, runs: &mut HashMap<String, Entry>) {
        // shutdown 后即便复用同一 id，旧任务也不能注销新任务。
        if runs
            .get(&self.id)
            .is_some_and(|e| Arc::ptr_eq(&e.control, &self.control))
        {
            runs.remove(&self.id);
        }
    }
}

impl Drop for RunLease {
    fn drop(&mut self) {
        if let Some(runs) = self.runs.upgrade() {
            self.release(&mut runs.lock().unwrap());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::oneshot;

    #[tokio::test]
    async fn callback_panics_leave_the_registry_usable() {
        let runs = RunManager::default();
        let (ready, rx) = oneshot::channel();
        runs.start("r".into(), Some("s".into()), move |lease| async move {
            let _ = ready.send(lease);
        })
        .unwrap();
        let lease = rx.await.unwrap();
        assert!(
            catch_unwind(AssertUnwindSafe(
                || runs.cancel("r", |_| panic!("ack failed"))
            ))
            .is_err()
        );
        assert!(!lease.control().cancel.is_cancelled());
        assert!(catch_unwind(AssertUnwindSafe(|| lease.finish(|| panic!("emit failed")))).is_err());
        runs.start("r".into(), Some("s".into()), |_| async {})
            .unwrap();
        runs.shutdown(Duration::from_secs(1)).await;
    }

    #[tokio::test]
    async fn stale_lease_does_not_emit_into_reused_run_id() {
        let runs = RunManager::default();
        let (ready, rx) = oneshot::channel();
        runs.start("r".into(), None, move |lease| async move {
            let _ = ready.send(lease);
        })
        .unwrap();
        let old = rx.await.unwrap();
        runs.shutdown(Duration::from_secs(1)).await;
        let (ready, rx) = oneshot::channel();
        runs.start("r".into(), None, move |lease| async move {
            let _ = ready.send(lease);
        })
        .unwrap();
        let current = rx.await.unwrap();
        old.finish(|| panic!("sent a stale terminal event"));
        runs.cancel("r", |live| assert!(live));
        assert!(current.control().cancel.is_cancelled());
    }

    #[tokio::test]
    async fn registration_reserves_session_before_prepare_and_releases_on_drop() {
        let runs = RunManager::default();
        let (ready, rx) = oneshot::channel();
        runs.start(
            "one".into(),
            Some("session".into()),
            move |lease| async move {
                let _ = ready.send(lease);
            },
        )
        .unwrap();
        let lease = rx.await.unwrap();
        assert_eq!(
            runs.start("one".into(), None, |_| async {}),
            Err(StartError::DuplicateRun)
        );
        assert_eq!(
            runs.start("two".into(), Some("session".into()), |_| async {}),
            Err(StartError::SessionBusy)
        );
        drop(lease);
        runs.start("two".into(), Some("session".into()), |_| async {})
            .unwrap();
        runs.shutdown(Duration::from_secs(1)).await;
    }

    #[tokio::test]
    async fn cancel_ack_precedes_token_and_reuse_does_not_inherit_cancellation() {
        let runs = RunManager::default();
        let (ready, rx) = oneshot::channel();
        runs.start("r".into(), None, move |lease| async move {
            let _ = ready.send(lease);
        })
        .unwrap();
        let lease = rx.await.unwrap();
        lease.bind_session("session").unwrap();
        runs.cancel("r", |ok| {
            assert!(ok);
            assert!(!lease.control().cancel.is_cancelled());
        });
        assert!(lease.control().cancel.is_cancelled());
        runs.cancel("r", |ok| assert!(!ok));
        lease.finish(|| {});
        runs.cancel("r", |ok| assert!(!ok));
        let (ready, rx) = oneshot::channel();
        runs.start(
            "r".into(),
            Some("session".into()),
            move |lease| async move {
                let _ = ready.send(lease);
            },
        )
        .unwrap();
        assert!(!rx.await.unwrap().control().cancel.is_cancelled());
    }
}
