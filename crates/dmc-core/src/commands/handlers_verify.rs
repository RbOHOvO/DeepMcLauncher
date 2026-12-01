//! 实例核心文件完整性校验与自动修复处理器（`mc.verify_instance`）。
//!
//! 持有单实例安装守卫并委托 `mc_install_instance_with_label(..., "mc.verify_instance")` 执行全量
//! SHA-1 校验（客户端 JAR、依赖库、加载器库与可选散列资源），自动重下修复任何缺失或损坏文件。

use serde_json::{json, Value};

use crate::error::DmcResult;
use crate::storage::validate_id;

use super::handlers_install::mc_install_instance_with_label;
use super::schema_extra::VerifyInstanceParams;
use super::schema_gui::InstallInstanceParams;
use super::{check_cancel, Invocation};

/// 全量校验实例共享池核心、依赖库与资源 SHA-1 并自动修复缺失或损坏文件。
pub(super) async fn mc_verify_instance(
    ctx: Invocation<'_>,
    p: VerifyInstanceParams,
) -> DmcResult<Value> {
    check_cancel(&ctx.cancel)?;
    validate_id(&p.instance_id)?;
    let _install_guard = ctx.core().begin_instance_install(&p.instance_id)?;
    let summary = mc_install_instance_with_label(
        ctx,
        InstallInstanceParams {
            instance_id: p.instance_id.clone(),
            download_assets: p.download_assets,
        },
        "mc.verify_instance",
    )
    .await?;

    Ok(json!({
        "instance_id": p.instance_id,
        "verified_ok": true,
        "repaired_files": summary["downloaded_files"].as_u64().unwrap_or(0),
        "repaired_bytes": summary["downloaded_bytes"].as_u64().unwrap_or(0),
        "required_java_major": summary["required_java_major"],
    }))
}
