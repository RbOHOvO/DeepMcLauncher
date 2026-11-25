//! SQLite 回收区登记与中文 Mod 词典查询（含 FTS5 三元组搜索）。

use std::collections::HashMap;

use rusqlite::{params, OptionalExtension, Row, TransactionBehavior};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::AppDb;
use crate::error::DmcResult;

const TRASH_FIELDS: &str = "id, blob_filename, sha256, original_instance_id, original_rel_path,                             size_bytes, has_remote_source, created_at";
const ZH_FIELDS: &str = "z.modrinth_slug, z.curseforge_id, z.mcmod_id, z.en_name, z.zh_name,                          z.aliases, z.updated_at";

/// 回收区文件的持久化记录。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TrashEntryRecord {
    /// 回收记录 ID。
    pub id: String,
    /// `trash/blobs/` 内的文件名。
    pub blob_filename: String,
    /// 文件的 SHA-256 指纹。
    pub sha256: String,
    /// 原所属实例 ID。
    pub original_instance_id: String,
    /// 原实例内相对路径。
    pub original_rel_path: String,
    /// 文件大小（字节）。
    pub size_bytes: u64,
    /// 是否可从远端重新获取。
    pub has_remote_source: bool,
    /// 入库时间（Unix 秒）。
    pub created_at: i64,
}

/// 一条中文 Mod 词典记录。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ZhModRecord {
    /// Modrinth 项目标识。
    pub modrinth_slug: Option<String>,
    /// CurseForge 项目编号。
    pub curseforge_id: Option<i64>,
    /// MC 百科页面编号。
    pub mcmod_id: Option<i64>,
    /// 英文名称。
    pub en_name: String,
    /// 中文名称。
    pub zh_name: String,
    /// 别名、简称与拼音。
    pub aliases: String,
    /// 词条更新时间。
    pub updated_at: String,
}

/// 词典搜索命中项及其排名分数。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ZhModSearchHit {
    /// Modrinth 项目标识。
    pub modrinth_slug: Option<String>,
    /// CurseForge 项目编号。
    pub curseforge_id: Option<i64>,
    /// MC 百科页面编号。
    pub mcmod_id: Option<i64>,
    /// 英文名称。
    pub en_name: String,
    /// 中文名称。
    pub zh_name: String,
    /// 别名、简称与拼音。
    pub aliases: String,
    /// 词条更新时间。
    pub updated_at: String,
    /// BM25 排名分数，越小越靠前；短词子串搜索统一为零。
    pub score: f64,
}

