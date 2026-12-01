/** 执行助手会话的打开、分叉、排错、归档和删除，将结果交回导航层校验后再切屏。 */
import { useCallback, useEffect, useMemo, useRef } from "react";
import { dmcCall, toDmcError } from "@/api/dmc";
import type { AiProfileSafeView } from "@/api/types";
import { isCrashRepairProfileUsable } from "@/pages/versions/crashActions";
import {
  aiProfilesKey, aiSessionsKey, aiSessionOpenKey, fetchCached, invalidatePrefix, peekCached,
} from "@/state/dataCache";
import { useAppActions, useAppSelector } from "@/state/store";
import { clearComposerDraft, type ComposerSubmission } from "./composerDrafts";
import { presetForMessage } from "./presetActions";
import { exportSessionMarkdown } from "./assistantMenus";
import { createSession, deleteSession, forkSession, openSession, sessionTitle, summaryKey, writeLabels } from "./sessionActions";
import {
  sessionKey, type HarnessMode, type PendingImage, type ReasoningEffort, type SessionLabel,
  type SessionOpen, type SessionScope, type SessionSearchHit, type SessionSummary,
} from "./sessionTypes";
import {
  clearTurnState, sameSessionScope, startTurn, streamFor, type TurnHooks, type TurnOptions,
} from "./turnStream";
import { cacheSession, openCachedSession, type useAssistantNavigation } from "./useAssistantNavigation";

export const loadProfiles = () =>
  dmcCall<{ ai_enabled: boolean; profiles: AiProfileSafeView[] }>("ai.profile_list");

