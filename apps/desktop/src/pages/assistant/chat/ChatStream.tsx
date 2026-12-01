/** 协调历史消息、实时轮次和草稿，用户停留在底部时自动跟随新消息。 */
import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { AiProfileSafeView, InstanceRecord } from "@/api/types";
import { useContextMenu } from "@/components/ContextMenu";
import { useLauncherPrefs } from "@/state/launcherPrefs";
import { useAppActions } from "@/state/store";
import { InteractiveCards } from "./InteractiveCards";
import { ArtifactReader } from "./ArtifactReader";
import { ChatHistory, ChatTurnView } from "./ChatTurnView";
import { ComposerInput } from "../ComposerInput";
import { restoreTurnImages } from "../ImageAttachBar";
import { InstanceContextStrip, WelcomeStarters, type InstanceBriefState } from "../InstanceBriefCard";
import { SidebarToggleGlyph } from "../SidebarIcons";
import { buildWorkspaceMenu } from "../assistantMenus";
import { incompleteReply, type ChatTurn, type SessionTelemetry } from "../chatRecords";
import { presetForMessage } from "../presetActions";
import { toDmcError } from "@/api/dmc";
import { tryHandleSlashCommand } from "../slashCommands";
import type { HarnessMode, PendingImage, ReasoningEffort, SessionOpen, SessionScope } from "../sessionTypes";
import {
  sameSessionScope, startTurn, streamFor, type TurnHooks, type TurnOptions,
} from "../turnStream";
import { enqueueTurn, queueFor, shiftQueuedTurn } from "../turnQueue";
import { ChatQueueBar } from "./ChatQueueBar";
import { useChatTimeline } from "./useChatTimeline";
import { useComposerDraft } from "../composerDrafts";
import { useChatSession } from "../useChatSession";

const MemoComposer = memo(ComposerInput);
const MemoContextStrip = memo(InstanceContextStrip);
// 流式轮次锁住历史操作期间，固定回调引用让历史消息跳过重绘。
const lockedAction = () => {};

const outcomes = {
  completed: "", ...incompleteReply, cancelled: "已取消。", stopped_by_feedback: "已根据确认结束。",
  stopped_turn_limit: "已达工具轮数上限。", stopped_no_progress: "连续多步无进展，已停止。",
};

interface ChatProps {
  initial: SessionOpen;
  expectedScope: SessionScope;
  isCurrentSession?: (session: SessionOpen) => boolean;
  title: string;
  scopeLabel: string;
  instance?: InstanceRecord;
  brief?: InstanceBriefState;
  archived: boolean;
  sidebarCollapsed: boolean;
  profiles: AiProfileSafeView[];
  chosenProfile: string;
  mode: HarnessMode;
  effort: ReasoningEffort;
  onSelectProfile: (profileId: string) => void;
  onMode: (mode: HarnessMode) => void;
  onEffort: (effort: ReasoningEffort) => void;
  onToggleSidebar: () => void;
  onToggleTools: () => void;
  onOpenMemory: () => void;
  onSettled: () => void;
  onCreate: () => void;
  onToggleArchive: () => void;
  onFork: (session: SessionOpen, seq: number) => void;
  onBranchSend: (
    session: SessionOpen, fromSeq: number, text: string, profileId: string, images?: PendingImage[], options?: TurnOptions,
  ) => void;
  onConfigure: () => void;
  onOpenVersion: (instanceId: string) => void;
  onToast: (msg: string) => void;
  onTelemetry: (telemetry: SessionTelemetry) => void;
}

