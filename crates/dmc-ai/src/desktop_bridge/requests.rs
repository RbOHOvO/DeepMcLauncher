//! 桌面命令请求的取消登记与退出清理。

use std::{collections::BTreeMap, sync::Mutex};

use dmc_core::{CallRequest, CallResponse, DmcError};
use tokio_util::sync::CancellationToken;

use super::DesktopBridge;

struct RequestGuard<'a> {
    map: &'a Mutex<BTreeMap<String, CancellationToken>>,
    id: String,
}

impl Drop for RequestGuard<'_> {
    fn drop(&mut self) {
        self.map
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .remove(&self.id);
    }
}

impl DesktopBridge {
    /// 执行桌面请求，登记可供宿主取消的唯一请求 ID。
    pub async fn invoke_desktop_with_id(
        &self,
        request_id: Option<String>,
        req: CallRequest,
    ) -> CallResponse {
        let cancel = CancellationToken::new();
        let _cancel_on_drop = cancel.clone().drop_guard();
        let _guard = if let Some(id) = request_id {
            let map = &self.in_flight_requests;
            let mut active = map.lock().unwrap_or_else(|err| err.into_inner());
            if active.contains_key(&id) {
                return CallResponse::failure(DmcError::conflict("该请求 ID 已在执行"));
            }
            active.insert(id.clone(), cancel.clone());
            Some(RequestGuard { map, id })
        } else {
            None
        };
        let call_id = _guard.as_ref().map(|g| g.id.clone());
        match self
            .invoke_desktop_with_call_id(req, cancel, call_id.as_deref())
            .await
        {
            Ok(value) => CallResponse::success(value),
            Err(error) => CallResponse::failure(error),
        }
    }

    /// 取消仍在执行的桌面请求，返回是否找到该请求。
    pub fn cancel_request(&self, request_id: &str) -> bool {
        self.in_flight_requests
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .get(request_id)
            .is_some_and(|token| {
                token.cancel();
                true
            })
    }
}
