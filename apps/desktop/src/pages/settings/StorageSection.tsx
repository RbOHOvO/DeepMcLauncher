/** 两栏存储通用设置：左侧数据根目录与目录说明，右侧大号磁盘容量条与回收区清理。 */
import { useCallback, type FormEvent } from "react";
import { dmcCall } from "@/api/dmc";
import type { DiskSpace } from "@/api/types";
import { diskSpaceKey, invalidatePrefix, trashListKey, useCachedQuery } from "@/state/dataCache";
import { useAppStore } from "@/state/store";
import { useSettingsAction } from "./settingsActions";

interface TrashList {
  entries: { sha256: string; size_bytes: number; has_remote_source: boolean | 0 | 1 }[];
  total_bytes: number;
  max_bytes: number;
  max_age_secs: number;
}
const gibNum = (bytes: number) => (bytes / 2 ** 30).toFixed(1);
const gib = (bytes: number) => `${(bytes / 2 ** 30).toLocaleString("zh-CN", { maximumFractionDigits: 2 })} GiB`;

export function StorageSection() {
  const { refreshAll, state } = useAppStore();
  const { run, busy, status } = useSettingsAction();
  const loadDisk = useCallback(() => dmcCall<DiskSpace>("system.disk_space"), []);
  const loadTrash = useCallback(() => dmcCall<TrashList>("trash.list"), []);
  const diskQuery = useCachedQuery<DiskSpace>(diskSpaceKey(), loadDisk);
  const trashQuery = useCachedQuery<TrashList>(trashListKey(), loadTrash);
  const disk = diskQuery.data;
  const trash = trashQuery.data;
  const loadError = [diskQuery.error, trashQuery.error].filter(Boolean).join(" ");
  const refresh = useCallback(() => {
    invalidatePrefix(diskSpaceKey());
    invalidatePrefix(trashListKey());
  }, []);

  function save(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const data_root = String(new FormData(event.currentTarget).get("root") ?? "").trim() || null;
    void run(async () => {
      await dmcCall("config.update", { data_root });
      await refreshAll();
      refresh();
      return "数据根目录设置已保存，重启后生效。";
    });
  }

  const validDisks = (disk?.disks ?? []).filter(({ total_bytes }) => total_bytes > 0);
  const primary = validDisks[0];
  const freeRatio = primary ? Math.max(0, Math.min(1, primary.available_bytes / primary.total_bytes)) : 0;
  const trashBytes = trash?.total_bytes ?? disk?.trash_bytes ?? 0;
  const localOnlyCount = trash?.entries.filter((entry) => !entry.has_remote_source).length ?? 0;

  return <div className="st-columns">
    <section>
      <div className="st-lead"><h2>数据根目录</h2></div>
      <form className="st-inline st-panel-note" onSubmit={save}>
        <label className="st-field">本地存储路径（重启后生效）
          <input name="root" key={state.config?.data_root ?? ""} defaultValue={state.config?.data_root ?? ""}
            spellCheck={false} placeholder={disk?.data_root ?? "留空使用系统默认目录"} />
        </label>
        <button type="submit" className="btn" disabled={busy || !state.config}>保存路径</button>
      </form>
      <div className="st-line"><div><strong>应用目录</strong><small>配置与加密凭据</small></div><code className="st-path">{disk?.app_dir ?? "—"}</code></div>
      <div className="st-line"><div><strong>当前数据目录</strong><small>instances/ · shared/</small></div><code className="st-path">{disk?.data_root ?? "—"}</code></div>
      <div className="st-line"><div><strong>版本目录</strong><small>instances/</small></div><span>每个版本单独配置</span></div>
      <div className="st-line"><div><strong>共享资源</strong><small>shared/assets/ · libraries/</small></div><span>跨版本复用</span></div>
      <div className="st-line"><div><strong>存档备份</strong><small>backups/</small></div><span>随存档独立归档</span></div>
    </section>
    <section>
      <div className="st-lead"><h2>磁盘与回收区</h2><span>{primary ? primary.name || primary.mount_point : "本机存储"}</span></div>
      {primary && <>
        <div className="st-capacity">{gibNum(primary.available_bytes)} <small>GiB 可用</small></div>
        <div className="st-diskbar" role="meter" aria-label="磁盘已用比例" aria-valuenow={Math.round((1 - freeRatio) * 100)}>
          <i className="st-disk-0" style={{ flex: Math.max(0.02, 1 - freeRatio) }} />
          <i className="st-disk-3" style={{ flex: Math.max(0.02, freeRatio) }} />
        </div>
        <div className="st-line"><span><i className="st-key st-disk-0" />已用空间</span><span className="mono">{gib(primary.total_bytes - primary.available_bytes)}</span></div>
        <div className="st-line"><span><i className="st-key st-disk-3" />可用空间</span><span className="mono">{gib(primary.available_bytes)} / {gib(primary.total_bytes)}</span></div>
      </>}
      <div className="st-line">
        <div><strong><i className="st-key st-disk-2" />本地回收区</strong>
          <small>{trash?.entries.length ?? 0} 项（含 {localOnlyCount} 项绝版本地文件）· 配额 {gib(trash?.max_bytes ?? 2 ** 31)}</small></div>
        <span className="mono">{gib(trashBytes)}</span>
      </div>
      <div className="st-actions">
        <button type="button" className="btn" disabled={busy || !trash} onClick={() => void run(async () => {
          const result = await dmcCall<{ evicted_entries: number; evicted_bytes: number }>("trash.evict");
          refresh();
          return `已清理 ${result.evicted_entries} 项，释放 ${gib(result.evicted_bytes)}。`;
        })}>清理下载与回收区缓存</button>
      </div>
      {(status || loadError) && <p role="status" className="st-status">{status || loadError}</p>}
    </section>
  </div>;
}
