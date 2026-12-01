//! 中文词典写入。后台同步按短事务分批，内置升级则将全部词条、FTS 触发器更新和快照摘要一并提交。
//! 平台项目 ID 优先于百科页面编号，同一百科页可能介绍多个独立发布的项目。

use std::collections::HashSet;

use rusqlite::{params, Connection, Statement, Transaction, TransactionBehavior};

use super::{AppDb, ZhModRecord};
use crate::error::DmcResult;

const BUILTIN_DIGEST_KEY: &str = "zh_mod_builtin_digest";
/// 后台词典更新每 500 行释放一次写锁，见 STORAGE_SCHEMA §4。
const SYNC_BATCH_SIZE: usize = 500;

impl AppDb {
    /// 后台增量导入。返回已处理条数，与既有批量同步调用方的计数语义一致。
    pub fn upsert_zh_mod_batch(&self, records: &[ZhModRecord]) -> DmcResult<usize> {
        let shared_pages = shared_mcmod_pages(records);
        for chunk in records.chunks(SYNC_BATCH_SIZE) {
            let mut conn = self.conn()?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            merge_records(&tx, chunk, &shared_pages)?;
            tx.commit()?;
        }
        Ok(records.len())
    }

    /// 内置快照只有在无法复用已提交摘要时才展开；返回发生实际插入、改写或归并的项目数。
    pub(crate) fn apply_builtin_zh_snapshot(
        &self,
        digest: &str,
        snapshot: impl FnOnce() -> Vec<ZhModRecord>,
    ) -> DmcResult<usize> {
        let mut conn = self.conn()?;
        if snapshot_is_current(&conn, digest)? {
            return Ok(0);
        }
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // 不同进程可在我们获得写锁前完成升级，锁内重新确认后才允许写词条。
        if snapshot_is_current(&tx, digest)? {
            return Ok(0);
        }
        let records = snapshot();
        let changed = merge_records(&tx, &records, &shared_mcmod_pages(&records))?;
        tx.prepare_cached(
            "INSERT INTO cache_kv (key, value, expires_at) VALUES (?1, ?2, NULL)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, expires_at = NULL",
        )?
        .execute(params![BUILTIN_DIGEST_KEY, digest])?;
        tx.commit()?;
        Ok(changed)
    }
}

fn snapshot_is_current(conn: &Connection, digest: &str) -> rusqlite::Result<bool> {
    // EXISTS 只读首行。单条缓存语句在同一个读快照内检查摘要和非空条件。
    conn.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM cache_kv WHERE key = ?1 AND value = ?2
                       AND (expires_at IS NULL OR expires_at > unixepoch()))
                AND EXISTS(SELECT 1 FROM zh_mod_index)",
    )?
    .query_row(params![BUILTIN_DIGEST_KEY, digest], |r| r.get(0))
}

fn shared_mcmod_pages(records: &[ZhModRecord]) -> HashSet<i64> {
    let mut seen = HashSet::new();
    records
        .iter()
        .filter_map(|record| record.mcmod_id)
        .filter(|page| !seen.insert(*page))
        .collect()
}

struct ProjectRow {
    id: i64,
    slug: Option<String>,
    curseforge_id: Option<i64>,
    mcmod_id: Option<i64>,
}

