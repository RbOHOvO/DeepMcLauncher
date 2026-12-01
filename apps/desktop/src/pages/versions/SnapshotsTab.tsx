/** 版本配置快照管理：自动预检回滚、操作来源语义标签、0ms 乐观删除与 Shift 批量清理（不触及世界存档）。 */
import { useEffect, useMemo, useRef, useState } from "react";
import { dmcCall } from "@/api/dmc";
import type { InstanceRecord } from "@/api/types";
import { fetchCached, peekCached, setCached, snapshotListKey, syncAfterInstanceMutation } from "@/state/dataCache";
import { useAppActions } from "@/state/store";
import { formatModError } from "./modActions";
import { useOperation, useQuery } from "./operations";

interface Snapshot {
  snapshot_id: string;
  created_at: number;
  base_rev: number;
  op_kind: string;
  mods_count: number;
  config_files_count: number;
}

interface Preflight {
  snapshot_id: string;
  missing_local_files: string[];
  restorable_from_trash: string[];
  downloadable_from_remote: string[];
  config_files_count: number;
}

type Recovery = "NoPendingOp" | { Recovered: { restored_files: number; removed_new_files: number } }
  | { NeedsUserConfirmation: { unknown_files: string[]; missing_backups: string[] } };

const OP_LABELS: Record<string, string> = {
  manual_snapshot: "手动备份",
  manual: "手动备份",
  toggle_mod: "启停模组",
  remove_mod: "移除模组",
  install_mod: "安装模组",
  batch_mod_update: "更新模组",
  install_missing_deps: "补齐前置",
  "instance.update": "版本设置",
  instance_update: "版本设置",
  rollback: "配置回退",
  "snapshot.rollback": "配置回退",
  clone_apply: "应用副本",
};

function labelForOp(kind: string): string {
  return OP_LABELS[kind] ?? "自动记录";
}

const deleteQueues = new Map<string, Promise<void>>();

