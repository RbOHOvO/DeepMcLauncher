/** 处理当前版本的模组写操作、更新计划和撤销期限；异步完成后只更新对应版本的面板。 */
import { useCallback, useEffect, useRef, useState, type Dispatch, type SetStateAction } from "react";
import { dmcCall } from "@/api/dmc";
import { cacheGeneration, modListKey, modUpdatesKey, peekCached, setCached } from "@/state/dataCache";
import { useAppActions } from "@/state/store";
import {
  applyModUpdates, formatModError, hasPendingModMutation, removeModsInstant, toggleModsInstant, undoRemoveInstant,
  type UndoRemoveInfo,
} from "./modActions";
import type { InstalledMod, ModUpdateItem, UpdatePlan } from "./modFiles";
import { shortVersion } from "./ModListParts";

export function useModOperations(
  instanceId: string,
  revision: number,
  setSelected: Dispatch<SetStateAction<Set<string>>>,
  setExpanded: Dispatch<SetStateAction<string | null>>,
) {
  const { pushToast, refreshAll } = useAppActions();
  const [checkingUpdates, setCheckingUpdates] = useState(false);
  const [upToDateFlash, setUpToDateFlash] = useState(false);
  const [updatingFiles, setUpdatingFiles] = useState<Set<string>>(() => new Set());
  const [updatePlan, setUpdatePlan] = useState<UpdatePlan | null>(() =>
    peekCached<UpdatePlan>(modUpdatesKey(instanceId)) ?? null);
  const [actionError, setActionError] = useState("");
  const [undoInfo, setUndoInfo] = useState<UndoRemoveInfo | null>(null);
  const aliveRef = useRef(true);
  const instanceIdRef = useRef(instanceId);
  instanceIdRef.current = instanceId;
  const revisionRef = useRef(revision);
  revisionRef.current = revision;
  const activeCheck = useRef<symbol | null>(null);
  const updateWrites = useRef(0);
  const updatingFilesRef = useRef(updatingFiles);
  updatingFilesRef.current = updatingFiles;
  const undoTimer = useRef<number | null>(null);
  const flashTimer = useRef<number | null>(null);

  const clearUndo = useCallback(() => {
    if (undoTimer.current !== null) window.clearTimeout(undoTimer.current);
    undoTimer.current = null;
    setUndoInfo(null);
  }, []);

  useEffect(() => {
    setUpdatePlan(peekCached<UpdatePlan>(modUpdatesKey(instanceId)) ?? null);
    setUpToDateFlash(false);
    activeCheck.current = null;
    setCheckingUpdates(false);
    setUpdatingFiles(new Set());
    setActionError("");
    clearUndo();
  }, [instanceId, clearUndo]);

  useEffect(() => {
    aliveRef.current = true;
    return () => {
      aliveRef.current = false;
      if (undoTimer.current !== null) window.clearTimeout(undoTimer.current);
      if (flashTimer.current !== null) window.clearTimeout(flashTimer.current);
    };
  }, []);

  const safeSetActionError = useCallback((message: string) => {
    if (aliveRef.current) setActionError(message);
  }, []);

  const showUndo = useCallback((info: UndoRemoveInfo) => {
    if (!aliveRef.current) return;
    clearUndo();
    setUndoInfo(info);
    undoTimer.current = window.setTimeout(() => {
      undoTimer.current = null;
      if (aliveRef.current) setUndoInfo(null);
    }, 9000);
  }, [clearUndo]);

  const toggleInstant = useCallback((items: InstalledMod[], enable: boolean) => {
    const targetId = instanceIdRef.current;
    setActionError("");
    clearUndo();
    toggleModsInstant(targetId, items.map((m) => m.file_name), enable, {
      onError: (message) => {
        if (aliveRef.current && instanceIdRef.current === targetId) {
          setUpdatePlan(peekCached<UpdatePlan>(modUpdatesKey(targetId)) ?? null);
          safeSetActionError(message);
        }
      },
      onSettled: () => { void refreshAll(); },
    });
    setUpdatePlan(peekCached<UpdatePlan>(modUpdatesKey(targetId)) ?? null);
    setSelected((current) => {
      const next = new Set(current);
      for (const item of items) if (item.enabled !== enable) next.delete(item.file_name);
      return next;
    });
  }, [clearUndo, refreshAll, safeSetActionError, setSelected]);

  const removeInstant = useCallback((items: InstalledMod[]) => {
    const targetId = instanceIdRef.current;
    setActionError("");
    clearUndo();
    const payload = items.map((item) => ({
      fileName: item.file_name,
      displayName: item.display_name || item.file_name.replace(/\.jar(?:\.disabled)?$/i, ""),
    }));
    removeModsInstant(targetId, payload, {
      onUndoReady: (info) => {
        if (instanceIdRef.current === targetId) showUndo(info);
      },
      onError: (message) => {
        if (aliveRef.current && instanceIdRef.current === targetId) {
          setUpdatePlan(peekCached<UpdatePlan>(modUpdatesKey(targetId)) ?? null);
          safeSetActionError(message);
        }
      },
      onSettled: () => { void refreshAll(); },
    });
    setUpdatePlan(peekCached<UpdatePlan>(modUpdatesKey(targetId)) ?? null);
    setSelected((current) => {
      const next = new Set(current);
      for (const item of items) next.delete(item.file_name);
      return next;
    });
    setExpanded((cur) => (cur && items.some((m) => m.file_name === cur) ? null : cur));
  }, [clearUndo, refreshAll, safeSetActionError, showUndo, setExpanded, setSelected]);

  async function checkUpdates() {
    if (activeCheck.current || updateWrites.current || hasPendingModMutation(instanceId)) return;
    const targetId = instanceId;
    const token = Symbol();
    activeCheck.current = token;
    const listKey = modListKey(targetId);
    const generation = cacheGeneration(listKey);
    const isCurrent = () => activeCheck.current === token && aliveRef.current
      && instanceIdRef.current === targetId && revisionRef.current === revision
      && cacheGeneration(listKey) === generation && !hasPendingModMutation(targetId) && !updateWrites.current;
    setActionError("");
    setCheckingUpdates(true);
    setUpToDateFlash(false);
    try {
      const plan = await dmcCall<UpdatePlan>("mod.plan_updates", { instance_id: targetId });
      if (!isCurrent()) return;
      setCached(modUpdatesKey(targetId), plan);
      setUpdatePlan(plan);
      if (plan.updatable.length > 0) {
        pushToast({ tone: "info", message: `发现 ${plan.updatable.length} 个模组可更新，可在列表中一键更新` });
      } else {
        setUpToDateFlash(true);
        if (flashTimer.current !== null) window.clearTimeout(flashTimer.current);
        flashTimer.current = window.setTimeout(() => {
          flashTimer.current = null;
          if (aliveRef.current) setUpToDateFlash(false);
        }, 3500);
        const msg = plan.up_to_date.length > 0
          ? `当前 ${plan.up_to_date.length} 个模组均已是兼容最新版`
          : "未在 Modrinth 匹配到可自动更新的模组";
        pushToast({ tone: "success", message: msg });
      }
    } catch (failure) {
      if (isCurrent()) setActionError(formatModError(failure));
    } finally {
      if (activeCheck.current === token) {
        activeCheck.current = null;
        if (aliveRef.current) setCheckingUpdates(false);
      }
    }
  }

  const runUpdates = useCallback(async (items: ModUpdateItem[]) => {
    if (!items.length) return;
    const names = items.map((item) => item.installed.file_name);
    if (names.some((name) => updatingFilesRef.current.has(name))) return;
    const targetId = instanceIdRef.current;
    setActionError("");
    clearUndo();
    activeCheck.current = null;
    setCheckingUpdates(false);
    updateWrites.current++;
    setUpdatingFiles((prev) => new Set([...prev, ...names]));
    try {
      await applyModUpdates(targetId, items);
      void refreshAll();
      if (aliveRef.current && instanceIdRef.current === targetId) {
        setUpdatePlan(peekCached<UpdatePlan>(modUpdatesKey(targetId)) ?? null);
        if (items.length > 1) setSelected(new Set());
      }
      const label = items.length === 1
        ? `已更新「${items[0].installed.display_name || items[0].installed.file_name}」至 v${shortVersion(items[0].latest.version_number)}`
        : `已更新 ${items.length} 个模组`;
      pushToast({ tone: "success", message: label });
    } catch (failure) {
      if (aliveRef.current && instanceIdRef.current === targetId) setActionError(formatModError(failure));
    } finally {
      updateWrites.current--;
      if (aliveRef.current && instanceIdRef.current === targetId) {
        setUpdatingFiles((prev) => {
          const next = new Set(prev);
          for (const name of names) next.delete(name);
          return next;
        });
      }
    }
  }, [clearUndo, pushToast, refreshAll, setSelected]);

  const handleToggleSingle = useCallback((item: InstalledMod) => toggleInstant([item], !item.enabled), [toggleInstant]);
  const handleUpdateSingle = useCallback((item: ModUpdateItem) => { void runUpdates([item]); }, [runUpdates]);
  const handleRemoveSingle = useCallback((item: InstalledMod) => removeInstant([item]), [removeInstant]);

  function undoRemove() {
    if (!undoInfo || undoInfo.instanceId !== instanceId) return;
    clearUndo();
    setActionError("");
    setUpdatePlan(null);
    undoRemoveInstant(undoInfo, {
      onError: (message) => {
        if (instanceIdRef.current === instanceId) safeSetActionError(message);
      },
      onSettled: () => { void refreshAll(); },
    });
  }

  return {
    updatePlan, checkingUpdates, updatingFiles, upToDateFlash, checkUpdates, runUpdates,
    toggleInstant, removeInstant, handleToggleSingle, handleUpdateSingle, handleRemoveSingle,
    undoInfo, clearUndo, undoRemove, actionError, setActionError,
  };
}
