//! 按网络配置与凭据修订复用工作台的模型客户端和连接池。

use dmc_core::DmcResult;

use super::{context, AiWorkbench};
use crate::llm::LlmClient;

impl AiWorkbench {
    /// 复用按网络配置与凭据箱头指纹缓存的共享 `LlmClient`，保持热 HTTP/2 连接池并在代理密码旋转时重建。
    pub(crate) async fn shared_llm_client(&self) -> DmcResult<LlmClient> {
        let fingerprint = context::llm_pool_fingerprint(&self.core).await;
        {
            let guard = self.llm_pool.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((ref key, ref client)) = *guard {
                if *key == fingerprint {
                    return Ok(client.clone());
                }
            }
        }
        let fresh = LlmClient::from_net_client(
            self.core.net_client(),
            (**self.core.redactor()).clone(),
            self.core.events().clone(),
        )?
        .with_paths(self.core.paths().ok().cloned());
        let mut guard = self.llm_pool.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some((fingerprint, fresh.clone()));
        Ok(fresh)
    }
}