export default function SnapshotsTab({ instance }: { instance: InstanceRecord }) {
  const instance_id = instance.id;
  const snapshots = useQuery(() => dmcCall<Snapshot[]>("snapshot.list", { instance_id }),
    snapshotListKey(instance_id));
  const { busy, error, run } = useOperation();
  const { pushToast, refreshAll } = useAppActions();
  const [missing, setMissing] = useState<Preflight | null>(null);
  const [recovery, setRecovery] = useState("");
  const [creating, setCreating] = useState(false);
  const [actionError, setActionError] = useState("");
  const [selected, setSelected] = useState<Set<string>>(() => new Set());
  const aliveRef = useRef(true);
  const lastClickedIdx = useRef<number | null>(null);
  const items = useMemo(() => snapshots.data ?? [], [snapshots.data]);
  const picked = items.filter((item) => selected.has(item.snapshot_id));
  const disabled = Boolean(busy);

  useEffect(() => {
    aliveRef.current = true;
    return () => { aliveRef.current = false; };
  }, []);

  useEffect(() => {
    setSelected(new Set());
    lastClickedIdx.current = null;
    let alive = true;
    void dmcCall<Recovery>("snapshot.recover_pending_op", { instance_id }).then((result) => {
      if (!alive || result === "NoPendingOp") return;
      if ("Recovered" in result) {
        setRecovery(`已自动恢复上次中断的写入（还原 ${result.Recovered.restored_files} 个旧文件）。`);
        snapshots.reload();
        void refreshAll();
      } else {
        const { unknown_files, missing_backups } = result.NeedsUserConfirmation;
        setRecovery(`检测到中断写入需人工核对。已更改：${unknown_files.join("、") || "无"}。缺少备份：${missing_backups.join("、") || "无"}。`);
      }
    }).catch(() => {});
    return () => { alive = false; };
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [instance_id]);

  function handleCheck(index: number, id: string, checked: boolean, shiftKey: boolean) {
    setSelected((current) => {
      const next = new Set(current);
      if (shiftKey && lastClickedIdx.current !== null) {
        const start = Math.min(lastClickedIdx.current, index);
        const end = Math.max(lastClickedIdx.current, index);
        for (let i = start; i <= end; i += 1) {
          const entry = items[i];
          if (!entry) continue;
          if (checked) next.add(entry.snapshot_id);
          else next.delete(entry.snapshot_id);
        }
      } else if (checked) {
        next.add(id);
      } else {
        next.delete(id);
      }
      return next;
    });
    lastClickedIdx.current = index;
  }

  async function createSnapshotNow() {
    if (creating || disabled) return;
    setActionError("");
    setCreating(true);
    try {
      await dmcCall("snapshot.create", { instance_id });
      await fetchCached(
        snapshotListKey(instance_id),
        () => dmcCall<Snapshot[]>("snapshot.list", { instance_id }),
        { force: true },
      );
      pushToast({ tone: "success", message: "已记录当前配置" });
    } catch (failure) {
      if (aliveRef.current) setActionError(formatModError(failure));
    } finally {
      if (aliveRef.current) setCreating(false);
    }
  }

  function deleteSnapshotsInstant(ids: string[]) {
    if (!ids.length) return;
    setActionError("");
    const removeSet = new Set(ids);
    const current = peekCached<Snapshot[]>(snapshotListKey(instance_id)) ?? [];
    setCached(snapshotListKey(instance_id), current.filter((item) => !removeSet.has(item.snapshot_id)));
    setSelected((prev) => {
      const next = new Set(prev);
      for (const id of ids) next.delete(id);
      return next;
    });
    if (missing && removeSet.has(missing.snapshot_id)) setMissing(null);

    const prevTail = deleteQueues.get(instance_id) ?? Promise.resolve();
    const nextTail = prevTail.then(async () => {
      try {
        for (const snapshot_id of ids) {
          await dmcCall("snapshot.delete", { instance_id, snapshot_id });
        }
      } catch (failure) {
        if (aliveRef.current) setActionError(formatModError(failure));
        await fetchCached(
          snapshotListKey(instance_id),
          () => dmcCall<Snapshot[]>("snapshot.list", { instance_id }),
          { force: true },
        ).catch(() => undefined);
      }
    });
    deleteQueues.set(instance_id, nextTail.catch(() => undefined));
  }

  function rollbackWithPreflight(snapshot_id: string) {
    setMissing(null);
    setActionError("");
    void run("正在退回配置…", async () => {
      const check = await dmcCall<Preflight>("snapshot.preflight", { instance_id, snapshot_id });
      if (check.missing_local_files.length) {
        setMissing(check);
        return;
      }
      await dmcCall("snapshot.rollback", { instance_id, snapshot_id, skip_missing: false });
      await refreshAll();
      syncAfterInstanceMutation(instance_id, { mods: true, snapshots: true, trash: true });
      pushToast({ tone: "success", message: "已退回所选配置快照" });
    });
  }

  const combinedError = actionError || error || snapshots.error;
  return <>
    <div className="section-bar">
      <div className="snap-head-left">
        {items.length > 0 && <label className="res-all-label" title="全选快照">
          <input className="res-check" type="checkbox"
            checked={items.length > 0 && picked.length === items.length}
            onChange={(event) => {
              setSelected(event.target.checked ? new Set(items.map((item) => item.snapshot_id)) : new Set());
              lastClickedIdx.current = null;
            }} />
        </label>}
        <div><h3>配置快照</h3><small className="micro">仅记录模组与启动设置，回退或删除均不会影响世界存档</small></div>
      </div>
      <button type="button" className="btn" disabled={disabled || creating} onClick={() => void createSnapshotNow()}>
        {creating ? "记录中…" : "记录当前配置"}
      </button>
    </div>
    {busy && <p className="notice res-inline-alert" role="status">{busy}</p>}
    {combinedError && <div className="notice bad res-inline-alert" role="alert">
      <span>{combinedError}</span>
      {actionError && <button type="button" className="btn" onClick={() => setActionError("")}>关闭</button>}
    </div>}
    <div className="scroll">
      {recovery && <p className="notice" role="status">{recovery}</p>}
      {snapshots.loading && <p role="status" className="blank">正在读取快照…</p>}
      {items.map((snapshot, idx) => {
        const isPicked = selected.has(snapshot.snapshot_id);
        return <div className={`snap-row${isPicked ? " is-picked" : ""}`} key={snapshot.snapshot_id}>
          <input className="res-check" type="checkbox" aria-label={`选择修订 ${snapshot.base_rev} 快照`} checked={isPicked}
            onChange={(event) => handleCheck(idx, snapshot.snapshot_id, event.target.checked, (event.nativeEvent as MouseEvent).shiftKey)} />
          <div className="snap-info">
            <b>
              <span>{new Date(snapshot.created_at * 1000).toLocaleString()}</span>
              <span className="snap-tag">{labelForOp(snapshot.op_kind)}</span>
            </b>
            <small className="mono">修订 {snapshot.base_rev} · {snapshot.mods_count} 个模组 · {snapshot.config_files_count} 个配置文件</small>
          </div>
          <div className="snap-actions">
            <button type="button" className="btn" disabled={disabled}
              onClick={() => rollbackWithPreflight(snapshot.snapshot_id)}>退回此配置</button>
            <button type="button" className="res-ico-btn del" title="删除此快照" aria-label={`删除修订 ${snapshot.base_rev} 快照`}
              disabled={disabled} onClick={() => deleteSnapshotsInstant([snapshot.snapshot_id])}>
              <svg viewBox="0 0 16 16" aria-hidden="true">
                <path fill="none" stroke="currentColor" strokeWidth="1.45" d="M2.5 4.2h11M5.8 4.2V2.7h4.4v1.5M4.2 4.2l.6 9.3h6.4l.6-9.3M6.7 6.8v4.5M9.3 6.8v4.5" />
              </svg>
            </button>
          </div>
        </div>;
      })}
      {!snapshots.loading && items.length === 0 && <p className="blank">尚无配置快照。增删模组或点击右上角「记录当前配置」会自动生成。</p>}
    </div>
    {picked.length > 0 && <div className="batch-float" role="region" aria-label="批量管理快照">
      <span className="batch-msg">已选 <b>{picked.length}</b> 份</span>
      <button type="button" className="btn" onClick={() => setSelected((cur) => new Set(
        items.map((item) => item.snapshot_id).filter((id) => !cur.has(id)),
      ))}>反选</button>
      <button type="button" className="btn danger" disabled={disabled}
        onClick={() => deleteSnapshotsInstant(picked.map((item) => item.snapshot_id))}>删除所选</button>
      <button type="button" className="btn" onClick={() => setSelected(new Set())}>取消</button>
    </div>}
    {missing ? <div className="notice bad tail" role="alert">
      <div><strong>无法退回配置 · ROLLBACK_MISSING_FILES</strong>
        <span className="micro"> 缺少文件：{missing.missing_local_files.join("、")}</span></div>
      <div className="tools"><button type="button" className="btn" onClick={() => setMissing(null)}>知道了</button></div>
    </div> : <div className="tail micro">
      <span>共 {items.length} 份配置快照</span>
      <span>支持勾选或 Shift 连选批量清理 · 移除的旧模组暂存回收区</span>
    </div>}
  </>;
}
