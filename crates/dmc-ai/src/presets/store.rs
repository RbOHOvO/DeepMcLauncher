//! Bounded preset metadata, serialized revision checks and private atomic publication.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex};

use dmc_core::security::{RedactionExit, Redactor};
use dmc_core::storage::open_regular_file_nofollow;
use dmc_core::{AppCore, DmcError, DmcResult, ErrorCode};
use serde::{Deserialize, Serialize};

use super::revision::{fingerprint, EditRevision};
use super::stamp::Stamp;
use super::{builtins, codec, Preset, PresetList, PresetView, StoredPreset};
use crate::desktop_schema::{AiPresetsDeleteParams, AiPresetsUpsertParams};

const MAX_FILE: u64 = 1024 * 1024;
const RESERVED: &[&str] = &[
    "compact", "fork", "new", "mode", "effort", "model", "memory", "tools", "plugins", "undo",
];
static WRITERS: Mutex<()> = Mutex::new(());

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Builtins {
    #[serde(default)]
    pub disabled: BTreeSet<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct State {
    pub schema_version: u32,
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub builtins: Builtins,
    #[serde(default)]
    pub presets: Vec<StoredPreset>,
}

impl State {
    fn empty() -> Self {
        Self {
            schema_version: 1,
            revision: 0,
            builtins: Builtins::default(),
            presets: Vec::new(),
        }
    }

    fn view(self) -> PresetList {
        let builtins = builtins::entries().map(|entry| PresetView {
            enabled: !self.builtins.disabled.contains(&entry.preset.id),
            entry,
            builtin: true,
        });
        let custom = self.presets.into_iter().map(|entry| PresetView {
            entry,
            builtin: false,
            enabled: true,
        });
        PresetList {
            revision: self.revision,
            presets: builtins.chain(custom).collect(),
        }
    }

    fn validate(&self) -> DmcResult<()> {
        if self.schema_version != 1 || self.presets.len() > 32 {
            return Err(DmcError::invalid_params(
                "预设文件版本无效或自定义预设超过 32 个。",
            ));
        }
        let mut commands: BTreeSet<_> = RESERVED.iter().map(|cmd| cmd.to_string()).collect();
        let mut ids = BTreeSet::new();
        for builtin in builtins::entries() {
            commands.insert(builtin.preset.cmd);
            ids.insert(builtin.preset.id);
        }
        if !self.builtins.disabled.is_subset(&ids) {
            return Err(DmcError::invalid_params("停用列表包含未知内置预设。"));
        }
        for record in &self.presets {
            let p = &record.preset;
            validate(p)?;
            if !ids.insert(p.id.clone()) || !commands.insert(p.cmd.to_ascii_lowercase()) {
                return Err(DmcError::conflict("预设 ID 或斜杠指令重复或已被保留。"));
            }
        }
        Ok(())
    }
}

fn validate(p: &Preset) -> DmcResult<()> {
    let valid_slug = |s: &str| {
        !s.is_empty()
            && s.len() <= 32
            && s.as_bytes()[0].is_ascii_alphanumeric()
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    };
    if !p
        .id
        .strip_prefix("user.")
        .is_some_and(|id| valid_slug(id) && id == id.to_ascii_lowercase())
        || !valid_slug(&p.cmd)
        || p.name.trim().is_empty()
        || p.name.len() > 256
        || p.system_template.trim().is_empty()
        || p.system_template.len() > 4096
    {
        return Err(DmcError::invalid_params(
            "预设需要有效的 user.* ID、32 字符以内的 ASCII 指令、名称和 4 KiB 以内的模板。",
        ));
    }
    Ok(())
}

fn reject_secrets(p: &Preset, redactor: &Redactor) -> DmcResult<()> {
    for text in [&p.name, &p.id, &p.cmd, &p.system_template] {
        if redactor.redact_for_exit_cow(RedactionExit::SessionJsonl, text) != text.as_str() {
            return Err(DmcError::invalid_params(
                "预设包含凭据或私有路径，请先移除。",
            ));
        }
    }
    Ok(())
}

pub(crate) struct PresetStore {
    core: Arc<AppCore>,
    cached: Mutex<Option<(Stamp, Arc<PresetList>)>>,
}

impl PresetStore {
    pub fn new(core: Arc<AppCore>) -> Self {
        Self {
            core,
            cached: Mutex::default(),
        }
    }

    fn open(&self) -> DmcResult<Option<(File, u64)>> {
        let path = self.core.paths()?.app_dir.join("presets.toml");
        match open_regular_file_nofollow(&path) {
            Ok(open) => Ok(Some(open)),
            Err(error) if error.code == ErrorCode::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn read_bytes(file: &File, len: u64) -> DmcResult<String> {
        if len > MAX_FILE {
            return Err(DmcError::invalid_params("预设文件过大。"));
        }
        let mut bytes = String::with_capacity(len as usize);
        file.take(MAX_FILE + 1).read_to_string(&mut bytes)?;
        if bytes.len() > MAX_FILE as usize {
            return Err(DmcError::invalid_params("预设文件过大。"));
        }
        Ok(bytes)
    }

    fn state(
        &self,
        file: &File,
        len: u64,
        binding: &mut EditRevision,
    ) -> DmcResult<(State, String)> {
        let bytes = Self::read_bytes(file, len)?;
        let sha = fingerprint(&bytes);
        let mut state = codec::decode(&bytes)?;
        state.validate()?;
        state.revision = binding.bind(&self.core, &sha, state.revision)?;
        Ok((state, sha))
    }

    pub fn list(&self) -> DmcResult<Arc<PresetList>> {
        static BUILTINS: LazyLock<Arc<PresetList>> =
            LazyLock::new(|| Arc::new(State::empty().view()));
        let _writer = WRITERS.lock().unwrap_or_else(|e| e.into_inner());
        let Some((file, len)) = self.open()? else {
            return Ok(Arc::clone(&BUILTINS));
        };
        let mut binding = EditRevision::load(&self.core)?;
        let before = Stamp::read(&file);
        if let Some(stamp) = &before {
            let cached = self.cached.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((_, view)) = cached
                .as_ref()
                .filter(|(old, view)| old == stamp && view.revision == binding.revision)
            {
                return Ok(Arc::clone(view));
            }
        }
        let (state, _) = self.state(&file, len, &mut binding)?;
        let view = Arc::new(state.view());
        // Publish the parsed view only if the same open file stayed stable during the read.
        if let Some(stamp) = before {
            if Stamp::read(&file).as_ref() == Some(&stamp) {
                *self.cached.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some((stamp, view.clone()));
            }
        }
        Ok(view)
    }

    fn edit(
        &self,
        expected: u64,
        f: impl FnOnce(&mut State) -> DmcResult<()>,
    ) -> DmcResult<PresetList> {
        // The desktop owns AppLock for this AppDir. Hold the in-process writer lock from
        // reading the revision through publishing the replacement for concurrent IPC callers.
        let _guard = WRITERS.lock().unwrap_or_else(|poison| poison.into_inner());
        let dir = &self.core.paths()?.app_dir;
        let mut binding = EditRevision::load(&self.core)?;
        let (mut state, original_sha) = match self.open()? {
            Some((file, len)) => {
                let (state, sha) = self.state(&file, len, &mut binding)?;
                (state, Some(sha))
            }
            None => (State::empty(), None),
        };
        if expected != state.revision {
            return Err(DmcError::conflict("预设列表已更新，请重新载入。"));
        }
        state.revision = binding.next()?;
        f(&mut state)?;
        state.validate()?;
        for record in &state.presets {
            reject_secrets(&record.preset, self.core.redactor())?;
        }
        let bytes = codec::encode(&state)?;
        publish(dir, &bytes, || {
            // Reserve the new binding before publication. A crash here can skip a token,
            // but can never bind the previous bytes to a stale editor's token.
            binding.bind(&self.core, &fingerprint(&bytes), state.revision)?;
            let latest = self
                .open()?
                .map(|(file, len)| Ok::<_, DmcError>(fingerprint(&Self::read_bytes(&file, len)?)))
                .transpose()?;
            if latest != original_sha {
                return Err(DmcError::conflict("保存期间预设文件已被编辑，请重新载入。"));
            }
            Ok(())
        })?;
        Ok(state.view())
    }

    pub fn upsert(&self, params: AiPresetsUpsertParams) -> DmcResult<PresetList> {
        match params {
            AiPresetsUpsertParams::Custom {
                expected_revision,
                preset,
            } => self.edit(expected_revision, |state| {
                let slot = state.presets.iter_mut().find(|p| p.preset.id == preset.id);
                let new = StoredPreset {
                    preset,
                    template_revision: state.revision,
                };
                if let Some(slot) = slot {
                    *slot = new;
                } else {
                    state.presets.push(new);
                }
                Ok(())
            }),
            AiPresetsUpsertParams::Builtin {
                expected_revision,
                id,
                enabled,
            } => self.edit(expected_revision, |state| {
                if !builtins::entries().any(|entry| entry.preset.id == id) {
                    return Err(DmcError::not_found("未知内置预设。"));
                }
                if enabled {
                    state.builtins.disabled.remove(&id);
                } else {
                    state.builtins.disabled.insert(id);
                }
                Ok(())
            }),
        }
    }

    pub fn delete(&self, params: AiPresetsDeleteParams) -> DmcResult<PresetList> {
        self.edit(params.expected_revision, |state| {
            let index = state
                .presets
                .iter()
                .position(|record| record.preset.id == params.id)
                .ok_or_else(|| DmcError::not_found("找不到待删除的自定义预设。"))?;
            state.presets.remove(index);
            Ok(())
        })
    }
}

fn publish(dir: &Path, bytes: &str, verify: impl FnOnce() -> DmcResult<()>) -> DmcResult<()> {
    let path = dir.join("presets.toml");
    let tmp = dir.join(format!(".presets-{}.tmp", ulid::Ulid::new()));
    let mut file = create_private(&tmp)?;
    let result = (|| -> DmcResult<()> {
        file.write_all(bytes.as_bytes())?;
        file.sync_all()?;
        drop(file);
        verify()?;
        fs::rename(&tmp, path)?;
        #[cfg(unix)]
        File::open(dir)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(unix)]
fn create_private(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(windows)]
use super::windows::create_private;
