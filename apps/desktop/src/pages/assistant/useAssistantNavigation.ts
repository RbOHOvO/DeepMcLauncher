/** 管理助手的作用域和当前会话。导航序号用于丢弃切换前发出的异步打开结果。 */
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { toDmcError } from "@/api/dmc";
import type { AppState } from "@/state/types";
import { instanceNumber } from "@/components/HomePoster";
import {
  aiSessionOpenKey, aiSessionsKey, fetchCached, invalidatePrefix, peekCached, setCached, useCachedQuery,
} from "@/state/dataCache";
import { listSessions, openSession, readLabels, summaryKey } from "./sessionActions";
import { sessionKey, type SessionLabel, type SessionOpen, type SessionScope, type SessionSummary } from "./sessionTypes";
import { sameSessionScope, streamFor } from "./turnStream";

const GLOBAL_VALUE = "global";
const versionValue = (id: string) => `version:${id}`;

function scopeFromValue(value: string): SessionScope {
  return value.startsWith("version:")
    ? { kind: "instance", instance_id: value.slice("version:".length) }
    : { kind: "global" };
}

export function openCachedSession(targetScope: SessionScope, sessionId: string) {
  return fetchCached(aiSessionOpenKey(targetScope, sessionId), async () => {
    const opened = await openSession(targetScope, sessionId);
    if (opened.session_id !== sessionId || !sameSessionScope(opened.scope, targetScope)) {
      throw new Error("无法打开所选会话。");
    }
    return opened;
  });
}

export function cacheSession(opened: SessionOpen): SessionOpen {
  setCached(aiSessionOpenKey(opened.scope, opened.session_id), opened);
  return opened;
}

function pickWarmSession(
  targetScope: SessionScope, entries: SessionSummary[], labels: Record<string, SessionLabel>,
): SessionOpen | undefined {
  const scoped = entries.filter((item) => sameSessionScope(item.scope, targetScope));
  const active = scoped.map((item) => streamFor(summaryKey(item)))
    .find((job) => job?.running && sameSessionScope(job.base.scope, targetScope));
  if (active) return active.base;
  const firstActive = scoped.find((item) => !labels[summaryKey(item)]?.archived) ?? scoped[0];
  if (!firstActive) return undefined;
  const cached = peekCached<SessionOpen>(aiSessionOpenKey(targetScope, firstActive.session_id));
  return cached && sameSessionScope(cached.scope, targetScope) ? cached : undefined;
}

