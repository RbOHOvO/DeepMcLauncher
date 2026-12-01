/** 读取世界目录与 NBT 元数据（缩略图/模式/极限/种子）、制作备份，并将还原与删除提交桌面审批。 */
import { useState } from "react";
import { dmcCall } from "@/api/dmc";
import type { InstanceRecord, SaveSummary } from "@/api/types";
import { SwSelect } from "@/components/SwSelect";
import { copyToClipboard } from "@/pages/assistant/assistantMenus";
import { useInstallingInstanceIds } from "@/pages/downloads/installTracker";
import { savesListKey, syncAfterInstanceMutation } from "@/state/dataCache";
import { useAppActions } from "@/state/store";
import { FileStatus, approvalLabel, formatSize } from "./FileStatus";
import { useOperation, useQuery } from "./operations";
import { launchGame } from "./runHistory";

const GAME_MODE_LABELS: Record<number, string> = {
  0: "生存",
  1: "创造",
  2: "冒险",
  3: "旁观",
};

function supportsQuickPlaySingleplayer(mcVersion: string): boolean {
  const m = /^(\d+)\.(\d+)/.exec(mcVersion.trim());
  if (!m) return true;
  const major = Number(m[1]);
  const minor = Number(m[2]);
  return major >= 2 || (major === 1 && minor >= 20);
}

interface BackupRef { world: string; file: string }

function recentBackups(key: string): BackupRef[] {
  try {
    const stored: unknown = JSON.parse(localStorage.getItem(key) ?? "[]");
    if (!Array.isArray(stored)) return [];
    return stored.filter((item: unknown): item is BackupRef => typeof item === "object" && item !== null
      && "world" in item && typeof item.world === "string" && "file" in item && typeof item.file === "string").slice(0, 32);
  } catch { return []; }
}

function WorldThumb({ iconUrl }: { iconUrl?: string | null }) {
  const [failedSrc, setFailedSrc] = useState<string | null>(null);
  if (iconUrl && iconUrl.startsWith("data:image/") && failedSrc !== iconUrl) {
    return (
      <span className="save-thumb">
        <img src={iconUrl} alt="" loading="lazy" decoding="async" onError={() => setFailedSrc(iconUrl)} />
      </span>
    );
  }
  return (
    <span className="save-thumb is-fallback" aria-hidden="true">
      <svg viewBox="0 0 48 48" fill="none">
        <path d="M24 8 39 16 24 24 9 16Z" fill="var(--sig)" opacity="0.22" stroke="currentColor" strokeWidth="1.6" />
        <path d="M9 16v16l15 8V24Z" fill="var(--surface-3)" stroke="currentColor" strokeWidth="1.6" />
        <path d="M39 16v16l-15 8V24Z" fill="var(--surface-2)" stroke="currentColor" strokeWidth="1.6" />
        <rect x="21" y="13" width="6" height="6" fill="var(--sig)" />
      </svg>
    </span>
  );
}

