/** PCL2 对标版本资源管理：0ms 乐观启停与删除、行内版本更新徽标与一键更新、实时搜索、Shift 连选及底栏撤销。 */
import { useEffect, useMemo, useRef, useState } from "react";
import { dmcCall } from "@/api/dmc";
import type { InstanceRecord, InstanceSubdirKind } from "@/api/types";
import { openContentMarket } from "@/pages/downloads/navigation";
import {
  modListKey,
  modUpdatesKey,
  peekCached,
  setCached,
} from "@/state/dataCache";
import { useAppStore } from "@/state/store";
import {
  applyModUpdates,
  formatModError,
  removeModsInstant,
  toggleModsInstant,
  undoRemoveInstant,
  type InstalledMod,
  type ModUpdateItem,
  type UndoRemoveInfo,
  type UpdatePlan,
} from "./modActions";
import { ModRow, PackFiles, shortVersion } from "./ModListParts";
import { useQuery } from "./operations";

type Category = "mod" | "resourcepack" | "shader";
type ModFilter = "all" | "enabled" | "disabled" | "updatable";

const categories = { mod: "模组", resourcepack: "资源包", shader: "光影包" } as const;
const folderFor: Record<Category, InstanceSubdirKind> = {
  mod: "mods", resourcepack: "resource_packs", shader: "shader_packs",
};
const baseFileName = (fileName: string) => fileName.replace(/\.disabled$/i, "");

