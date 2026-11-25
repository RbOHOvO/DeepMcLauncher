//! 在会话所有权约束下复制分叉所引用的外置产物。

use std::collections::BTreeSet;
use std::io;
use ulid::Ulid;

use super::{id, lock, valid_artifact_id, ArtifactStore, ARTIFACT_MAX_TOTAL_BYTES};
use crate::{DmcError, DmcResult, ErrorCode};

impl ArtifactStore {
    /// 只复制源会话拥有的指定产物，返回实际复制的 ID。
    pub fn clone_artifacts_for_fork(
        &self,
        from_session_id: &str,
        to_session_id: &str,
        artifact_ids: &[String],
    ) -> DmcResult<Vec<String>> {
        let (from, to) = (id(from_session_id)?, id(to_session_id)?);
        if from.eq_ignore_ascii_case(to) {
            return Err(DmcError::invalid_params("分叉会话必须是独立会话。"));
        }
        if !artifact_ids.iter().all(|id| valid_artifact_id(id)) {
            return Err(DmcError::invalid_params("无效的产物 ID。"));
        }
        let _guard = lock()?;
        let mut copied = Vec::new();
        let mut seen = BTreeSet::new();
        for artifact in artifact_ids.iter().filter(|id| seen.insert(*id)) {
            let source = match self.open_artifact(from, artifact) {
                Err(err) if err.code == ErrorCode::NotFound => continue,
                result => result?,
            };
            let session = self.ensure_session(to)?;
            let name = format!("{artifact}.txt");
            if session.has_file(&name)? {
                continue;
            }
            let temp = format!(".fork-{}.tmp", Ulid::new());
            let mut output = session.create_temp(&temp)?;
            let result = (|| {
                use std::io::Read;
                if io::copy(&mut source.take(ARTIFACT_MAX_TOTAL_BYTES + 1), &mut output)?
                    > ARTIFACT_MAX_TOTAL_BYTES
                {
                    return Err(DmcError::invalid_params("单个产物超过存储容量上限。"));
                }
                output.sync_all()?;
                drop(output);
                session.publish(&temp, &name)
            })();
            if result.is_err() {
                let _ = session.unlink(&temp);
            }
            result?;
            copied.push(artifact.clone());
        }
        Ok(copied)
    }
}
