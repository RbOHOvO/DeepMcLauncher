//! 管理版本资源的品类、搜索索引和跨行选择。
import { preloadOnIntent } from "@/components/preloadable";
import { ModsDepsPanel, PackFiles } from "./chunks";
import { memo, startTransition, Suspense, useCallback, useDeferredValue, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { dmcCall } from "@/api/dmc";
import type { InstanceRecord, InstanceSubdirKind, LocalResourceKind } from "@/api/types";
import { copyToClipboard } from "@/pages/assistant/assistantMenus";
import { openContentMarket } from "@/pages/downloads/navigation";
import { modListKey } from "@/state/dataCache";
import { clearIgnoredDeps } from "@/state/ignoredDeps";
import { useAppActions } from "@/state/store";
import { formatModListMarkdown } from "./exportModList";
import { baseFileName, type InstalledMod, type ModUpdateItem } from "./modFiles";
import { resolveMissingModIcons } from "./modIcons";
import { ResourceModRows, type IndexedMod } from "./ResourceModRows";
import { useModOperations } from "./useModOperations";
import { ModsDepsChip, useInstanceMissingDeps } from "./ModsDepsInline";
import { useQuery } from "./operations";
import { setActiveResourceDropTarget } from "./resourceDropTarget";

type Category = "mod" | "resourcepack" | "shader";
type ModFilter = "all" | "enabled" | "disabled" | "updatable";

const categories = { mod: "模组", resourcepack: "资源包", shader: "光影包" } as const;
const folderFor: Record<Category, LocalResourceKind> = {
  mod: "mods", resourcepack: "resource_packs", shader: "shader_packs",
};

function ResourcesTab({ instance, active = true, installingCore = false, onFolderKind }: {
  instance: InstanceRecord;
  active?: boolean;
  installingCore?: boolean;
  onFolderKind?: (kind: InstanceSubdirKind) => void;
}) {
  const { navigate, pushToast } = useAppActions();
  const [category, setCategory] = useState<Category>("mod");
  const [filter, setFilter] = useState<ModFilter>("all");
  const [query, setQuery] = useState("");
  const [selected, setSelected] = useState<Set<string>>(() => new Set());
  const [expanded, setExpanded] = useState<string | null>(null);
  const [depsOpen, setDepsOpen] = useState(false);
  const deps = useInstanceMissingDeps(instance.id);
  const {
    updatePlan, checkingUpdates, updatingFiles, upToDateFlash, checkUpdates, runUpdates,
    toggleInstant, removeInstant, handleToggleSingle, handleUpdateSingle, handleRemoveSingle,
    undoInfo, clearUndo, undoRemove, actionError, setActionError,
  } = useModOperations(instance.id, instance.mutation_rev, setSelected, setExpanded);
  const lastClickedFile = useRef<string | null>(null);
  const mods = useQuery(() => dmcCall<InstalledMod[]>("mod.list", { instance_id: instance.id }),
    modListKey(instance.id));

  useEffect(() => {
    setSelected(new Set());
    setExpanded(null);
    setDepsOpen(false);
    lastClickedFile.current = null;
  }, [instance.id]);

  useEffect(() => {
    if (deps.activeDeps.length === 0 && depsOpen) setDepsOpen(false);
  }, [deps.activeDeps.length, depsOpen]);

  useEffect(() => {
    setActiveResourceDropTarget(active ? folderFor[category] : null);
    return () => setActiveResourceDropTarget(null);
  }, [active, category]);

  const allMods = useMemo(() => mods.data ?? [], [mods.data]);
  useEffect(() => {
    if (allMods.some((m) => !m.icon_data_url && !m.icon_url)) {
      void resolveMissingModIcons(instance.id, allMods);
    }
  }, [instance.id, allMods]);
  const enabledCount = useMemo(() => allMods.reduce((count, mod) => count + Number(mod.enabled), 0), [allMods]);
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

  // 输入框先响应按键，昂贵的全列表匹配和行渲染可留到下一帧。
  const deferredQuery = useDeferredValue(query);
  const q = deferredQuery.trim().toLowerCase();
  const index = useMemo<IndexedMod[]>(() => allMods.map((item) => ({
    item,
    baseFile: baseFileName(item.file_name),
    searchText: `${item.display_name ?? ""} ${item.mod_id ?? ""} ${item.file_name} ${item.description ?? ""}`.toLowerCase(),
  })), [allMods]);
  const visible = useMemo(() => {
    if (filter === "all" && !q) return index;
    return index.filter(({ item, searchText }) => {
      if (filter === "enabled" && !item.enabled) return false;
      if (filter === "disabled" && item.enabled) return false;
      if (filter === "updatable" && !updateByFile.has(item.file_name)) return false;
      return !q || searchText.includes(q);
    });
  }, [index, filter, q, updateByFile]);

  const visibleRef = useRef(visible);
  useLayoutEffect(() => { visibleRef.current = visible; }, [visible]);
  const picked = useMemo(() => {
    const items: InstalledMod[] = [];
    if (selected.size) {
      for (const { item } of visible) if (selected.has(item.file_name)) items.push(item);
    }
    return items;
  }, [visible, selected]);
  const pickedUpdates = useMemo(
    () => picked.map((mod) => updateByFile.get(mod.file_name)).filter((item): item is ModUpdateItem => Boolean(item)),
    [picked, updateByFile],
  );

  function focusCategory(next: Category) {
    setCategory(next);
    onFolderKind?.(folderFor[next]);
    setSelected(new Set());
    setExpanded(null);
    setQuery("");
  }

  const handleCheck = useCallback((fileName: string, checked: boolean, shiftKey: boolean) => {
    // Track the anchor by filename so reordering or filtering the list never selects an unrelated range.
    const anchor = lastClickedFile.current;
    let keys = [fileName];
    if (shiftKey && anchor && anchor !== fileName) {
      const list = visibleRef.current;
      const from = list.findIndex(({ item }) => item.file_name === anchor);
      const to = list.findIndex(({ item }) => item.file_name === fileName);
      if (from >= 0 && to >= 0) {
        keys = list.slice(Math.min(from, to), Math.max(from, to) + 1).map(({ item }) => item.file_name);
      }
    }
    lastClickedFile.current = fileName;
    setSelected((current) => {
      const next = new Set(current);
      for (const key of keys) {
        if (checked) next.add(key);
        else next.delete(key);
      }
      return next;
    });
  }, []);

  const handleToggleExpand = useCallback((fileName: string) => {
    setExpanded((cur) => (cur === fileName ? null : fileName));
  }, []);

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
              setSelected(event.target.checked ? new Set(visible.map(({ item }) => item.file_name)) : new Set());
              lastClickedFile.current = null;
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
            onClick={() => { setFilter(key); setSelected(new Set()); lastClickedFile.current = null; }}>
            {label}<span className="chip-cnt mono">{count}</span>
          </button>)}
          <ModsDepsChip count={deps.activeDeps.length} open={depsOpen} onToggle={() => setDepsOpen((v) => !v)} />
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
        {category === "mod" && <button type="button" className="btn"
          disabled={mods.loading || allMods.length === 0}
          title="复制当前版本模组的 Markdown 表格清单"
          onClick={async () => {
            const md = formatModListMarkdown(instance, allMods);
            if (await copyToClipboard(md)) {
              pushToast({ tone: "success", message: `已复制 ${allMods.length} 个模组清单到剪贴板` });
            } else {
              pushToast({ tone: "error", message: "无法写入系统剪贴板" });
            }
          }}>导出清单</button>}
        <div className="sub-pills" role="group" aria-label="资源类型">
          {(Object.keys(categories) as Category[]).map((kind) => <button type="button" key={kind}
            aria-pressed={kind === category} className={kind === category ? "sel" : ""}
            {...preloadOnIntent(kind === "mod" ? ModsDepsPanel.preload : PackFiles.preload)}
            onClick={() => startTransition(() => focusCategory(kind))}>{categories[kind]}</button>)}
        </div>
      </div>
    </div>

    {category !== "mod" ? <PackFiles.Component key={category} id={instance.id} category={category} keyword={deferredQuery} /> : <>
      {depsOpen && deps.activeDeps.length > 0 && (
        <Suspense fallback={null}>
          <ModsDepsPanel.Component instance={instance} installingCore={installingCore} deps={deps} onClose={() => setDepsOpen(false)} />
        </Suspense>
      )}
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
        <ResourceModRows
          instanceId={instance.id}
          visible={visible}
          expanded={expanded}
          selected={selected}
          updateByFile={updateByFile}
          manualSet={manualSet}
          updatingFiles={updatingFiles}
          onCheck={handleCheck}
          onToggleExpand={handleToggleExpand}
          onToggleEnabled={handleToggleSingle}
          onUpdate={handleUpdateSingle}
          onRemove={handleRemoveSingle}
        />
      </div>
      {picked.length > 0 && <div className="batch-float" role="region" aria-label="批量操作">
        <span className="batch-msg">已选 <b>{picked.length}</b> 项</span>
        <button type="button" className="btn" onClick={() => setSelected((cur) => new Set(
          visible.map(({ item }) => item.file_name).filter((k) => !cur.has(k)),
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
          {deps.ignoredDeps.length > 0 && <>{" · 已忽略 "}{deps.ignoredDeps.length}{" 项前置 "}<button type="button"
            className="v-deps-restore-btn" {...preloadOnIntent(ModsDepsPanel.preload)} onClick={() => { clearIgnoredDeps(instance.id); setDepsOpen(true); }}>恢复</button></>}
        </span>
        {undoInfo ? <span className="res-undo-bar">
          已移入回收区（{undoInfo.label}）
          <button type="button" className="res-undo-btn" onClick={undoRemove}>撤销</button>
          <button type="button" className="res-undo-x" aria-label="关闭提示" onClick={clearUndo}>×</button>
        </span> : <span>点击查看详情 · Shift 连选 · 拖入 .jar / .zip 可直接添加</span>}
      </div>
    </>}
  </>;
}

export default memo(ResourcesTab);