export default function ResourcesTab({ instance, onFolderKind }: {
  instance: InstanceRecord; onFolderKind?: (kind: InstanceSubdirKind) => void;
}) {
  const { navigate, pushToast } = useAppStore();
  const [category, setCategory] = useState<Category>("mod");
  const [filter, setFilter] = useState<ModFilter>("all");
  const [query, setQuery] = useState("");
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const [expanded, setExpanded] = useState<string | null>(null);
  const [checkingUpdates, setCheckingUpdates] = useState(false);
  const [upToDateFlash, setUpToDateFlash] = useState(false);
  const [updatingFiles, setUpdatingFiles] = useState<Set<string>>(new Set());
  const [updatePlan, setUpdatePlan] = useState<UpdatePlan | null>(() =>
    peekCached<UpdatePlan>(modUpdatesKey(instance.id)) ?? null);
  const [actionError, setActionError] = useState("");
  const [undoInfo, setUndoInfo] = useState<UndoRemoveInfo | null>(null);
  const lastClickedIdx = useRef<number | null>(null);
  const undoTimer = useRef<number | null>(null);
  const flashTimer = useRef<number | null>(null);

  const params = { instance_id: instance.id };
  const mods = useQuery(() => dmcCall<InstalledMod[]>("mod.list", params),
    [instance.id], modListKey(instance.id));

  useEffect(() => {
    setUpdatePlan(peekCached<UpdatePlan>(modUpdatesKey(instance.id)) ?? null);
    setUpToDateFlash(false);
  }, [instance.id]);

  useEffect(() => () => {
    if (undoTimer.current) window.clearTimeout(undoTimer.current);
    if (flashTimer.current) window.clearTimeout(flashTimer.current);
  }, []);

  const allMods = useMemo(() => mods.data ?? [], [mods.data]);
  const enabledCount = useMemo(() => allMods.filter((m) => m.enabled).length, [allMods]);
  const disabledCount = allMods.length - enabledCount;

  const updateByFile = useMemo(() => {
    const map = new Map<string, ModUpdateItem>();
    for (const item of updatePlan?.updatable ?? []) map.set(item.installed.file_name, item);
    return map;
  }, [updatePlan]);
  const manualSet = useMemo(() => new Set(updatePlan?.needs_manual_selection ?? []), [updatePlan]);
  const updatableMods = useMemo(
    () => allMods.map((mod) => updateByFile.get(mod.file_name)).filter((x): x is ModUpdateItem => Boolean(x)),
    [allMods, updateByFile],
  );
  const updatableCount = updatableMods.length;

  useEffect(() => {
    if (filter === "updatable" && updatableCount === 0) setFilter("all");
  }, [filter, updatableCount]);

  const q = query.trim().toLowerCase();
  const visible = useMemo(() => allMods.filter((mod) => {
    if (filter === "enabled" && !mod.enabled) return false;
    if (filter === "disabled" && mod.enabled) return false;
    if (filter === "updatable" && !updateByFile.has(mod.file_name)) return false;
    if (!q) return true;
    const hay = `${mod.display_name ?? ""} ${mod.mod_id ?? ""} ${mod.file_name} ${mod.description ?? ""}`.toLowerCase();
    return hay.includes(q);
  }), [allMods, filter, q, updateByFile]);

  const picked = visible.filter((mod) => selected.has(baseFileName(mod.file_name)));
  const pickedUpdates = picked
    .map((mod) => updateByFile.get(mod.file_name))
    .filter((item): item is ModUpdateItem => Boolean(item));

  function clearUndo() {
    if (undoTimer.current) window.clearTimeout(undoTimer.current);
    undoTimer.current = null;
    setUndoInfo(null);
  }

  function showUndo(info: UndoRemoveInfo) {
    clearUndo();
    setUndoInfo(info);
    undoTimer.current = window.setTimeout(() => setUndoInfo(null), 9000);
  }

  function focusCategory(next: Category) {
    setCategory(next);
    onFolderKind?.(folderFor[next]);
    setSelected(new Set());
    setExpanded(null);
    setQuery("");
  }

  function handleCheck(index: number, key: string, checked: boolean, shiftKey: boolean) {
    setSelected((current) => {
      const next = new Set(current);
      const [start, end] = shiftKey && lastClickedIdx.current !== null
        ? [Math.min(lastClickedIdx.current, index), Math.max(lastClickedIdx.current, index)] : [index, index];
      for (let i = start; i <= end; i += 1) {
        const k = i === index ? key : visible[i] ? baseFileName(visible[i].file_name) : "";
        if (!k) continue;
        if (checked) next.add(k); else next.delete(k);
      }
      return next;
    });
    lastClickedIdx.current = index;
  }

  function toggleInstant(items: InstalledMod[], enable: boolean) {
    setActionError("");
    clearUndo();
    toggleModsInstant(instance.id, items.map((m) => m.file_name), enable, { onError: setActionError });
    setUpdatePlan(peekCached<UpdatePlan>(modUpdatesKey(instance.id)) ?? null);
    if (items.length > 1) setSelected(new Set());
  }

  function removeInstant(items: InstalledMod[]) {
    setActionError("");
    clearUndo();
    const payload = items.map((item) => ({
      fileName: item.file_name,
      displayName: item.display_name || item.file_name.replace(/\.jar(?:\.disabled)?$/i, ""),
    }));
    removeModsInstant(instance.id, payload, { onUndoReady: showUndo, onError: setActionError });
    setUpdatePlan(peekCached<UpdatePlan>(modUpdatesKey(instance.id)) ?? null);
    setSelected((current) => {
      const next = new Set(current);
      for (const item of items) next.delete(baseFileName(item.file_name));
      return next;
    });
    if (expanded && items.some((m) => baseFileName(m.file_name) === expanded)) setExpanded(null);
  }

  async function checkUpdates() {
    if (checkingUpdates || updatingFiles.size > 0) return;
    setActionError("");
    setCheckingUpdates(true);
    setUpToDateFlash(false);
    try {
      const plan = await dmcCall<UpdatePlan>("mod.plan_updates", params);
      setCached(modUpdatesKey(instance.id), plan);
      setUpdatePlan(plan);
      if (plan.updatable.length > 0) {
        pushToast({ tone: "info", message: `发现 ${plan.updatable.length} 个模组可更新，可在列表中一键更新` });
      } else {
        setUpToDateFlash(true);
        if (flashTimer.current) window.clearTimeout(flashTimer.current);
        flashTimer.current = window.setTimeout(() => setUpToDateFlash(false), 3500);
        const msg = plan.up_to_date.length > 0
          ? `当前 ${plan.up_to_date.length} 个模组均已是兼容最新版`
          : "未在 Modrinth 匹配到可自动更新的模组";
        pushToast({ tone: "success", message: msg });
      }
    } catch (failure) {
      setActionError(formatModError(failure));
    } finally {
      setCheckingUpdates(false);
    }
  }

  async function runUpdates(items: ModUpdateItem[]) {
    if (!items.length) return;
    const names = items.map((item) => item.installed.file_name);
    if (names.some((name) => updatingFiles.has(name))) return;
    setActionError("");
    clearUndo();
    setUpdatingFiles((prev) => new Set([...prev, ...names]));
    try {
      await applyModUpdates(instance.id, items);
      setUpdatePlan(peekCached<UpdatePlan>(modUpdatesKey(instance.id)) ?? null);
      if (items.length > 1) setSelected(new Set());
      const label = items.length === 1
        ? `已更新「${items[0].installed.display_name || items[0].installed.file_name}」至 v${shortVersion(items[0].latest.version_number)}`
        : `已更新 ${items.length} 个模组`;
      pushToast({ tone: "success", message: label });
    } catch (failure) {
      setActionError(formatModError(failure));
    } finally {
      setUpdatingFiles((prev) => {
        const next = new Set(prev);
        for (const name of names) next.delete(name);
        return next;
      });
    }
  }

  const filterMeta: { key: ModFilter; label: string; count: number }[] = [
    { key: "all", label: "全部", count: allMods.length },
    { key: "enabled", label: "启用", count: enabledCount },
    { key: "disabled", label: "禁用", count: disabledCount },
    ...(updatableCount > 0 ? [{ key: "updatable" as const, label: "可更新", count: updatableCount }] : []),
  ];

  return <>
    <div className="res-toolbar">
      <div className="res-toolbar-left">
        {category === "mod" && <label className="res-all-label" title="全选当前列表">
          <input className="res-check" type="checkbox" disabled={!visible.length}
            checked={visible.length > 0 && picked.length === visible.length}
            onChange={(event) => {
              setSelected(event.target.checked ? new Set(visible.map((m) => baseFileName(m.file_name))) : new Set());
              lastClickedIdx.current = null;
            }} />
        </label>}
        <div className="res-search-box">
          <svg className="res-search-ico" viewBox="0 0 16 16" aria-hidden="true">
            <circle cx="7" cy="7" r="4.8" fill="none" stroke="currentColor" strokeWidth="1.6" />
            <path d="M10.7 10.7L14.2 14.2" stroke="currentColor" strokeWidth="1.6" strokeLinecap="square" />
          </svg>
          <input type="text" value={query} onChange={(e) => setQuery(e.target.value)}
            placeholder={`搜索${categories[category]}…`} aria-label={`搜索${categories[category]}`} />
          {query && <button type="button" className="res-search-clr" aria-label="清空搜索" onClick={() => setQuery("")}>×</button>}
        </div>
        {category === "mod" && <div className="filter-chips" role="group" aria-label="按状态筛选">
          {filterMeta.map(({ key, label, count }) => <button type="button" key={key}
            className={`chip-btn${filter === key ? " sel" : ""}${key === "updatable" ? " is-upd" : ""}`} aria-pressed={filter === key}
            onClick={() => { setFilter(key); setSelected(new Set()); lastClickedIdx.current = null; }}>
            {label}<span className="chip-cnt mono">{count}</span>
          </button>)}
        </div>}
      </div>
      <div className="res-toolbar-right">
        <button type="button" className="btn dl-jump" onClick={() => { openContentMarket(category, true); navigate("downloads"); }}>
          <svg width="14" height="14" viewBox="0 0 16 16" aria-hidden="true">
            <path fill="currentColor" d="M6.5 1h3v5.5h2.8L8 11.2 3.7 6.5h2.8ZM1 11.5h2.2v2.5h9.6v-2.5H15V16H1Z" />
          </svg>
          下载{categories[category]}
        </button>
        {category === "mod" && (updatableCount > 0 ? <div className="res-upd-group">
          <button type="button" className="btn res-upd-all" disabled={updatingFiles.size > 0}
            onClick={() => void runUpdates(updatableMods)}>
            {updatingFiles.size > 0 ? "更新中…" : `更新全部 (${updatableCount})`}
          </button>
          <button type="button" className="res-ico-btn res-recheck-btn" title="重新检查更新" aria-label="重新检查更新"
            disabled={checkingUpdates || updatingFiles.size > 0} onClick={() => void checkUpdates()}>
            <svg viewBox="0 0 16 16" aria-hidden="true">
              <path fill="none" stroke="currentColor" strokeWidth="1.5" d="M13 8a5 5 0 1 1-1.4-3.5M13 2.5v3h-3" />
            </svg>
          </button>
        </div> : <button type="button" className={`btn${upToDateFlash ? " is-fresh" : ""}`}
          disabled={checkingUpdates || mods.loading || allMods.length === 0} onClick={() => void checkUpdates()}>
          {checkingUpdates ? "检查中…" : upToDateFlash ? "已是最新" : "检查更新"}
        </button>)}
        <div className="sub-pills" role="group" aria-label="资源类型">
          {(Object.keys(categories) as Category[]).map((kind) => <button type="button" key={kind}
            aria-pressed={kind === category} className={kind === category ? "sel" : ""}
            onClick={() => focusCategory(kind)}>{categories[kind]}</button>)}
        </div>
      </div>
    </div>

    {category !== "mod" ? <PackFiles key={category} id={instance.id} category={category} keyword={query} /> : <>
      {(actionError || mods.error) && <div className="notice bad res-inline-alert" role="alert">
        <span>{actionError || mods.error}</span>
        <div className="tools">
          {mods.error && <button type="button" className="btn" onClick={mods.reload}>重试</button>}
          {actionError && <button type="button" className="btn" onClick={() => setActionError("")}>关闭</button>}
        </div>
      </div>}
      <div className="scroll">
        {mods.loading && <p role="status" className="blank">正在读取模组…</p>}
        {!mods.loading && mods.data && !visible.length && <p className="blank">
          {mods.data.length ? "没有符合筛选条件的模组。" : "这个版本还没有模组，可点击右上角「下载模组」添加。"}</p>}
        {visible.map((item, idx) => {
          const name = item.display_name || item.file_name.replace(/\.jar(?:\.disabled)?$/i, "");
          const ver = shortVersion(item.version);
          const baseFile = baseFileName(item.file_name);
          const updateItem = updateByFile.get(item.file_name);
          return <ModRow key={baseFile} instanceId={instance.id} item={item} name={name} ver={ver} baseFile={baseFile}
            isOpen={expanded === baseFile} isPicked={selected.has(baseFile)} updateItem={updateItem}
            needsManualUpdate={manualSet.has(item.file_name)} updating={updatingFiles.has(item.file_name)}
            onCheck={(checked, shiftKey) => handleCheck(idx, baseFile, checked, shiftKey)}
            onToggleExpand={() => setExpanded(expanded === baseFile ? null : baseFile)}
            onToggleEnabled={() => toggleInstant([item], !item.enabled)}
            onUpdate={() => { if (updateItem) void runUpdates([updateItem]); }}
            onRemove={() => removeInstant([item])} />;
        })}
      </div>
      {picked.length > 0 && <div className="batch-float" role="region" aria-label="批量操作">
        <span className="batch-msg">已选 <b>{picked.length}</b> 项</span>
        <button type="button" className="btn" onClick={() => setSelected((cur) => new Set(
          visible.map((m) => baseFileName(m.file_name)).filter((k) => !cur.has(k)),
        ))}>反选</button>
        {pickedUpdates.length > 0 && <button type="button" className="btn res-upd-all" disabled={updatingFiles.size > 0}
          onClick={() => void runUpdates(pickedUpdates)}>更新 ({pickedUpdates.length})</button>}
        <button type="button" className="btn pri" onClick={() => toggleInstant(picked, true)}>启用</button>
        <button type="button" className="btn" onClick={() => toggleInstant(picked, false)}>禁用</button>
        <button type="button" className="btn danger" onClick={() => removeInstant(picked)}>删除</button>
        <button type="button" className="btn" onClick={() => setSelected(new Set())}>取消</button>
      </div>}
      <div className="tail micro">
        <span>
          {q || filter !== "all" ? `显示 ${visible.length} / ` : ""}共 {allMods.length} 个模组
          {disabledCount > 0 ? ` · 已启用 ${enabledCount} / 已禁用 ${disabledCount}` : ""}
          {updatableCount > 0 ? ` · 可更新 ${updatableCount}` : ""}
        </span>
        {undoInfo ? <span className="res-undo-bar">
          已移入回收区（{undoInfo.label}）
          <button type="button" className="res-undo-btn" onClick={() => {
            const snapId = undoInfo.snapshotId;
            clearUndo();
            setActionError("");
            undoRemoveInstant(instance.id, snapId, { onError: setActionError });
          }}>撤销</button>
          <button type="button" className="res-undo-x" aria-label="关闭提示" onClick={clearUndo}>×</button>
        </span> : <span>点击模组查看详情与百科 · Shift 可连选</span>}
      </div>
    </>}
  </>;
}