export function ChatStream({
  initial, expectedScope, isCurrentSession, title, scopeLabel, instance, brief, archived, sidebarCollapsed, profiles,
  chosenProfile, mode, effort, onSelectProfile, onMode, onEffort, onToggleSidebar, onToggleTools, onOpenMemory,
  onSettled, onCreate, onToggleArchive, onFork, onBranchSend, onConfigure, onOpenVersion, onToast, onTelemetry,
}: ChatProps) {
  const { subscribeAiStream, refreshAll, reconcilePendingApprovals } = useAppActions();
  const prefs = useLauncherPrefs();
  const { openMenu } = useContextMenu();
  const activeProfile = profiles.find(({ id }) => id === chosenProfile)
    ?? profiles.find((profile) => profile.is_active && profile.role === "primary")
    ?? profiles[0];
  const modelId = activeProfile?.id;
  const {
    session, key, job, running, operation, notice, setNotice, undoBlocked, runCompact, undo, cancel, aliveRef,
  } = useChatSession(initial, onSettled, modelId);
  const { current, get: getDraft, setDraft, setImages, consume } = useComposerDraft(key);
  const { text: draft, images } = current;
  const submitting = useRef(false);
  const currentOperation = useRef(operation);
  currentOperation.current = operation;
  const [editingTurnId, setEditingTurnId] = useState<string>();
  const [openTrajId, setOpenTrajId] = useState<string>();
  const [artifact, setArtifact] = useState<string>();
  const flow = useRef<HTMLDivElement>(null);
  const follow = useRef(true);
  const turnHooks = useMemo<TurnHooks>(
    () => ({ onMutated: () => void refreshAll(), onFinished: () => void reconcilePendingApprovals() }),
    [refreshAll, reconcilePendingApprovals],
  );

  const { timeline, turns, live, cards, historyCards, detachedCards, telemetry, latestTurnErrorMsg, latestForkSeq } =
    useChatTimeline(session, job, activeProfile);
  const waitingForBackend = Boolean(session.recovering || (!running && (cards.length || historyCards.size || detachedCards.length)));

  useEffect(() => { onTelemetry(telemetry); }, [telemetry, onTelemetry]);

  useEffect(() => {
    if (follow.current && flow.current) flow.current.scrollTop = flow.current.scrollHeight;
  }, [timeline, job, cards.length]);

  const retryOrEditTurn = useCallback(async (turn: ChatTurn, nextText: string) => {
    if (running || operation || !modelId || turn.startSeq === undefined) return;
    const clean = nextText.trim();
    if (!clean && !turn.userImages?.length) return;
    setEditingTurnId(undefined);
    const images = turn.userImages?.length ? await restoreTurnImages(session.session_id, turn.userImages) : undefined;
    if (!aliveRef.current || isCurrentSession?.(session) === false) return;
    onBranchSend(session, Math.max(0, turn.startSeq - 1), clean, modelId, images, {
      preset: turn.presetId ? { presetId: turn.presetId, text: clean } : undefined,
      repairMode: turn.repairMode,
      attachedRunId: turn.attachedRunId,
    });
  }, [running, operation, session, modelId, aliveRef, isCurrentSession, onBranchSend]);

  const handleSubmit = useCallback(async (raw: string) => {
    const trimmed = raw.trim();
    const outgoing = getDraft();
    const attached = outgoing.images;
    const currentTarget = () => aliveRef.current && sameSessionScope(session.scope, expectedScope)
      && (isCurrentSession?.(session) ?? true);
    if ((!trimmed && !attached.length) || currentOperation.current || submitting.current
      || waitingForBackend || !currentTarget()) return;
    if (raw === outgoing.text && (streamFor(key)?.submission?.draft === outgoing
      || queueFor(key).items.some(({ submission }) => submission?.draft === outgoing))) return;
    setNotice("");
    submitting.current = true;
    try {
      if (trimmed.startsWith("/") && attached.length === 0) {
        const handled = await tryHandleSlashCommand(trimmed, {
          session, profiles, activeProfile, running: Boolean(streamFor(key)?.running), operation, undoBlocked, latestForkSeq,
          setNotice, setChosenProfile: onSelectProfile, onMode, onEffort, onCreate, onFork,
          onToggleTools, onOpenMemory, runCompact, undo,
        });
        if (handled) {
          consume(outgoing, raw);
          return;
        }
      }
      if (!modelId || !currentTarget()) return;
      const preset = trimmed.startsWith("/") ? await presetForMessage(trimmed, session.scope) : undefined;
      if (!currentTarget() || currentOperation.current) return;
      const attachedImages = attached.length > 0 ? attached : undefined;
      const submission = { draft: outgoing, accept: () => consume(outgoing, raw) };
      const liveJob = streamFor(key);
      if (liveJob?.running) {
        enqueueTurn(key, {
          text: trimmed, preset, submission, images: attachedImages, profileId: modelId, mode, effort,
          expectedScope: session.scope,
        });
        return;
      }
      void startTurn(liveJob?.settled ?? session, trimmed, modelId, mode, effort, subscribeAiStream,
        expectedScope, turnHooks, attachedImages, { preset, submission });
      follow.current = true;
    } catch (error) {
      if (currentTarget()) setNotice(toDmcError(error).message);
    } finally {
      submitting.current = false;
    }
  }, [
    operation, modelId, session, expectedScope, isCurrentSession, setNotice, profiles, activeProfile, undoBlocked,
    latestForkSeq, onSelectProfile, onMode, onEffort, onCreate, onFork, onToggleTools, onOpenMemory,
    runCompact, undo, key, mode, effort, subscribeAiStream, turnHooks, aliveRef, getDraft, consume, waitingForBackend,
  ]);

  function resumeQueue() {
    if (streamFor(key)?.running || operation || !modelId || waitingForBackend || isCurrentSession?.(session) === false) return;
    if (!sameSessionScope(session.scope, expectedScope)) return;
    const next = shiftQueuedTurn(key, { unpause: true });
    if (!next) return;
    startTurn(
      session, next.text, next.profileId || modelId, next.mode, next.effort,
      subscribeAiStream, expectedScope, turnHooks, next.images, { preset: next.preset, submission: next.submission },
    );
    follow.current = true;
  }

  function restoreQueuedToDraft() {
    const next = shiftQueuedTurn(key);
    if (!next) return;
    setDraft((prev) => {
      if (prev.trim() === next.text) return prev;
      return prev.trim() ? `${next.text}\n${prev}` : next.text;
    });
    const restoredImages = next.images;
    if (restoredImages?.length) setImages((prev) => [...new Set([...prev, ...restoredImages])].slice(0, 4));
  }

  // 历史轮持有稳定的操作函数；输入草稿和当前轮的每个增量都不需要重新排版旧 Markdown。
  const quote = useCallback((text: string) => setDraft((previous) => previous + text), [setDraft]);
  const openArtifact = useCallback((id: string) => {
    setArtifact(id);
    follow.current = false;
  }, []);
  const forkAt = useCallback((seq: number) => onFork(session, seq), [onFork, session]);

  const compact = useCallback(() => void runCompact(), [runCompact]);
  const locked = running || waitingForBackend || Boolean(operation);
  const turnActions = {
    sessionId: session.session_id,
    hasModel: Boolean(modelId),
    locked,
    undoBlocked,
    expandThinking: prefs.expandThinking,
    onEditing: setEditingTurnId,
    onTrajectory: setOpenTrajId,
    onQuote: quote,
    onArtifact: openArtifact,
    onRetry: locked ? lockedAction : retryOrEditTurn,
    onFork: locked ? lockedAction : forkAt,
    onUndo: locked ? lockedAction : undo,
    onToast,
  };

  if (!sameSessionScope(session.scope, expectedScope)) return null;

  const bottomNotice = notice
    || (job?.error && job.error.message !== latestTurnErrorMsg ? job.error.message : "")
    || (job?.outcome && (!job.settled || !turns.some((turn) => turn.id === job.outcome?.turn_id
      && turn.blocks.some((block) => block.kind === "incomplete")))
      && outcomes[job.outcome.status.kind])
    || "";

  return <div className="a-main">
    <header className="bindbar bar" onContextMenu={(event) => {
      const boundId = session.scope.kind === "instance" ? session.scope.instance_id : undefined;
      openMenu(event, buildWorkspaceMenu({
        scope: session.scope, scopeLabel, running: running || Boolean(operation),
        canCompact: turns.length >= 2, archived,
        onNewSession: onCreate, onCompact: () => void runCompact(), onToggleArchive, onToggleTools,
        onOpenVersions: boundId ? () => onOpenVersion(boundId) : undefined,
        onConfigure, onToast,
      }));
    }}>
      <div className="tools">
        {sidebarCollapsed && <div className="a-collapsed-acts">
          <button type="button" className="btn a-side-toggle sm" aria-label="展开侧栏"
            title="展开左侧栏（⌘B / Ctrl+B）" onClick={onToggleSidebar}><SidebarToggleGlyph /></button>
          <button type="button" className="btn a-side-toggle sm" aria-label="新建会话"
            title="新建会话" onClick={onCreate}>＋</button>
        </div>}
        <div className="a-binding">
          <div className="a-binding-top">
            {session.scope.kind === "instance" && <span className="a-scope-pill">版本</span>}
            <strong>{session.scope.kind === "instance" ? scopeLabel : "全局助手"}</strong>
            {archived && <span className="a-step-pill muted">已归档</span>}
          </div>
          {title !== "新会话" && <span className="a-binding-sub">{title}</span>}
        </div>
      </div>
    </header>
    {instance && brief && (timeline.length > 0 || Boolean(live)) && (
      <MemoContextStrip instance={instance} brief={brief} onOpenVersion={onOpenVersion} />
    )}

    <div ref={flow} className="chatflow scroll" role="log" aria-label="会话消息" aria-live="off" onScroll={(event) => {
      const node = event.currentTarget;
      follow.current = node.scrollHeight - node.scrollTop - node.clientHeight < 48;
    }}>
      <div className="a-stream-inner">
        {!timeline.length && !live && !waitingForBackend && (
          <WelcomeStarters
            scope={session.scope}
            instance={instance}
            brief={brief}
            disabled={!modelId || running}
            onPick={handleSubmit}
            onOpenVersion={onOpenVersion}
          />
        )}
        <ChatHistory
          {...turnActions}
          timeline={timeline}
          cardsByTurn={historyCards}
          editingTurnId={editingTurnId}
          openTrajId={openTrajId}
        />
        {detachedCards.map((item) =>
          <InteractiveCards key={item.request_id} request={item} />)}
        {live && <ChatTurnView
          key={live.id}
          {...turnActions}
          turn={live}
          isLive={running}
          cards={cards}
          isEditing={editingTurnId === live.id}
          trajOpen={openTrajId === live.id}
        />}
      </div>
    </div>

    <div className="a-composer-dock">
      <div className="a-dock-inner">
        {artifact && <ArtifactReader key={artifact} sessionId={session.session_id}
          artifactId={artifact} onClose={() => setArtifact(undefined)} />}
        {bottomNotice && <p className="a-notice" role="status">
          {bottomNotice}
        </p>}
        <ChatQueueBar sessionKey={key} running={running} resumeDisabled={!modelId || Boolean(operation) || waitingForBackend}
          onResume={resumeQueue} onRestore={restoreQueuedToDraft} />
        <MemoComposer
          scope={session.scope}
          profiles={profiles}
          modelId={modelId}
          draft={draft}
          images={images}
          mode={mode}
          effort={effort}
          running={running || waitingForBackend}
          cancelling={operation === "cancel"}
          canSend={Boolean(modelId) && !operation && !waitingForBackend}
          canCompact={turns.length >= 2}
          onSelectModel={onSelectProfile}
          onConfigure={onConfigure}
          onMode={onMode}
          onEffort={onEffort}
          onCompact={compact}
          onCancel={cancel}
          onDraft={setDraft}
          onImagesChange={setImages}
          onToast={onToast}
          onSubmit={handleSubmit}
        />
      </div>
    </div>
  </div>;
}