export function useAssistantSessions(
  navigation: ReturnType<typeof useAssistantNavigation>, closeTools: () => void,
  chosenProfile: string, mode: HarnessMode, effort: ReasoningEffort,
) {
  const {
    pushToast, subscribeAiStream, refreshAll, reconcilePendingApprovals, clearPendingRepairRequest,
  } = useAppActions();
  const instances = useAppSelector((s) => s.instances);
  const {
    scope, sessions, labels, session, scopedSession, setLabels, setSession, setError,
    opening, aliveRef, navSeqRef, operation, beginOpen, beginDraft, selectIfCurrent, refreshSessions,
    isCurrentNavigation, openForNavigation,
  } = navigation;
  const handledRepairNonce = useRef<number | undefined>(undefined);
  const turnHooks = useMemo<TurnHooks>(
    () => ({ onMutated: () => void refreshAll(), onFinished: () => void reconcilePendingApprovals() }),
    [refreshAll, reconcilePendingApprovals],
  );

  const sendInNewSession = useCallback(async (
    targetScope: SessionScope, seq: number, text: string, profileId?: string,
    images?: PendingImage[], options?: TurnOptions, onCreated?: (sessionId: string) => ComposerSubmission,
  ) => {
    if (!isCurrentNavigation(targetScope, seq)) return;
    const created = cacheSession(await createSession(targetScope));
    if (!sameSessionScope(created.scope, targetScope)) throw new Error("无法打开所选会话。");
    invalidatePrefix(aiSessionsKey(targetScope));
    if (!isCurrentNavigation(targetScope, seq)) return;
    if (profileId) {
      const submission = onCreated?.(created.session_id);
      void startTurn(created, text, profileId, mode, effort, subscribeAiStream, targetScope,
        turnHooks, images, { ...options, submission });
    }
    selectIfCurrent(created, seq);
  }, [mode, effort, subscribeAiStream, turnHooks, selectIfCurrent, isCurrentNavigation]);

  const repairRequest = useAppSelector((s) => s.pendingRepairRequest);
  useEffect(() => {
    if (!repairRequest || handledRepairNonce.current === repairRequest.nonce) return;
    handledRepairNonce.current = repairRequest.nonce;
    clearPendingRepairRequest();
    closeTools();
    const { instanceId, runId, prompt } = repairRequest;
    if (!instances.some(({ id }) => id === instanceId)) {
      setError("找不到要排查的版本。");
      return;
    }
    const targetScope: SessionScope = { kind: "instance", instance_id: instanceId };
    const seq = beginDraft(targetScope);

    const showError = (message: string) => {
      if (aliveRef.current && navSeqRef.current === seq) setError(message);
    };
    void (async () => {
      const result = await fetchCached(aiProfilesKey(), loadProfiles).catch(() => null);
      const usable = result?.ai_enabled ? result.profiles.filter(isCrashRepairProfileUsable) : [];
      const profile = usable.find(({ id }) => id === chosenProfile)
        ?? usable.find(({ is_active, role }) => is_active && role === "primary") ?? usable[0];
      if (!profile) {
        showError(result ? "当前没有可用的助手模型。仍可在版本日志中查看离线诊断。" : "暂时无法读取助手模型，请稍后重试。");
        return;
      }
      await sendInNewSession(targetScope, seq, prompt, profile.id, undefined, {
        attachedRunId: runId || undefined, repairMode: true,
      });
    })().catch((failure) => showError(toDmcError(failure).message.replaceAll("实例", "版本")));
  }, [repairRequest, clearPendingRepairRequest, instances, chosenProfile, sendInNewSession,
    closeTools, beginDraft, setError, aliveRef, navSeqRef]);

  function quickSend(text: string, profileId: string, images: PendingImage[] | undefined,
    onCreated: (sessionId: string) => ComposerSubmission): Promise<boolean> {
    if (opening.current) return Promise.resolve(false);
    closeTools();
    const seq = ++navSeqRef.current;
    return operation(async () => {
      const preset = text.startsWith("/") ? await presetForMessage(text, scope) : undefined;
      if (seq !== navSeqRef.current) return;
      await sendInNewSession(scope, seq, text, profileId, images, { preset }, onCreated);
    });
  }

  function openSearchHit(hit: SessionSearchHit) {
    closeTools();
    if (opening.current) return;
    const seq = beginOpen(hit.scope);
    void operation(async () => {
      selectIfCurrent(await openForNavigation(hit.scope, hit.session_id), seq);
    });
  }

  async function openFork(source: SessionOpen, fromSeq: number) {
    const result = await forkSession(source.scope, source.session_id, fromSeq);
    return cacheSession(await openSession(result.scope, result.session_id));
  }

  function branchAndSend(
    source: SessionOpen,
    fromSeq: number,
    text: string,
    profileId: string,
    images?: PendingImage[],
    options?: TurnOptions,
  ) {
    if (opening.current) return;
    const seq = beginOpen();
    void operation(async () => {
      const opened = await openFork(source, fromSeq);
      if (!aliveRef.current || seq !== navSeqRef.current) return;
      void startTurn(opened, text, profileId, mode, effort, subscribeAiStream, source.scope, turnHooks, images, options);
      invalidatePrefix(aiSessionsKey(opened.scope));
      selectIfCurrent(opened, seq);
    });
  }

  function open(summary: SessionSummary) {
    if (!sameSessionScope(summary.scope, scope)) return;
    closeTools();
    if (opening.current) return;
    if (scopedSession && sessionKey(scopedSession.scope, scopedSession.session_id) === summaryKey(summary)) return;
    const seq = beginOpen();
    const job = streamFor(summaryKey(summary));
    const cached = job?.running ? job.base : job?.settled;
    const warm = cached ?? peekCached<SessionOpen>(aiSessionOpenKey(summary.scope, summary.session_id));
    if (warm && sameSessionScope(warm.scope, scope)) {
      selectIfCurrent(warm, seq);
      return;
    }
    void operation(async () => {
      selectIfCurrent(await openForNavigation(scope, summary.session_id), seq);
    });
  }

  function fork(source: SessionOpen, fromSeq: number) {
    if (opening.current) return;
    const seq = beginOpen();
    void operation(async () => {
      selectIfCurrent(await openFork(source, fromSeq), seq);
      refreshSessions();
    });
  }

  function forkSummary(summary: SessionSummary) {
    if (opening.current) return;
    const seq = beginOpen();
    void operation(async () => {
      const opened = await openCachedSession(summary.scope, summary.session_id);
      selectIfCurrent(await openFork(opened, Math.max(0, opened.events.length - 1)), seq);
      refreshSessions();
      pushToast({ tone: "success", message: "已创建分支会话" });
    });
  }

  function exportSummary(summary: SessionSummary) {
    void operation(async () => {
      const opened = await openCachedSession(summary.scope, summary.session_id);
      exportSessionMarkdown(opened, sessionTitle(summary, labels[summaryKey(summary)]));
      pushToast({ tone: "success", message: "已导出 Markdown" });
    });
  }

  function updateLabel(key: string, patch: SessionLabel) {
    setLabels((previous) => {
      const next = { ...previous, [key]: { ...previous[key], ...patch } };
      writeLabels(next);
      return next;
    });
    if (patch.archived === true) {
      if (session && sessionKey(session.scope, session.session_id) === key) setSession(undefined);
      pushToast({ tone: "info", message: "已归档" });
    } else if (patch.archived === false) {
      if (!session) {
        const target = sessions.find((item) => summaryKey(item) === key);
        if (target) open(target);
      }
      pushToast({ tone: "success", message: "已恢复会话" });
    } else if (patch.pinned !== undefined) {
      pushToast({ tone: "info", message: patch.pinned ? "已置顶" : "已取消置顶" });
    } else if (patch.title !== undefined) {
      pushToast({ tone: "success", message: "已重命名" });
    }
  }

  function remove(summary: SessionSummary) {
    void operation(async () => {
      const key = summaryKey(summary);
      await deleteSession(summary.scope, summary.session_id);
      clearTurnState(key);
      clearComposerDraft(key);
      invalidatePrefix(aiSessionOpenKey(summary.scope, summary.session_id), false);
      setLabels((previous) => {
        if (!(key in previous)) return previous;
        const rest = { ...previous };
        delete rest[key];
        writeLabels(rest);
        return rest;
      });
      if (session && sessionKey(session.scope, session.session_id) === key) setSession(undefined);
      refreshSessions();
    });
  }

  return { quickSend, openSearchHit, branchAndSend, open, fork, forkSummary, exportSummary, updateLabel, remove };
}
