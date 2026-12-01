/** 同步已落盘的会话与运行中的轮次，并在撤回、取消和压缩结束后刷新对应缓存。 */
import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from "react";
import { dmcCall, toDmcError } from "@/api/dmc";
import type { TurnSnapshotRef } from "@/api/types";
import {
  aiSessionOpenKey, aiWorkspaceFilesPrefix, invalidatePrefix, setCached, syncAfterInstanceMutation,
} from "@/state/dataCache";
import { useAppActions } from "@/state/store";
import { compactSession, openSession } from "./sessionActions";
import { sessionKey, type SessionOpen, type UndoResult } from "./sessionTypes";
import { clearSettledJob, sameSessionScope, streamFor, subscribeTurn, syncSettledSession } from "./turnStream";

export const undoHint = "文件已在外部修改，请前往「版本 → 配置快照」恢复";

function shouldAdoptSession(current: SessionOpen, candidate: SessionOpen): boolean {
  if (current === candidate) return false;
  if (candidate.session_id !== current.session_id || !sameSessionScope(candidate.scope, current.scope)) {
    return false;
  }
  if (current.recovering && !candidate.recovering) return true;
  if (candidate.events.length > current.events.length) return true;
  if (candidate.events.length === current.events.length) {
    return candidate.can_undo !== current.can_undo
      || candidate.latest_turn_snapshot_ref?.snapshot_id !== current.latest_turn_snapshot_ref?.snapshot_id
      || candidate.latest_turn_snapshot_ref?.last_rev !== current.latest_turn_snapshot_ref?.last_rev
      || candidate.latest_turn_snapshot_ref?.interrupted_by_external_write
        !== current.latest_turn_snapshot_ref?.interrupted_by_external_write;
  }
  return false;
}

