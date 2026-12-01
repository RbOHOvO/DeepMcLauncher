//! 回收区与中文词典记录类型，以及中文词典读取。市场搜索先查 FTS5，再用稳定的平台标识批量取回双语显示字段。

use std::collections::HashMap;

use rusqlite::{params, OptionalExtension, Row};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::AppDb;
use crate::error::DmcResult;

macro_rules! select_zh {
    ($tail:literal) => {
        concat!(
            "SELECT z.modrinth_slug, z.curseforge_id, z.mcmod_id, z.en_name, ",
            "z.zh_name, z.aliases, z.updated_at",
            $tail
        )
    };
}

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
    /// 搜索中文词典，三个及以上字符走 FTS5，一至两个字符走字面子串查询。
    pub fn search_zh_mods(&self, query: &str, limit: usize) -> DmcResult<Vec<ZhModSearchHit>> {
        let trimmed = query.trim();
        if trimmed.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let (pattern, sql) = if trimmed.chars().nth(2).is_some() {
            (
                format!("\"{}\"", trimmed.replace('"', "\"\"")),
                select_zh!(
                    ", bm25(zh_mod_fts, 10.0, 5.0, 2.0) AS score
                 FROM zh_mod_fts JOIN zh_mod_index z ON z.rowid = zh_mod_fts.rowid
                 WHERE zh_mod_fts MATCH ?1 ORDER BY score, z.rowid LIMIT ?2"
                ),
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
                select_zh!(", 0.0 FROM zh_mod_index z WHERE z.zh_name LIKE ?1 ESCAPE '\\'
                 OR z.aliases LIKE ?1 ESCAPE '\\' OR z.en_name LIKE ?1 ESCAPE '\\' ORDER BY z.rowid LIMIT ?2"),
            )
        };
        let conn = self.conn()?;
        let mut stmt = conn.prepare_cached(sql)?;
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
            .prepare_cached("SELECT COUNT(*) FROM zh_mod_index")?
            .query_row([], |r| r.get(0))?)
    }

    /// 返回词典中已关联 CurseForge 编号的词条数。
    pub fn zh_mod_curseforge_count(&self) -> DmcResult<usize> {
        Ok(self
            .conn()?
            .prepare_cached("SELECT COUNT(*) FROM zh_mod_index WHERE curseforge_id IS NOT NULL")?
            .query_row([], |r| r.get(0))?)
    }

    /// 在单次 SQLite 查询中按前缀和标识取出一批未过期的缓存值。
    pub(crate) fn cache_values_by_id(
        &self,
        prefix: &str,
        ids: &[&str],
    ) -> DmcResult<HashMap<String, String>> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let conn = self.conn()?;
        let mut stmt = conn.prepare_cached(
            "SELECT ids.value, kv.value FROM json_each(?1) ids
            JOIN cache_kv kv ON kv.key = (?2 || ids.value)
            WHERE kv.expires_at IS NULL OR kv.expires_at > unixepoch()",
        )?;
        let rows = stmt.query_map(params![serde_json::to_string(ids)?, prefix], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 用 Modrinth slug 精确查找词条。
    pub fn lookup_zh_mod_by_slug(&self, slug: &str) -> DmcResult<Option<ZhModRecord>> {
        let conn = self.conn()?;
        let mut statement = conn.prepare_cached(select_zh!(
            " FROM zh_mod_index z
             WHERE z.modrinth_slug = ?1 ORDER BY z.rowid LIMIT 1"
        ))?;
        Ok(statement.query_row([slug], read_zh).optional()?)
    }

    /// 用 CurseForge 项目编号精确查找词条。
    pub fn lookup_zh_mod_by_curseforge_id(
        &self,
        curseforge_id: i64,
    ) -> DmcResult<Option<ZhModRecord>> {
        let conn = self.conn()?;
        let mut statement = conn.prepare_cached(select_zh!(
            " FROM zh_mod_index z
             WHERE z.curseforge_id = ?1 ORDER BY z.rowid LIMIT 1"
        ))?;
        Ok(statement.query_row([curseforge_id], read_zh).optional()?)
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
        let mut statement = conn.prepare_cached(select_zh!(
            " FROM zh_mod_index z WHERE z.rowid IN (
                SELECT MIN(rowid) FROM zh_mod_index
                WHERE modrinth_slug IN (SELECT value FROM json_each(?1))
                GROUP BY modrinth_slug)"
        ))?;
        let rows = statement.query_map([serde_json::to_string(slugs)?], |row| {
            Ok((row.get(0)?, read_zh(row)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 一次批查页面内的所有 CurseForge 项目编号，重复词条选择最小 rowid。
    pub(crate) fn lookup_zh_mods_by_curseforge_id(
        &self,
        ids: &[i64],
    ) -> DmcResult<HashMap<i64, ZhModRecord>> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let conn = self.conn()?;
        let mut statement = conn.prepare_cached(select_zh!(
            " FROM zh_mod_index z WHERE z.rowid IN (
                SELECT MIN(rowid) FROM zh_mod_index
                WHERE curseforge_id IN (SELECT value FROM json_each(?1))
                GROUP BY curseforge_id)"
        ))?;
        let rows = statement.query_map([serde_json::to_string(ids)?], |row| {
            Ok((row.get(1)?, read_zh(row)?))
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
