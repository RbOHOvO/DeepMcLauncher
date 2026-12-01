//! 执行工作区编辑与模组变更，给正式版本写入保留可复核的撤回凭据。

use std::path::Path;

use dmc_core::{DmcError, DmcResult, ErrorCode};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::{
    execute::{text, Executed},
    mutation::{workspace_receipt, Receipt},
    ToolBatchScheduler,
};

impl ToolBatchScheduler {
    pub(super) async fn edit_workspace(
        &self,
        instance: &str,
        clone: Option<&str>,
        rel: &str,
        args: &Value,
        cancel: &CancellationToken,
    ) -> DmcResult<Executed> {
        let old = text(args, "old");
        let new = text(args, "new");
        if let Some(clone) = clone {
            let result = self
                .core
                .workspace_edit_clone(instance, clone, rel, old, new)
                .await
                .map_err(attach_edit_hint)?;
            return Executed::new(result, None);
        }
        let before_rev = {
            let core = std::sync::Arc::clone(&self.core);
            let instance_id = instance.to_owned();
            crate::blocking::run(move || Ok(core.load_instance(&instance_id)?.mutation_rev)).await?
        };
        if cancel.is_cancelled() {
            return Err(DmcError::cancelled("文件编辑尚未提交"));
        }
        let result = self
            .core
            .workspace_edit(instance, rel, old, new)
            .await
            .map_err(attach_edit_hint)?;
        let receipt = workspace_receipt(&self.core, instance, before_rev, rel, &result).await;
        Executed::new(result, receipt)
    }

    pub(super) async fn change_mod(
        &self,
        name: &str,
        instance: &str,
        clone: Option<&str>,
        rel: &str,
        args: &Value,
    ) -> DmcResult<Executed> {
        let file = Path::new(rel)
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| DmcError::invalid_params("无效的模组文件名"))?;
        let enable = args["enabled"].as_bool().unwrap_or_default();
        let toggle = name == "mod.toggle";
        if let Some(id) = clone {
            let result = if toggle {
                self.core
                    .toggle_clone_mod(instance, id, file, enable)
                    .await?
            } else {
                self.core.remove_clone_mod(instance, id, file).await?
            };
            return Executed::new(result, None);
        }
        let result = if toggle {
            self.core
                .toggle_instance_mod(instance, file, enable)
                .await?
        } else {
            self.core.remove_instance_mod(instance, file, false).await?
        };
        let source = result.before_fingerprints.get(rel).cloned().flatten();
        let expected = result
            .changed_paths
            .iter()
            .map(|path| {
                (
                    path.clone(),
                    if path == rel { None } else { source.clone() },
                )
            })
            .collect();
        let unverifiable =
            source.is_none() || result.before_fingerprints.len() != result.changed_paths.len();
        let receipt = Receipt::from_mod(instance, &result, expected).map(|receipt| {
            if unverifiable {
                receipt.interrupted()
            } else {
                receipt
            }
        });
        Executed::new(result, receipt)
    }
}

fn attach_edit_hint(err: DmcError) -> DmcError {
    if err.hint.is_some() {
        return err;
    }
    if matches!(err.code, ErrorCode::InvalidParams | ErrorCode::Conflict) {
        err.with_hint("先调用 workspace.read 或 workspace.search 核对准确原文片段后再编辑。")
    } else {
        err
    }
}

#[cfg(test)]
#[path = "execute_files_tests.rs"]
mod tests;
