//! Shared transfer budget that counts outstanding permits across limit changes.

use std::sync::Mutex;

use tokio::sync::Notify;

#[derive(Debug)]
pub(super) struct TransferGate {
    state: Mutex<State>,
    changed: Notify,
}

#[derive(Debug)]
struct State {
    limit: usize,
    active: usize,
}

impl TransferGate {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            state: Mutex::new(State { limit, active: 0 }),
            changed: Notify::new(),
        }
    }

    pub(super) fn limit(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).limit
    }

    pub(super) fn set_limit(&self, limit: usize) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.limit != limit {
            state.limit = limit;
            self.changed.notify_waiters();
        }
    }

    pub(super) async fn acquire(&self) -> TransferPermit<'_> {
        loop {
            // notify_waiters also wakes Notified futures created before the notification.
            let changed = self.changed.notified();
            {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if state.active < state.limit {
                    state.active += 1;
                    return TransferPermit(self);
                }
            }
            changed.await;
        }
    }
}

pub(super) struct TransferPermit<'a>(&'a TransferGate);

impl Drop for TransferPermit<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        state.active -= 1;
        if state.active < state.limit {
            self.0.changed.notify_waiters();
        }
    }
}
