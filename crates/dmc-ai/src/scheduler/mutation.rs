//! 从核心提交结果构造撤回凭据，遇到无法归属的修订时封闭撤回。

use std::collections::{BTreeMap, BTreeSet};

use dmc_core::content::mods::ModMutationResult;
use dmc_core::mc::clones::CloneApplyOutcome;
use dmc_core::storage::WorkspaceWriteOutcome;
use dmc_core::{AppCore, DmcResult};

use crate::undo::{actual_fingerprint, TurnUndoTracker};

/// 归属一次正式实例改动的撤回记录。
pub(crate) struct Receipt {
    pub(super) instance_id: String,
    snapshot_id: String,
    before_rev: u64,
    after_rev: u64,
    fingerprints: BTreeMap<String, Option<String>>,
    interrupted: bool,
    before: BTreeMap<String, Option<String>>,
}

impl Receipt {
    pub(super) fn new(
        instance: &str,
        snapshot: String,
        before_rev: u64,
        after_rev: u64,
        fingerprints: BTreeMap<String, Option<String>>,
    ) -> Self {
        Self {
            instance_id: instance.to_owned(),
            snapshot_id: snapshot,
            before_rev,
            after_rev,
            fingerprints,
            interrupted: false,
            before: BTreeMap::new(),
        }
    }

    pub(super) fn from_apply(instance: &str, change: &CloneApplyOutcome) -> Self {
        Self::new(
            instance,
            change.snapshot_id.clone(),
            change.before_rev,
            change.after_rev,
            change.target_fingerprints.clone(),
        )
    }

    pub(super) fn from_mod(
        instance: &str,
        change: &ModMutationResult,
        expected: BTreeMap<String, Option<String>>,
    ) -> Option<Self> {
        let snapshot = change.pre_snapshot_id.clone()?;
        let mut receipt = Self::new(
            instance,
            snapshot,
            change.mutation_rev.saturating_sub(1),
            change.mutation_rev,
            expected,
        );
        receipt.interrupted = change
            .changed_paths
            .iter()
            .any(|path| !receipt.fingerprints.contains_key(path));
        Some(receipt)
    }

    pub(crate) fn record(self, tracker: &mut TurnUndoTracker) {
        let external_edit = tracker.turn_ref(&self.instance_id).is_some_and(|anchor| {
            self.before.iter().any(|(path, previous)| {
                anchor
                    .target_fingerprints
                    .get(path)
                    .is_some_and(|known| known != previous)
            })
        });
        let outside_snapshot = self.fingerprints.keys().any(|path| {
            !matches!(
                path.as_str(),
                "options.txt" | "instance.toml" | ".dmc/PROJECT.md"
            ) && ![
                "mods/",
                "config/",
                "defaultconfigs/",
                "kubejs/",
                "datapacks/",
                "resourcepacks/",
                "shaderpacks/",
            ]
            .iter()
            .any(|prefix| path.starts_with(prefix))
        });
        tracker.record_ai_mutation(
            &self.snapshot_id,
            &self.instance_id,
            self.before_rev,
            self.after_rev,
            self.fingerprints,
        );
        if self.interrupted || external_edit || outside_snapshot {
            tracker.interrupt(&self.instance_id);
        }
    }

    pub(super) fn with_before(mut self, before: BTreeMap<String, Option<String>>) -> Self {
        self.before = before;
        self
    }

    pub(super) fn interrupted(mut self) -> Self {
        self.interrupted = true;
        self
    }
}

/// 用于和核心工作区编辑结果配对的写前观察。
pub(super) struct WorkspaceBefore {
    revision: u64,
    snapshots: BTreeSet<String>,
}

impl WorkspaceBefore {
    pub(super) async fn capture(core: &AppCore, instance: &str) -> DmcResult<Self> {
        Ok(Self {
            revision: core.load_instance(instance)?.mutation_rev,
            snapshots: core
                .list_instance_snapshots(instance)
                .await?
                .into_iter()
                .map(|snap| snap.snapshot_id)
                .collect(),
        })
    }

    pub(super) async fn receipt(
        self,
        core: &AppCore,
        instance: &str,
        rel: &str,
        result: &WorkspaceWriteOutcome,
    ) -> Option<Receipt> {
        if result.before_sha256.as_deref() == Some(&result.after_sha256) {
            return None;
        }
        let expected = self.revision.saturating_add(1);
        let mut snapshots = core
            .list_instance_snapshots(instance)
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|snap| {
                snap.base_rev == self.revision
                    && snap.op_kind == "workspace_edit"
                    && !self.snapshots.contains(&snap.snapshot_id)
            });
        let snapshot = snapshots.next().map(|snap| snap.snapshot_id);
        let mut receipt = Receipt::new(
            instance,
            snapshot.clone().unwrap_or_default(),
            self.revision,
            expected,
            BTreeMap::from([(rel.to_owned(), Some(result.after_sha256.clone()))]),
        );
        let current = core
            .load_instance(instance)
            .ok()
            .map(|config| config.mutation_rev);
        let fingerprint = core
            .instance_dir(instance)
            .ok()
            .and_then(|root| actual_fingerprint(&root, rel).ok().flatten());
        receipt.interrupted = snapshot.is_none()
            || snapshots.next().is_some()
            || current != Some(expected)
            || fingerprint.as_deref() != Some(&result.after_sha256);
        Some(receipt.with_before(BTreeMap::from([(
            rel.to_owned(),
            result.before_sha256.clone(),
        )])))
    }
}