export function useAssistantNavigation(
  { selectedInstanceId, active, instances, assistantTarget, consumeAssistantTarget, pendingSessionIds }:
    Pick<AppState, "selectedInstanceId" | "instances" | "assistantTarget"> & {
      active: boolean;
      consumeAssistantTarget: (nonce: number) => void;
      pendingSessionIds?: ReadonlySet<string>;
    },
) {
  const initialScopeValue = selectedInstanceId ? versionValue(selectedInstanceId) : GLOBAL_VALUE;
  const [scopeValue, setScopeValue] = useState(initialScopeValue);
  const [labels, setLabels] = useState<Record<string, SessionLabel>>(readLabels);
  const [session, setSession] = useState<SessionOpen | undefined>(() => {
    const initScope = scopeFromValue(initialScopeValue);
    return pickWarmSession(initScope, peekCached<SessionSummary[]>(aiSessionsKey(initScope)) ?? [], readLabels());
  });
  const [drafting, setDrafting] = useState(false);
  const [draftFocus, setDraftFocus] = useState(0);
  const [working, setWorking] = useState(false);
  const [error, setError] = useState("");
  const aliveRef = useRef(true);
  const opTimerRef = useRef<number | null>(null);
  const opening = useRef(false);
  const draftingRef = useRef(drafting);
  draftingRef.current = drafting;
  const currentScopeRef = useRef<SessionScope>(scopeFromValue(initialScopeValue));
  const navSeqRef = useRef(0);
  const currentSessionKey = useRef<string | undefined>(undefined);
  const activeRef = useRef(active);
  activeRef.current = active;
  useEffect(() => {
    aliveRef.current = true;
    return () => {
      aliveRef.current = false;
      if (opTimerRef.current !== null) window.clearTimeout(opTimerRef.current);
    };
  }, []);

  const prevSelectedInstance = useRef(selectedInstanceId);
  useLayoutEffect(() => {
    const target = active ? assistantTarget : null;
    const nextId = target?.instanceId ?? selectedInstanceId;
    const followsSelection = nextId && !active && nextId !== prevSelectedInstance.current;
    prevSelectedInstance.current = selectedInstanceId;
    if (target) consumeAssistantTarget(target.nonce);
    if (!nextId || (!target && !followsSelection)) return;
    const nextVal = versionValue(nextId);
    const nextScope = scopeFromValue(nextVal);
    currentScopeRef.current = nextScope;
    currentSessionKey.current = undefined;
    draftingRef.current = false;
    navSeqRef.current++;
    setScopeValue(nextVal);
    setDrafting(false);
    setError("");
    setSession(pickWarmSession(nextScope, peekCached<SessionSummary[]>(aiSessionsKey(nextScope)) ?? [], labels));
  }, [selectedInstanceId, active, labels, assistantTarget, consumeAssistantTarget]);

  const scopes = useMemo(() => [
    { value: GLOBAL_VALUE, label: "全局" },
    ...instances.map((item, idx) => ({
      value: versionValue(item.id),
      label: `${instanceNumber(item, idx)} ${item.name} · ${item.game.mc_version}`,
    })),
  ], [instances]);
  const selectedScope = scopes.find(({ value }) => value === scopeValue) ?? scopes[0];
  const scope = useMemo<SessionScope>(() => scopeFromValue(selectedScope.value), [selectedScope.value]);
  currentScopeRef.current = scope;
  const loadSessionsForScope = useCallback(() => listSessions(scope), [scope]);
  const sessionsQuery = useCachedQuery<SessionSummary[]>(aiSessionsKey(scope), loadSessionsForScope);
  const sessions = useMemo(
    () => (sessionsQuery.data ?? []).filter((item) => sameSessionScope(item.scope, scope)),
    [sessionsQuery.data, scope],
  );
  const scopedSession = !drafting && session && sameSessionScope(session.scope, scope) ? session : undefined;
  currentSessionKey.current = scopedSession && sessionKey(scopedSession.scope, scopedSession.session_id);
  const listError = sessionsQuery.error ?? "";
  const isCurrentSession = useCallback((opened: SessionOpen) =>
    aliveRef.current && activeRef.current && currentSessionKey.current === sessionKey(opened.scope, opened.session_id),
  []);
  const isCurrentNavigation = useCallback((target: SessionScope, seq: number) =>
    aliveRef.current && activeRef.current && navSeqRef.current === seq && sameSessionScope(target, currentScopeRef.current),
  []);
  const openForNavigation = useCallback(async (targetScope: SessionScope, sessionId: string): Promise<SessionOpen> => {
    try {
      return await openCachedSession(targetScope, sessionId);
    } catch (failure) {
      if (toDmcError(failure).code !== "INSTANCE_BUSY" || !pendingSessionIds?.has(sessionId)) throw failure;
      // 等待决策的轮次持有会话锁，先从 Rust 的待处理队列恢复交互。
      return {
        scope: targetScope, session_id: sessionId, events: [],
        latest_turn_snapshot_ref: null, can_undo: false, recovering: true,
      };
    }
  }, [pendingSessionIds]);

  useEffect(() => {
    if (!scopedSession?.recovering || pendingSessionIds?.has(scopedSession.session_id)) return;
    let alive = true;
    let retry: ReturnType<typeof setTimeout>;
    const { scope: targetScope, session_id } = scopedSession;
    const reload = () => {
      void openCachedSession(targetScope, session_id).then((opened) => {
        if (alive) setSession((previous) => previous === scopedSession ? opened : previous);
      }).catch((failure: unknown) => {
        if (!alive) return;
        if (toDmcError(failure).code === "INSTANCE_BUSY") retry = setTimeout(reload, 1000);
        else {
          setSession((previous) => previous === scopedSession ? undefined : previous);
          setError(toDmcError(failure).message);
        }
      });
    };
    reload();
    return () => { alive = false; clearTimeout(retry); };
  }, [scopedSession, pendingSessionIds]);
  const refreshSessions = useCallback(() => {
    invalidatePrefix(aiSessionsKey(scope));
    if (scopedSession) invalidatePrefix(aiSessionOpenKey(scopedSession.scope, scopedSession.session_id), false);
  }, [scope, scopedSession]);

  useEffect(() => {
    if (session && !sameSessionScope(session.scope, scope)) setSession(undefined);
    if (drafting || opening.current || !sessionsQuery.data) return;
    if (session && sameSessionScope(session.scope, scope)) return;
    const warm = pickWarmSession(scope, sessions, labels);
    if (warm) {
      setSession(warm);
      return;
    }
    const firstActive = sessions.find((item) => !labels[summaryKey(item)]?.archived) ?? sessions[0];
    if (!firstActive || !sameSessionScope(firstActive.scope, scope)) return;
    let alive = true;
    const seq = navSeqRef.current;
    void openForNavigation(scope, firstActive.session_id).then((opened) => {
      if (
        alive && aliveRef.current && navSeqRef.current === seq
        && !draftingRef.current && sameSessionScope(opened.scope, currentScopeRef.current)
      ) {
        setSession((prev) => (prev && sameSessionScope(prev.scope, currentScopeRef.current) ? prev : opened));
      }
    }).catch(() => {});
    return () => { alive = false; };
    // 只在进入作用域或列表到达时自动打开；归档和删除刚清空选择时，应保留空工作区。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [drafting, scope, sessions, sessionsQuery.data, openForNavigation]);

  async function operation(task: () => Promise<void>): Promise<boolean> {
    if (opening.current) return false;
    opening.current = true;
    setError("");
    // 缓存命中时不闪现加载态，只有持续较久的操作才锁住侧栏。
    opTimerRef.current = window.setTimeout(() => {
      opTimerRef.current = null;
      if (aliveRef.current && opening.current) setWorking(true);
    }, 180);
    try {
      await task();
      return true;
    } catch (failure) {
      if (aliveRef.current) setError(toDmcError(failure).message);
      return false;
    } finally {
      if (opTimerRef.current !== null) {
        window.clearTimeout(opTimerRef.current);
        opTimerRef.current = null;
      }
      opening.current = false;
      if (aliveRef.current) setWorking(false);
    }
  }

  function changeScope(value: string) {
    const nextScope = scopeFromValue(value);
    currentScopeRef.current = nextScope;
    currentSessionKey.current = undefined;
    navSeqRef.current++;
    setScopeValue(value);
    setError("");
    if (draftingRef.current) {
      setSession(undefined);
      setDraftFocus((n) => n + 1);
      return;
    }
    const cachedEntries = peekCached<SessionSummary[]>(aiSessionsKey(nextScope)) ?? [];
    setSession(pickWarmSession(nextScope, cachedEntries, labels));
  }

  // 每次打开、分叉或创建会话都持有一个序号。即使切回了同一作用域，旧请求也不能抢走焦点。
  const selectIfCurrent = useCallback((opened: SessionOpen, seq: number) => {
    if (!aliveRef.current || navSeqRef.current !== seq) return;
    if (!sameSessionScope(opened.scope, currentScopeRef.current)) return;
    draftingRef.current = false;
    setDrafting(false);
    currentSessionKey.current = sessionKey(opened.scope, opened.session_id);
    setSession(opened);
  }, []);

  const beginDraft = useCallback((target?: SessionScope) => {
    if (target) {
      currentScopeRef.current = target;
      setScopeValue(target.kind === "instance" ? versionValue(target.instance_id) : GLOBAL_VALUE);
    }
    currentSessionKey.current = undefined;
    draftingRef.current = true;
    setDrafting(true);
    setSession(undefined);
    setError("");
    setDraftFocus((n) => n + 1);
    return ++navSeqRef.current;
  }, []);

  function beginOpen(target?: SessionScope) {
    if (target) {
      currentScopeRef.current = target;
      setScopeValue(target.kind === "instance" ? versionValue(target.instance_id) : GLOBAL_VALUE);
    }
    draftingRef.current = false;
    setDrafting(false);
    currentSessionKey.current = undefined;
    return ++navSeqRef.current;
  }

  return {
    scope, scopes, selectedScope, sessions, scopedSession, labels, setLabels, session, setSession,
    working, listError, error, setError, drafting, draftFocus, opening, aliveRef, navSeqRef,
    changeScope, beginDraft, beginOpen, selectIfCurrent, isCurrentNavigation, isCurrentSession,
    openForNavigation, operation, refreshSessions,
  };
}
