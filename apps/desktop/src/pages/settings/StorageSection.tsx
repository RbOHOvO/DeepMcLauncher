//! 两栏存储通用设置：左侧数据根目录与目录说明，右侧大号磁盘容量条与回收区清理。
import { memo, useCallback, type FormEvent } from "react";
import { dmcCall } from "@/api/dmc";
import { HostPathButton } from "@/components/HostPathButton";
import type { DiskSpace } from "@/api/types";
import { SwSelect } from "@/components/SwSelect";
import { copyToClipboard } from "@/pages/assistant/assistantMenus";
import { diskSpaceKey, invalidatePrefix, trashListKey, useCachedQuery } from "@/state/dataCache";
import { updateLauncherPrefs, useLauncherPrefs, type AfterLaunchAction } from "@/state/launcherPrefs";
import { useAppActions, useAppSelector } from "@/state/store";
import { useDataRootDraft } from "@/state/useDataRootDraft";
import { formatGiB, formatMemory } from "@/utils/format";
import { useSettingsAction } from "./settingsActions";
import { UpdateCard } from "./UpdateCard";

/* [POLISH:P0-6] 内存预设统一使用 GB 口径，与首页/版本页保持一致 */
const MEMORY_OPTIONS = [
  { value: "0", label: "自动按内存容量匹配" },
  { value: "2048", label: "2.0 GB (2048 MB)" },
  { value: "4096", label: "4.0 GB (4096 MB)" },
  { value: "6144", label: "6.0 GB (6144 MB)" },
  { value: "8192", label: "8.0 GB (8192 MB)" },
  { value: "12288", label: "12.0 GB (12288 MB)" },
];
const AFTER_LAUNCH_OPTIONS: { value: AfterLaunchAction; label: string }[] = [
  { value: "keep", label: "保持启动器窗口打开" },
  { value: "minimize", label: "启动游戏后自动最小化" },
  { value: "hide", label: "启动游戏后隐藏，退出游戏时恢复" },
];

interface TrashList {
  entries: { sha256: string; size_bytes: number; has_remote_source: boolean | 0 | 1 }[];
  total_bytes: number;
  max_bytes: number;
  max_age_secs: number;
}

export default memo(function StorageSection() {
  const config = useAppSelector((s) => s.config);
  const { refreshAll, pushToast } = useAppActions();
  const root = useDataRootDraft(config?.data_root ?? "");
  const prefs = useLauncherPrefs();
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
    void run(async () => {
      await root.save();
      await refreshAll();
      root.reset();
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
          <input name="root" value={root.path} disabled={busy} onChange={(event) => root.edit(event.target.value)}
            spellCheck={false} placeholder={disk?.data_root ?? "留空使用系统默认目录"} />
        </label>
        <HostPathButton kind="directory" disabled={busy || !config} onPicked={root.select}>选择目录…</HostPathButton>
        <button type="submit" className="btn" disabled={busy || !config}>
          {root.hasTicket ? "保存并确认路径" : "保存路径"}
        </button>
      </form>
      <div className="st-line">
        <div><strong>应用目录</strong><small>配置与加密凭据</small></div>
        <div className="st-path-act">
          <code className="st-path">{disk?.app_dir ?? "—"}</code>
          {disk?.app_dir && <button type="button" className="btn st-copy-sm" onClick={async () => {
            if (disk.app_dir && await copyToClipboard(disk.app_dir)) pushToast({ tone: "info", message: "已复制应用目录路径" });
          }}>复制</button>}
        </div>
      </div>
      <div className="st-line">
        <div><strong>当前数据目录</strong><small>instances/ · shared/</small></div>
        <div className="st-path-act">
          <code className="st-path">{disk?.data_root ?? "—"}</code>
          {disk?.data_root && <button type="button" className="btn st-copy-sm" onClick={async () => {
            if (disk.data_root && await copyToClipboard(disk.data_root)) pushToast({ tone: "info", message: "已复制数据目录路径" });
          }}>复制</button>}
        </div>
      </div>
      <div className="st-lead"><h2>启动默认偏好</h2><span>全局内存与启动行为</span></div>
      <div className="st-line">
        <div><strong>全局默认内存</strong><small>新建版本及设为「跟随全局」的版本均实时继承此内存上限</small></div>
        <SwSelect label="全局默认内存" value={String(config?.default_memory_mb ?? prefs.defaultMemoryMb)} variant="inline" alignRight
          options={MEMORY_OPTIONS}
          onChange={(v) => {
            const nextMb = Number(v) as typeof prefs.defaultMemoryMb;
            updateLauncherPrefs({ defaultMemoryMb: nextMb });
            void run(async () => {
              await dmcCall("config.update", { default_memory_mb: nextMb });
              await refreshAll();
              return nextMb > 0
                ? `全局默认内存已更新为 ${formatMemory(nextMb)}，所有「跟随全局」版本已实时同步。`
                : "全局默认内存已设为自动按本机内存匹配，所有「跟随全局」版本已实时同步。";
            });
          }} />
      </div>
      <div className="st-line">
        <div><strong>启动游戏后行为</strong><small>桌面端点击启动游戏并成功拉起进程后的窗口动作</small></div>
        <SwSelect label="启动游戏后行为" value={prefs.afterLaunch} variant="inline" alignRight
          options={AFTER_LAUNCH_OPTIONS} onChange={(afterLaunch) => updateLauncherPrefs({ afterLaunch })} />
      </div>
    </section>
    <section>
      <div className="st-lead"><h2>磁盘与回收区</h2><span>{primary ? primary.name || primary.mount_point : "本机存储"}</span></div>
      {primary && <>
        <div className="st-capacity">{formatGiB(primary.available_bytes, { unit: false, precision: 1 })} <small>GiB 可用</small></div>
        <div className="st-diskbar" role="meter" aria-label="磁盘已用比例" aria-valuenow={Math.round((1 - freeRatio) * 100)}>
          <i className="st-disk-0" style={{ flex: Math.max(0.02, 1 - freeRatio) }} />
          <i className="st-disk-3" style={{ flex: Math.max(0.02, freeRatio) }} />
        </div>
        <div className="st-line"><span><i className="st-key st-disk-0" />已用空间</span><span className="mono">{formatGiB(primary.total_bytes - primary.available_bytes)}</span></div>
        <div className="st-line"><span><i className="st-key st-disk-3" />可用空间</span><span className="mono">{formatGiB(primary.available_bytes)} / {formatGiB(primary.total_bytes)}</span></div>
      </>}
      <div className="st-line">
        <div><strong><i className="st-key st-disk-2" />本地回收区</strong>
          <small>{trash?.entries.length ?? 0} 项（含 {localOnlyCount} 项绝版本地文件）· 配额 {formatGiB(trash?.max_bytes ?? 2 ** 31)}</small></div>
        <span className="mono">{formatGiB(trashBytes)}</span>
      </div>
      <div className="st-actions">
        <button type="button" className="btn" disabled={busy || !trash} onClick={() => void run(async () => {
          const result = await dmcCall<{ evicted_entries: number; evicted_bytes: number }>("trash.evict");
          refresh();
          return `已清理 ${result.evicted_entries} 项，释放 ${formatGiB(result.evicted_bytes)}。`;
        })}>清理下载与回收区缓存</button>
      </div>
      {(status || loadError) && <p role="status" className="st-status">{status || loadError}</p>}
      <UpdateCard />
    </section>
  </div>;
});