impl AppDb {
    /// 登记一份已写入回收区的文件。
    pub fn insert_trash_entry(&self, record: &TrashEntryRecord) -> DmcResult<()> {
        self.conn()?.execute(
            &format!("INSERT INTO trash_entries ({TRASH_FIELDS}) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)"),
            params![
                record.id,
                record.blob_filename,
                record.sha256,
                record.original_instance_id,
                record.original_rel_path,
                record.size_bytes,
                record.has_remote_source,
                record.created_at,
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
        self.query_trash("ORDER BY created_at DESC, id DESC", [])
    }

    /// 返回已登记回收文件的总大小。
    pub fn total_trash_bytes(&self) -> DmcResult<u64> {
        Ok(self.conn()?.query_row(
            "SELECT COALESCE(SUM(size_bytes), 0) FROM trash_entries",
            [],
            |row| row.get(0),
        )?)
    }

    /// 依次列出有远端来源、无远端来源的候选项，各组从最旧记录开始。
    pub fn list_eviction_candidates(&self) -> DmcResult<Vec<TrashEntryRecord>> {
        self.query_trash("ORDER BY has_remote_source DESC, created_at ASC", [])
    }

    /// 删除指定 ID 的回收记录，并返回该记录是否存在。
    pub fn delete_trash_entry(&self, id: &str) -> DmcResult<bool> {
        Ok(self
            .conn()?
            .execute("DELETE FROM trash_entries WHERE id = ?1", [id])?
            != 0)
    }

    /// 列出同一指纹的回收副本，以便在最新副本缺损时检查其余记录。
    pub(in crate::storage) fn trash_by_sha256(
        &self,
        sha256: &str,
        limit: i64,
    ) -> DmcResult<Vec<TrashEntryRecord>> {
        self.query_trash(
            "WHERE sha256 = ?1 ORDER BY created_at DESC, id DESC LIMIT ?2",
            params![sha256, limit],
        )
    }

    fn query_trash(
        &self,
        suffix: &str,
        params: impl rusqlite::Params,
    ) -> DmcResult<Vec<TrashEntryRecord>> {
        let conn = self.conn()?;
        let mut stmt = conn.prepare(&format!(
            "SELECT {TRASH_FIELDS} FROM trash_entries {suffix}"
        ))?;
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

    /// 每 500 条提交一次，按 Modrinth slug 或 CurseForge ID 合并同一项目。
    pub fn upsert_zh_mod_batch(&self, records: &[ZhModRecord]) -> DmcResult<usize> {
        for chunk in records.chunks(500) {
            let mut conn = self.conn()?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            {
                let mut find = tx.prepare_cached(
                    "SELECT rowid FROM zh_mod_index
                     WHERE modrinth_slug = ?1 OR curseforge_id = ?2
                     ORDER BY rowid LIMIT 1",
                )?;
                let mut update = tx.prepare_cached(
                    "UPDATE zh_mod_index SET modrinth_slug = COALESCE(?1, modrinth_slug),
                     curseforge_id = COALESCE(?2, curseforge_id), mcmod_id = COALESCE(?3, mcmod_id),
                     en_name = ?4, zh_name = ?5, aliases = ?6, updated_at = ?7 WHERE rowid = ?8",
                )?;
                let mut insert = tx.prepare_cached(
                    "INSERT INTO zh_mod_index
                     (modrinth_slug, curseforge_id, mcmod_id, en_name, zh_name, aliases, updated_at)
                     VALUES (?1,?2,?3,?4,?5,?6,?7)",
                )?;
                let mut remove_duplicates = tx.prepare_cached(
                    "DELETE FROM zh_mod_index WHERE rowid != ?3
                     AND (modrinth_slug = ?1 OR curseforge_id = ?2)",
                )?;
                for record in chunk {
                    let id: Option<i64> = find
                        .query_row(params![record.modrinth_slug, record.curseforge_id], |r| {
                            r.get(0)
                        })
                        .optional()?;
                    let fields = [
                        &record.modrinth_slug as &dyn rusqlite::ToSql,
                        &record.curseforge_id,
                        &record.mcmod_id,
                        &record.en_name,
                        &record.zh_name,
                        &record.aliases,
                        &record.updated_at,
                    ];
                    if let Some(id) = id {
                        let [a, b, c, d, e, f, g] = fields;
                        update.execute([a, b, c, d, e, f, g, &id])?;
                        remove_duplicates.execute(params![
                            record.modrinth_slug,
                            record.curseforge_id,
                            id
                        ])?;
                    } else {
                        insert.execute(fields)?;
                    }
                }
            }
            tx.commit()?;
        }
        Ok(records.len())
    }

    /// 搜索中文词典，三个及以上字符走 FTS5，一至两个字符走字面子串查询。
    pub fn search_zh_mods(&self, query: &str, limit: usize) -> DmcResult<Vec<ZhModSearchHit>> {
        let trimmed = query.trim();
        if trimmed.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let (pattern, clause) = if trimmed.chars().count() >= 3 {
            (
                format!("\"{}\"", trimmed.replace('"', "\"\"")),
                ", bm25(zh_mod_fts, 10.0, 5.0, 2.0) AS score
                 FROM zh_mod_fts JOIN zh_mod_index z ON z.rowid = zh_mod_fts.rowid
                 WHERE zh_mod_fts MATCH ?1 ORDER BY score, z.rowid",
            )
        } else {
            let mut pattern = String::from("%");
            for ch in trimmed.chars() {
                if matches!(ch, '%' | '_' | '\\') {
                    pattern.push('\\');
                }
                pattern.push(ch);
            }
            pattern.push('%');
            (
                pattern,
                ", 0.0 FROM zh_mod_index z WHERE z.zh_name LIKE ?1 ESCAPE '\\'
                 OR z.aliases LIKE ?1 ESCAPE '\\' OR z.en_name LIKE ?1 ESCAPE '\\' ORDER BY z.rowid",
            )
        };
        let conn = self.conn()?;
        let mut stmt = conn.prepare_cached(&format!("SELECT {ZH_FIELDS}{clause} LIMIT ?2"))?;
        let rows = stmt.query_map(
            params![pattern, i64::try_from(limit).unwrap_or(i64::MAX)],
            |r| {
                let record = read_zh(r)?;
                Ok(ZhModSearchHit {
                    modrinth_slug: record.modrinth_slug,
                    curseforge_id: record.curseforge_id,
                    mcmod_id: record.mcmod_id,
                    en_name: record.en_name,
                    zh_name: record.zh_name,
                    aliases: record.aliases,
                    updated_at: record.updated_at,
                    score: r.get(7)?,
                })
            },
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 返回词典当前的词条数。
    pub fn zh_mod_count(&self) -> DmcResult<usize> {
        Ok(self
            .conn()?
            .query_row("SELECT COUNT(*) FROM zh_mod_index", [], |r| r.get(0))?)
    }

    /// 用 Modrinth slug 精确查找词条。
    pub fn lookup_zh_mod_by_slug(&self, slug: &str) -> DmcResult<Option<ZhModRecord>> {
        let conn = self.conn()?;
        let mut statement = conn.prepare_cached(&format!(
            "SELECT {ZH_FIELDS} FROM zh_mod_index z
             WHERE z.modrinth_slug = ?1 ORDER BY z.rowid LIMIT 1"
        ))?;
        Ok(statement.query_row([slug], read_zh).optional()?)
    }

    /// 一次批查页面内的所有 slug，重复词条选择最小 rowid，保持与单查一致。
    pub(crate) fn lookup_zh_mods_by_slug(
        &self,
        slugs: &[&str],
    ) -> DmcResult<HashMap<String, ZhModRecord>> {
        if slugs.is_empty() {
            return Ok(HashMap::new());
        }
        let conn = self.conn()?;
        // 以一个 JSON 数组绑定整个页，SQL 文本固定，可复用语句且不受参数个数限制。
        let mut statement = conn.prepare_cached(&format!(
            "SELECT {ZH_FIELDS} FROM zh_mod_index z WHERE z.rowid IN (
                SELECT MIN(rowid) FROM zh_mod_index
                WHERE modrinth_slug IN (SELECT value FROM json_each(?1))
                GROUP BY modrinth_slug)"
        ))?;
        let rows = statement.query_map([serde_json::to_string(slugs)?], |row| {
            Ok((row.get(0)?, read_zh(row)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

fn read_zh(row: &Row<'_>) -> rusqlite::Result<ZhModRecord> {
    Ok(ZhModRecord {
        modrinth_slug: row.get(0)?,
        curseforge_id: row.get(1)?,
        mcmod_id: row.get(2)?,
        en_name: row.get(3)?,
        zh_name: row.get(4)?,
        aliases: row.get(5)?,
        updated_at: row.get(6)?,
    })
}
