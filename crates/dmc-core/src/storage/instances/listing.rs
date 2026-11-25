//! 容错实例目录扫描与逐项损坏诊断（Fault-tolerant `instances/` enumeration & diagnostics, A13）。

use std::fs;
use std::io;

use serde::{Deserialize, Serialize};

use super::journal::{decode, CONFIG, MAX_INSTANCE_TOML_BYTES};
use super::InstanceStore;
use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::storage::locks::validate_id;
use crate::types::InstanceConfig;

/// Diagnostic entry describing a single broken instance directory skipped during fault-tolerant listing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrokenInstanceDiagnostic {
    pub directory_name: String,
    pub error: DmcError,
}

/// Fault-tolerant instance listing containing healthy instances alongside per-directory diagnostics.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceListOutcome {
    pub instances: Vec<InstanceConfig>,
    pub broken: Vec<BrokenInstanceDiagnostic>,
}

impl InstanceStore {
    pub fn list_instances(&self) -> DmcResult<Vec<InstanceConfig>> {
        let outcome = self.list_instances_with_diagnostics()?;
        if let Some(first_broken) = outcome.broken.into_iter().next() {
            return Err(first_broken.error);
        }
        Ok(outcome.instances)
    }

    /// Fault-tolerant instance directory scan (A13):
    /// propagates root enumeration errors, ignores concurrently deleted entries (`NotFound`) and
    /// unpublished dot-directories, and isolates per-instance corruption into `broken`.
    pub fn list_instances_with_diagnostics(&self) -> DmcResult<InstanceListOutcome> {
        let base = self.base()?;
        let mut instances = Vec::new();
        let mut broken = Vec::new();

        for entry in fs::read_dir(self.paths.instances_dir())? {
            let entry = entry?;
            let file_type = match entry.file_type() {
                Ok(ft) => ft,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err.into()),
            };
            let raw_name = entry.file_name();
            let Some(id) = raw_name.to_str() else {
                broken.push(BrokenInstanceDiagnostic {
                    directory_name: raw_name.to_string_lossy().into_owned(),
                    error: DmcError::invalid_params("Non-UTF8 instance directory name"),
                });
                continue;
            };
            if id.starts_with('.') {
                continue;
            }
            if file_type.is_symlink() {
                broken.push(BrokenInstanceDiagnostic {
                    directory_name: id.to_owned(),
                    error: DmcError::sandbox_violation("Instance directory must not be a symlink"),
                });
                continue;
            }
            if !file_type.is_dir() {
                continue;
            }
            if let Err(err) = validate_id(id) {
                broken.push(BrokenInstanceDiagnostic {
                    directory_name: id.to_owned(),
                    error: err,
                });
                continue;
            }
            let dir = match base.child(id) {
                Ok(dir) => dir,
                Err(err) if err.code == ErrorCode::NotFound => continue,
                Err(err) => {
                    broken.push(BrokenInstanceDiagnostic {
                        directory_name: id.to_owned(),
                        error: err,
                    });
                    continue;
                }
            };
            match dir.read_bounded(CONFIG, MAX_INSTANCE_TOML_BYTES) {
                Ok(bytes) => match decode(&bytes, id) {
                    Ok(cfg) => instances.push(cfg),
                    Err(err) => broken.push(BrokenInstanceDiagnostic {
                        directory_name: id.to_owned(),
                        error: err,
                    }),
                },
                Err(err) if err.code == ErrorCode::NotFound => {}
                Err(err) => broken.push(BrokenInstanceDiagnostic {
                    directory_name: id.to_owned(),
                    error: err,
                }),
            }
        }

        instances.sort_by(|a, b| a.id.cmp(&b.id));
        broken.sort_by(|a, b| a.directory_name.cmp(&b.directory_name));
        Ok(InstanceListOutcome { instances, broken })
    }
}
