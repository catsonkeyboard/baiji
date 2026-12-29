//! A token pool shared by sibling runtimes. Reserve before opening a stream,
//! reconcile actual usage once, and release outstanding holds on cancellation.
use super::RunError;
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

#[derive(Default, Debug)]
struct State {
    spent: u64,
    held: u64,
}

#[derive(Debug, Default)]
pub(crate) struct Pool {
    pub cap: u64,
    state: Mutex<State>,
    changed: Notify,
}

impl Pool {
    pub fn new(cap: u64) -> Arc<Self> {
        Arc::new(Self {
            cap,
            ..Self::default()
        })
    }

    pub fn usage(&self) -> (u64, u64, u64) {
        let state = self.state.lock().unwrap();
        (self.cap, state.spent, state.held)
    }

    /// A sibling may finish below its reservation. Wait for reconciliation
    /// instead of rejecting a request solely because another stream is open.
    pub(super) async fn reserve(
        self: &Arc<Self>,
        input: u64,
        max: u32,
    ) -> Result<Reservation, RunError> {
        if max == 0 {
            return Err(RunError::TokenLimit(self.cap));
        }
        loop {
            let changed = self.changed.notified();
            {
                let mut state = self.state.lock().unwrap();
                let remaining = self.cap.saturating_sub(state.spent);
                if remaining <= input {
                    return Err(RunError::TokenLimit(self.cap));
                }
                let room = remaining.saturating_sub(state.held).saturating_sub(input);
                let output = room.min(u64::from(max)) as u32;
                if output > 0 && (output == max || state.held == 0) {
                    let held = input + u64::from(output);
                    state.held += held;
                    return Ok(Reservation {
                        pool: self.clone(),
                        held,
                        output,
                    });
                }
            }
            changed.await;
        }
    }
}

pub(super) struct Reservation {
    pool: Arc<Pool>,
    held: u64,
    pub output: u32,
}

impl Reservation {
    pub fn settle(mut self, tokens: u64) -> Result<(), RunError> {
        let mut state = self.pool.state.lock().unwrap();
        state.spent = state.spent.saturating_add(tokens);
        state.held -= self.held;
        self.held = 0;
        let exhausted = state.spent > self.pool.cap;
        drop(state);
        self.pool.changed.notify_waiters();
        if exhausted {
            Err(RunError::TokenLimit(self.pool.cap))
        } else {
            Ok(())
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if self.held > 0 {
            self.pool.state.lock().unwrap().held -= self.held;
            self.pool.changed.notify_waiters();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn siblings_wait_for_reconciliation_and_cancelled_streams_release_room() {
        let pool = Pool::new(100);
        let a = pool.reserve(20, 50).await.unwrap();
        let b = pool.reserve(30, 50);
        tokio::pin!(b);
        assert!(futures::poll!(&mut b).is_pending());
        a.settle(35).unwrap();
        let b = b.await.unwrap();
        assert_eq!(b.output, 35);
        assert_eq!(pool.usage(), (100, 35, 65));
        drop(b);
        assert_eq!(pool.usage(), (100, 35, 0));
        assert!(pool.reserve(65, 10).await.is_err());
        assert!(pool.reserve(15, 50).await.unwrap().settle(66).is_err());
        assert_eq!(pool.usage(), (100, 101, 0));
    }
}