export function useChatSession(initial: SessionOpen, onSettled: () => void, selectedProfile?: string) {
  const { refreshAll, reconcilePendingApprovals } = useAppActions();
  const key = sessionKey(initial.scope, initial.session_id);
  const subscribe = useCallback((listener: () => void) => subscribeTurn(key, listener), [key]);
  const job = useSyncExternalStore(subscribe, () => streamFor(key));
  const running = job?.running ?? false;
  const [session, setSession] = useState(initial);
  const [operation, setOperation] = useState<"undo" | "cancel" | "compact">();
  const [notice, setNotice] = useState("");
  const [undoBlocked, setUndoBlocked] = useState("");
  const initialJob = streamFor(key);
  const outcomeSeenId = useRef<number | undefined>(
    initialJob && !initialJob.running && initialJob.settled === initial ? initialJob.id : undefined,
  );
  const aliveRef = useRef(true);

  useEffect(() => {
    aliveRef.current = true;
    return () => { aliveRef.current = false; };
  }, []);

  useEffect(() => {
    setSession((current) => shouldAdoptSession(current, initial) ? initial : current);
  }, [initial]);

  const candidate = running ? job?.base : job?.settled;
  const jobId = job?.id;
  useEffect(() => {
    if (jobId === undefined) return;
    if (candidate) {
      setSession((current) => (shouldAdoptSession(current, candidate) ? candidate : current));
    }
    if (running || outcomeSeenId.current === jobId) return;
    outcomeSeenId.current = jobId;
    setOperation((current) => current === "cancel" ? undefined : current);
    onSettled();
  }, [candidate, jobId, running, onSettled]);

  // 用户可能在启动器外改过文件；只在撤回按钮可用且窗口可见时轮询其快照状态。
  useEffect(() => {
    if (running || operation || !session.latest_turn_snapshot_ref) return;
    let alive = true;
    let checking = false;
    async function revalidate() {
      if (checking || document.hidden) return;
      checking = true;
      try {
        const status = await dmcCall<Pick<SessionOpen, "can_undo" | "latest_turn_snapshot_ref">>("ai.undo_status", {
          scope: session.scope, session_id: session.session_id,
        });
        const latest = { ...session, ...status };
        const changed = latest.can_undo !== session.can_undo
          || latest.latest_turn_snapshot_ref?.snapshot_id !== session.latest_turn_snapshot_ref?.snapshot_id
          || latest.latest_turn_snapshot_ref?.last_rev !== session.latest_turn_snapshot_ref?.last_rev
          || latest.latest_turn_snapshot_ref?.interrupted_by_external_write
            !== session.latest_turn_snapshot_ref?.interrupted_by_external_write;
        if (alive && changed && !streamFor(key)?.running) {
          setCached(aiSessionOpenKey(session.scope, session.session_id), latest);
          syncSettledSession(key, latest);
          setSession(latest);
        }
      } catch { /* 后端在撤回时仍会锁内复核。 */ }
      finally { checking = false; }
    }
    const timer = window.setInterval(() => void revalidate(), 2500);
    window.addEventListener("focus", revalidate);
    return () => {
      alive = false;
      window.removeEventListener("focus", revalidate);
      window.clearInterval(timer);
    };
  }, [key, operation, running, session]);

  const reloadAfterChange = useCallback(async () => {
    const refreshed = await openSession(session.scope, session.session_id);
    setCached(aiSessionOpenKey(session.scope, session.session_id), refreshed);
    clearSettledJob(key);
    if (aliveRef.current) setSession(refreshed);
    onSettled();
  }, [key, session.scope, session.session_id, onSettled]);

  const runCompact = useCallback(async (keep?: number) => {
    if (running || operation) return;
    setOperation("compact");
    setNotice("");
    try {
      const res = await compactSession(session, selectedProfile, keep);
      if (aliveRef.current) setNotice(res.message);
      await reloadAfterChange();
    } catch (failure) {
      if (aliveRef.current) setNotice(toDmcError(failure).message);
    } finally {
      if (aliveRef.current) setOperation(undefined);
    }
  }, [running, operation, session, selectedProfile, reloadAfterChange]);

  const undo = useCallback(async (snapshot: TurnSnapshotRef) => {
    if (running || operation || undoBlocked === snapshot.snapshot_id) return;
    setOperation("undo");
    setNotice("");
    try {
      const result = await dmcCall<UndoResult>("ai.undo_turn", {
        scope: session.scope, session_id: session.session_id,
        turn_id: snapshot.turn_id, instance_id: snapshot.instance_id,
      });
      if (result.outcome.status === "rolled_back") {
        syncAfterInstanceMutation(snapshot.instance_id, {
          mods: true, packs: true, snapshots: true, saves: true, shots: true, trash: true,
        });
        invalidatePrefix(aiWorkspaceFilesPrefix());
        void refreshAll();
      }
      if (!aliveRef.current) return;
      setUndoBlocked(snapshot.snapshot_id);
      setNotice(result.outcome.status === "rolled_back" ? "已撤回本次修改。" : undoHint);
    } catch (failure) {
      if (!aliveRef.current) return;
      const error = toDmcError(failure);
      if (error.code === "CLONE_BASE_CONFLICT" || error.code === "CONFLICT") setUndoBlocked(snapshot.snapshot_id);
      setNotice(error.message);
    } finally {
      try {
        await reloadAfterChange();
      } catch { /* 维持最近一次已确认状态。 */ }
      if (aliveRef.current) setOperation(undefined);
    }
  }, [running, operation, undoBlocked, session, reloadAfterChange, refreshAll]);

  const cancel = useCallback(async () => {
    setOperation("cancel");
    try {
      const result = await dmcCall<{ cancelled: boolean }>("ai.cancel", { session_id: session.session_id });
      void reconcilePendingApprovals();
      if (aliveRef.current && (!result.cancelled || !streamFor(key)?.running)) setOperation(undefined);
    } catch (failure) {
      if (aliveRef.current) {
        setNotice(toDmcError(failure).message);
        setOperation(undefined);
      }
    }
  }, [key, session.session_id, reconcilePendingApprovals]);

  return { session, job, key, running, operation, notice, setNotice, undoBlocked, runCompact, undo, cancel, aliveRef };
}
