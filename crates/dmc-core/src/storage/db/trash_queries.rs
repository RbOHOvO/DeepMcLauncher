//! Read and mutate trash records within the selected physical DataRoot.

use super::{AppDb, TrashEntryRecord};
use crate::DmcResult;
use rusqlite::params;
use std::{
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

#[derive(Debug)]
pub(super) struct TrashRoot {
    path: PathBuf,
    canonical: OnceLock<String>,
}

macro_rules! select_trash {
    ($tail:literal) => {
        concat!(
            "SELECT id, blob_filename, sha256, original_instance_id, original_rel_path, ",
            "size_bytes, has_remote_source, created_at FROM trash_entries ",
            $tail
        )
    };
}

impl AppDb {
    pub(in crate::storage) fn with_trash_root(&self, root: &std::path::Path) -> Self {
        if self
            .trash_root
            .as_ref()
            .is_some_and(|current| current.path == root)
        {
            return self.clone();
        }
        Self {
            trash_root: Some(Arc::new(TrashRoot {
                path: root.to_owned(),
                canonical: OnceLock::new(),
            })),
            ..self.clone()
        }
    }

    /// Initialize on first use so standalone TrashStore callers also migrate legacy blobs.
    pub(super) fn trash_scope(&self) -> DmcResult<Option<&str>> {
        let Some(root) = &self.trash_root else {
            return Ok(None);
        };
        if let Some(known) = root.canonical.get() {
            return Ok(Some(known));
        }
        let canonical = root.path.canonicalize()?;
        let key = match canonical.to_str() {
            Some(text) => text.to_owned(),
            None => format!(
                "path-bytes:{}",
                hex::encode(canonical.as_os_str().as_encoded_bytes())
            ),
        };
        self.adopt_legacy_trash(&canonical, &key)?;
        Ok(Some(root.canonical.get_or_init(|| key)))
    }

    /// Assign legacy records only when their uniquely named blob exists in this root.
    fn adopt_legacy_trash(&self, root: &Path, scope: &str) -> DmcResult<()> {
        let rows: Vec<(String, String)> = self
            .conn()?
            .prepare("SELECT id, blob_filename FROM trash_entries WHERE data_root=''")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        if rows.is_empty() {
            return Ok(());
        }
        let blobs = crate::storage::dir_handle::BoundDir::open_trusted_root(root)?
            .child("trash", false)?
            .child("blobs", false)?;
        for (id, name) in rows {
            if crate::storage::trash::valid_blob_name(&name)
                && blobs.metadata_dir().has_file(&name)?
            {
                self.conn()?.execute(
                    "UPDATE trash_entries SET data_root=?1 WHERE id=?2 AND data_root=''",
                    params![scope, id],
                )?;
            }
        }
        Ok(())
    }

    /// 登记一份已写入回收区的文件。
    pub fn insert_trash_entry(&self, record: &TrashEntryRecord) -> DmcResult<()> {
        let scope = self.trash_scope()?.unwrap_or_default();
        self.conn()?.prepare_cached(
            "INSERT INTO trash_entries (id, blob_filename, sha256, original_instance_id, original_rel_path,
             size_bytes, has_remote_source, created_at, data_root) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        )?.execute(
            params![
                record.id,
                record.blob_filename,
                record.sha256,
                record.original_instance_id,
                record.original_rel_path,
                record.size_bytes,
                record.has_remote_source,
                record.created_at,
                scope,
            ],
        )?;
        Ok(())
    }

    /// 查询具有指定指纹的最新回收记录。
    pub fn find_trash_by_sha256(&self, sha256: &str) -> DmcResult<Option<TrashEntryRecord>> {
        Ok(self.trash_by_sha256(sha256, 1)?.into_iter().next())
    }

    /// 按时间从新到旧列出回收记录。
    pub fn list_trash_entries(&self) -> DmcResult<Vec<TrashEntryRecord>> {
        self.query_trash(
            select_trash!("WHERE ?1 IS NULL OR data_root=?1 ORDER BY created_at DESC, id DESC"),
            [self.trash_scope()?],
        )
    }

    /// 返回已登记回收文件的总大小。
    pub fn total_trash_bytes(&self) -> DmcResult<u64> {
        let scope = self.trash_scope()?;
        Ok(self.conn()?.query_row(
            "SELECT COALESCE(SUM(size_bytes), 0) FROM trash_entries WHERE ?1 IS NULL OR data_root=?1",
            [scope],
            |row| row.get(0),
        )?)
    }

    /// 依次列出有远端来源、无远端来源的候选项，各组从最旧记录开始。
    pub fn list_eviction_candidates(&self) -> DmcResult<Vec<TrashEntryRecord>> {
        self.query_trash(
            select_trash!("WHERE data_root=?1 ORDER BY has_remote_source DESC, created_at ASC"),
            [self.trash_scope()?.unwrap_or_default()],
        )
    }

    /// 删除指定 ID 的回收记录，并返回该记录是否存在。
    pub fn delete_trash_entry(&self, id: &str) -> DmcResult<bool> {
        let scope = self.trash_scope()?.unwrap_or_default();
        Ok(self
            .conn()?
            .prepare_cached("DELETE FROM trash_entries WHERE id = ?1 AND data_root=?2")?
            .execute(params![id, scope])?
            != 0)
    }

    /// 列出同一指纹的回收副本，以便在最新副本缺损时检查其余记录。
    pub(in crate::storage) fn trash_by_sha256(
        &self,
        sha256: &str,
        limit: i64,
    ) -> DmcResult<Vec<TrashEntryRecord>> {
        self.query_trash(
            select_trash!("WHERE sha256 = ?1 AND (?3 IS NULL OR data_root=?3) ORDER BY created_at DESC, id DESC LIMIT ?2"),
            params![sha256, limit, self.trash_scope()?],
        )
    }

    fn query_trash(
        &self,
        sql: &str,
        params: impl rusqlite::Params,
    ) -> DmcResult<Vec<TrashEntryRecord>> {
        let conn = self.conn()?;
        let mut stmt = conn.prepare_cached(sql)?;
        let rows = stmt.query_map(params, |r| {
            Ok(TrashEntryRecord {
                id: r.get(0)?,
                blob_filename: r.get(1)?,
                sha256: r.get(2)?,
                original_instance_id: r.get(3)?,
                original_rel_path: r.get(4)?,
                size_bytes: r.get(5)?,
                has_remote_source: r.get(6)?,
                created_at: r.get(7)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}