fn matching_projects(
    find: &mut Statement<'_>,
    record: &ZhModRecord,
    page: Option<i64>,
) -> rusqlite::Result<Vec<ProjectRow>> {
    let rows = find.query_map(
        params![record.modrinth_slug, record.curseforge_id, page],
        |r| {
            Ok(ProjectRow {
                id: r.get(0)?,
                slug: r.get(1)?,
                curseforge_id: r.get(2)?,
                mcmod_id: r.get(3)?,
            })
        },
    )?;
    let mut market_matches = Vec::new();
    let mut page_matches = Vec::new();
    for row in rows {
        let row = row?;
        let same_market_project = row.slug.is_some() && row.slug == record.modrinth_slug
            || row.curseforge_id.is_some() && row.curseforge_id == record.curseforge_id;
        if same_market_project {
            market_matches.push(row);
        } else {
            page_matches.push(row);
        }
    }
    // 百科页可能同时列出多个变种。只有唯一且与已知平台身份兼容的候选才可归并。
    if let [candidate] = page_matches.as_slice() {
        let compatible = market_matches.iter().all(|known| {
            (candidate.slug.is_none() || known.slug.is_none() || candidate.slug == known.slug)
                && (candidate.curseforge_id.is_none()
                    || known.curseforge_id.is_none()
                    || candidate.curseforge_id == known.curseforge_id)
        });
        if compatible {
            market_matches.append(&mut page_matches);
        }
    }
    Ok(market_matches)
}

fn merge_records(
    tx: &Transaction<'_>,
    records: &[ZhModRecord],
    shared_pages: &HashSet<i64>,
) -> rusqlite::Result<usize> {
    // 旧版库仅索引了两个市场 ID。首次导入时补上百科索引，避免为每个候选扫描整个词典。
    tx.execute_batch("CREATE INDEX IF NOT EXISTS idx_zh_mod_mcmod ON zh_mod_index(mcmod_id)")?;
    let mut find = tx.prepare_cached(
        "SELECT rowid, modrinth_slug, curseforge_id, mcmod_id FROM zh_mod_index
         WHERE modrinth_slug = ?1 OR curseforge_id = ?2
            OR (mcmod_id = ?3
                AND (modrinth_slug IS NULL OR ?1 IS NULL OR modrinth_slug = ?1)
                AND (curseforge_id IS NULL OR ?2 IS NULL OR curseforge_id = ?2))
         ORDER BY rowid",
    )?;
    let mut insert = tx.prepare_cached(
        "INSERT INTO zh_mod_index (modrinth_slug, curseforge_id, mcmod_id, en_name, zh_name, aliases, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?;
    let mut update = tx.prepare_cached(
        "UPDATE zh_mod_index SET
            (modrinth_slug, curseforge_id, mcmod_id, en_name, zh_name, aliases, updated_at)
            = (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         WHERE rowid = ?8 AND
            (modrinth_slug, curseforge_id, mcmod_id, en_name, zh_name, aliases, updated_at)
            IS NOT (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?;
    let mut delete = tx.prepare_cached("DELETE FROM zh_mod_index WHERE rowid = ?1")?;
    let mut changed = 0;
    for record in records {
        let page = record.mcmod_id.filter(|id| !shared_pages.contains(id));
        let market_matches = matching_projects(&mut find, record, page)?;
        let Some((keep, duplicates)) = market_matches.split_first() else {
            changed += insert.execute(params![
                record.modrinth_slug,
                record.curseforge_id,
                record.mcmod_id,
                record.en_name,
                record.zh_name,
                record.aliases,
                record.updated_at
            ])?;
            continue;
        };

        // 合并分属两个市场的旧行时保留外部已知 ID。IS NOT 按 NULL 安全比较，未变词条不触发 FTS 重建。
        let slug = record
            .modrinth_slug
            .as_deref()
            .or_else(|| market_matches.iter().find_map(|row| row.slug.as_deref()));
        let cf = record
            .curseforge_id
            .or_else(|| market_matches.iter().find_map(|row| row.curseforge_id));
        let mcmod = record
            .mcmod_id
            .or_else(|| market_matches.iter().find_map(|row| row.mcmod_id));
        let updated = update.execute(params![
            slug,
            cf,
            mcmod,
            record.en_name,
            record.zh_name,
            record.aliases,
            record.updated_at,
            keep.id
        ])?;
        for row in duplicates {
            delete.execute([row.id])?;
        }
        changed += usize::from(updated != 0 || !duplicates.is_empty());
    }
    Ok(changed)
}