export default function SavesTab({ instance }: { instance: InstanceRecord }) {
  const instance_id = instance.id;
  const saves = useQuery(() => dmcCall<SaveSummary[]>("saves.list", { instance_id }),
    savesListKey(instance_id));
  const { busy, error, run } = useOperation();
  const { pushToast } = useAppActions();
  const installing = useInstallingInstanceIds().has(instance.id);
  const canQuickPlay = supportsQuickPlaySingleplayer(instance.game.mc_version);
  const historyKey = `deepminecraft.backups.v1.${instance.id}`;
  const [backups, setBackups] = useState(() => recentBackups(historyKey));
  const latestFor = (name: string) => backups.find((backup) => backup.world === name)?.file;
  const [restoreOpen, setRestoreOpen] = useState(false);
  const [archive, setArchive] = useState("");
  const [target, setTarget] = useState("");
  const disabled = Boolean(busy);

  function launchIntoWorld(save_name: string) {
    void run(`正在启动并进入「${save_name}」…`, async () => {
      await launchGame(instance, { quickPlaySingleplayer: save_name });
      pushToast({ tone: "success", message: `正在启动并直进世界「${save_name}」` });
    });
  }

  async function copySeed(seed: string) {
    if (await copyToClipboard(seed)) {
      pushToast({ tone: "info", message: `已复制世界种子：${seed}` });
    } else {
      pushToast({ tone: "error", message: "无法写入系统剪贴板" });
    }
  }

  function backup(save_name: string) {
    void run("正在备份世界…", async () => {
      const result = await dmcCall<{ file_name: string }>("saves.backup", { instance_id, save_name });
      const next = [{ world: save_name, file: result.file_name }, ...backups.filter((item) => item.file !== result.file_name)].slice(0, 32);
      setBackups(next);
      try { localStorage.setItem(historyKey, JSON.stringify(next)); } catch { /* 本次会话仍可选择备份。 */ }
      pushToast({ tone: "success", message: `已备份世界：${result.file_name}` });
    });
  }

  function showRestore(name = backups[0]?.world ?? "") {
    setTarget(name);
    setArchive(latestFor(name) ?? "");
    setRestoreOpen(true);
  }

  function restore() {
    void run(approvalLabel, async () => {
      await dmcCall("saves.restore", {
        instance_id, target_save_name: target.trim(), backup_zip_path: archive.trim(),
      });
      setRestoreOpen(false);
      syncAfterInstanceMutation(instance_id, { saves: true, trash: true });
      pushToast({ tone: "success", message: `已还原世界「${target.trim()}」` });
    });
  }

  function remove(save_name: string) {
    void run(approvalLabel, async () => {
      await dmcCall("saves.delete", { instance_id, save_name });
      syncAfterInstanceMutation(instance_id, { saves: true, trash: true });
      pushToast({ tone: "success", message: `已删除世界「${save_name}」` });
    });
  }

  return <>
    <div className="section-bar">
      <div><h3>世界存档</h3><span className="micro">修改模组或回退配置不会影响世界存档</span></div>
      <button type="button" className="btn" disabled={disabled} onClick={() => showRestore()}>还原备份</button>
    </div>
    <FileStatus busy={busy || (saves.loading ? "正在读取存档…" : "")} error={error || saves.error} />
    <div className="scroll">
      {restoreOpen && <form className="v-fold-body" onSubmit={(event) => { event.preventDefault(); restore(); }}>
        {backups.length > 0 && <div className="settingrow"><span>本机备份记录</span>
          <SwSelect label="选择已有备份" value={backups.some((item) => item.file === archive) ? archive : ""} disabled={disabled}
            variant="inline" options={[{ value: "", label: "输入文件名" }, ...backups.map((item) => ({ value: item.file, label: item.file }))]}
            onChange={(fileName) => {
              setArchive(fileName);
              const item = backups.find((candidate) => candidate.file === fileName);
              if (item) setTarget(item.world);
            }} /></div>}
        <div className="settingrow"><label htmlFor="world-backup">备份 ZIP 文件名
          <small>位于本版本 .dmc/save_backups/ 目录</small></label>
          <input id="world-backup" className="v-input-sm" value={archive} onChange={(e) => setArchive(e.target.value)}
            placeholder="备份文件名.zip" required disabled={disabled} /></div>
        <div className="settingrow"><label htmlFor="world-target">还原到世界</label>
          <input id="world-target" className="v-input-sm" value={target} onChange={(e) => setTarget(e.target.value)}
            placeholder="世界目录名" required disabled={disabled} /></div>
        <div className="tools"><button type="submit" className="btn danger"
          disabled={disabled || !target.trim() || !archive.trim().endsWith(".zip")}>还原世界</button>
          <button type="button" className="btn" disabled={disabled} onClick={() => setRestoreOpen(false)}>取消</button></div>
      </form>}
      {saves.data?.map((save) => {
        const displayName = save.level_name?.trim() || save.name;
        const showFolder = Boolean(save.level_name?.trim() && save.level_name.trim() !== save.name);
        const modeLabel = save.game_type != null ? GAME_MODE_LABELS[save.game_type] : undefined;
        return (
          <div className="settingrow save-row" key={save.name}>
            <div className="save-main">
              <WorldThumb iconUrl={save.icon_data_url} />
              <div className="save-meta">
                <div className="save-title-row">
                  <b title={displayName}>{displayName}</b>
                  {showFolder && <span className="save-folder mono" title={`目录：${save.name}`}>{save.name}</span>}
                </div>
                <div className="save-tags">
                  {modeLabel && <span className="save-tag">{modeLabel}</span>}
                  {save.hardcore && <span className="save-tag danger">极限</span>}
                  {save.allow_commands && <span className="save-tag">作弊</span>}
                  {save.version_name && <span className="save-tag mono">MC {save.version_name}</span>}
                  {save.has_session_lock && <span className="save-tag warn">存在会话锁文件</span>}
                </div>
                <small className="mono">
                  {formatSize(save.size_bytes)}
                  {save.modified_at != null && ` · ${new Date(save.modified_at * 1000).toLocaleString()}`}
                  {!save.has_level_dat && " · 缺少 level.dat"}
                </small>
                {latestFor(save.name) && <small>最近备份 · {latestFor(save.name)}</small>}
              </div>
            </div>
            <div className="tools">
              {save.seed && (
                <button type="button" className="pcl-btn" disabled={disabled}
                  title={`复制世界种子：${save.seed}`}
                  onClick={() => void copySeed(save.seed!)}>复制种子</button>
              )}
              <button type="button" className="pcl-btn pri"
                disabled={disabled || installing || !save.has_level_dat || !canQuickPlay}
                title={!canQuickPlay
                  ? `仅 Minecraft 1.20+ 支持直进存档（当前为 ${instance.game.mc_version}）`
                  : !save.has_level_dat ? "缺少 level.dat，无法直接启动"
                    : installing ? "该版本正在安装中" : `启动游戏并直接进入世界「${displayName}」`}
                onClick={() => launchIntoWorld(save.name)}>启动进入</button>
              <button type="button" className="pcl-btn" disabled={disabled} onClick={() => backup(save.name)}>备份世界</button>
              <button type="button" className="pcl-btn" disabled={disabled} onClick={() => showRestore(save.name)}>还原</button>
              <button type="button" className="pcl-btn warn" disabled={disabled} onClick={() => remove(save.name)}>删除</button>
            </div>
          </div>
        );
      })}
      {saves.data?.length === 0 && !restoreOpen && <div className="blank">
        <p>当前没有世界存档。</p>
        <button type="button" className="btn" disabled={disabled} onClick={() => showRestore()}>还原备份</button>
      </div>}
    </div>
    <div className="tail micro">
      <span>{saves.data ? `共 ${saves.data.length} 个世界存档 · 占用 ${formatSize(saves.data.reduce((sum, s) => sum + s.size_bytes, 0))}` : ""}</span>
      <span>还原或删除存档需二次确认</span>
    </div>
  </>;
}
