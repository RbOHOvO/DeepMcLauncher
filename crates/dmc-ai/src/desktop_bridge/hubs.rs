//! 桌面审批与反馈中心共享的待决请求清理守卫。

mod approval;
mod feedback;

use std::collections::BTreeMap;
use std::sync::Mutex as StdMutex;

pub use approval::{
    DesktopApprovalHub, DesktopL3ApprovalEvent, TOPIC_DESKTOP_L3_APPROVAL_REQUESTED,
};
pub use feedback::{DesktopAiFeedbackEvent, DesktopFeedbackHub, TOPIC_AI_FEEDBACK_REQUESTED};

struct PendingEntryGuard<'a, T> {
    map: &'a StdMutex<BTreeMap<String, T>>,
    id: String,
}

impl<T> Drop for PendingEntryGuard<'_, T> {
    fn drop(&mut self) {
        self.map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id);
    }
}
