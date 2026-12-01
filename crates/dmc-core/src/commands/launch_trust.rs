//! 自定义 Java/JVM 启动审批及桌面单版本指纹记忆。

use super::{check_cancel, DispatchChannel, Invocation};
use crate::storage::launch_trust::{runtime_fingerprint_sha256, trust_key};
use crate::{DmcError, DmcResult, ErrorCode, InstanceConfig, JavaMode, RiskLevel};

pub(super) async fn authorize_runtime(
    ctx: &Invocation<'_>,
    instance: &InstanceConfig,
    toml_fingerprint: &str,
) -> DmcResult<()> {
    let runtime = &instance.runtime;
    let core = ctx.core();
    let desktop_trust = if ctx.dispatcher.channel == DispatchChannel::DesktopUi {
        let key = trust_key(core.paths()?, &instance.id);
        let digest = runtime_fingerprint_sha256(runtime);
        if core.db()?.get(&key)?.as_deref() == Some(&digest) {
            return Ok(());
        }
        Some((key, digest))
    } else {
        None
    };
    let java_label = if runtime.java_mode == JavaMode::Custom {
        runtime.java_path.as_str()
    } else {
        "auto"
    };
    let args_label = if runtime.extra_jvm_args.is_empty() {
        "(none)".to_owned()
    } else {
        runtime.extra_jvm_args.join(" ")
    };
    let target = format!(
        "{} | java={} | extra_jvm_args={}",
        instance.id, java_label, args_label
    );
    ctx.authorize(
        RiskLevel::Critical,
        &target,
        "使用自定义 Java 或 JVM 参数启动游戏。",
    )
    .await?;
    if let Some((key, digest)) = desktop_trust {
        // 删除与记忆写入使用同一把实例锁，审批期间配置漂移则要求重新发起。
        let _guard = core.instance_locks().acquire(&instance.id).await?;
        let (_, current) = core
            .load_instance_with_fingerprint_async(&instance.id)
            .await?;
        check_cancel(&ctx.cancel)?;
        if current != toml_fingerprint {
            return Err(DmcError::new(
                ErrorCode::CloneBaseConflict,
                "审批期间版本配置已变更。",
            ));
        }
        core.db()?.set_with_ttl(&key, &digest, None)?;
    }
    Ok(())
}
