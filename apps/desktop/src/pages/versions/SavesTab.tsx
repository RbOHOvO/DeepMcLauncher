/** 读取世界目录、制作备份，并将还原与删除提交桌面审批。 */
import { useState } from "react";
import { dmcCall } from "@/api/dmc";
import type { InstanceRecord } from "@/api/types";
import { SwSelect } from "@/components/SwSelect";
import { savesListKey, syncAfterInstanceMutation } from "@/state/dataCache";
import { useAppStore } from "@/state/store";
import { FileStatus, approvalLabel, formatSize } from "./FileStatus";
import { useOperation, useQuery } from "./operations";

interface SaveSummary {
  name: string;
  size_bytes: number;
  modified_at: number | null;
  has_level_dat: boolean;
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

export default function SavesTab({ instance }: { instance: InstanceRecord }) {
  const instance_id = instance.id;
  const saves = useQuery(() => dmcCall<SaveSummary[]>("saves.list", { instance_id }),
    [instance_id], savesListKey(instance_id));
  const { busy, error, run } = useOperation();
  const { pushToast } = useAppStore();
  const historyKey = `deepminecraft.backups.v1.${instance.id}`;
  const [backups, setBackups] = useState(() => recentBackups(historyKey));
  const latestFor = (name: string) => backups.find((backup) => backup.world === name)?.file;
  const [restoreOpen, setRestoreOpen] = useState(false);
  const [archive, setArchive] = useState("");
  const [target, setTarget] = useState("");
  const disabled = Boolean(busy);

  function backup(save_name: string) {
    void run("正在备份世界…", async () => {
      const result = await dmcCall<{ file_name: string }>("saves.backup", { instance_id, save_name });
      const next = [{ world: save_name, file: result.file_name }, ...backups.filter((item) => item.file !== result.file_name)].slice(0, 32);
      setBackups(next);
      try { localStorage.setItem(historyKey, JSON.stringify(next)); } catch { /* 本次会话仍可选择备份。 */ }
      pushToast({ tone: "success", message: `已备份世界：${result.file_name}` });
    });
  }

  function showRestore(name: string) {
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
      {saves.data?.map((save) => <div className="settingrow" key={save.name}>
        <div><b>{save.name}</b><small className="mono">{formatSize(save.size_bytes)}
          {save.modified_at != null && ` · ${new Date(save.modified_at * 1000).toLocaleString()}`}
          {!save.has_level_dat && " · 缺少 level.dat"}</small>
          {latestFor(save.name) && <small>最近备份 · {latestFor(save.name)}</small>}</div>
        <div className="tools">
          <button className="pcl-btn" disabled={disabled} onClick={() => backup(save.name)}>备份世界</button>
          <button className="pcl-btn" disabled={disabled} onClick={() => showRestore(save.name)}>还原</button>
          <button className="pcl-btn warn" disabled={disabled} onClick={() => remove(save.name)}>删除</button>
        </div>
      </div>)}
      {saves.data?.length === 0 && <p className="blank">这个版本还没有创建过游戏世界。</p>}
    </div>
    <div className="tail micro">
      <span>{saves.data ? `共 ${saves.data.length} 个世界存档 · 占用 ${formatSize(saves.data.reduce((sum, s) => sum + s.size_bytes, 0))}` : ""}</span>
      <span>还原或删除存档需二次确认</span>
    </div>
  </>;
}
