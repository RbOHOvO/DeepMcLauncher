/** 渲染局部流式对话、锁定稿项目绑定栏、空态开场建议卡、产物查看与连续修订撤回。 */
import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import { dmcCall, toDmcError } from "@/api/dmc";
import type { AiProfileSafeView, TurnSnapshotRef } from "@/api/types";
import { SwSelect } from "@/components/SwSelect";
import { useAppStore } from "@/state/store";
import { ArtifactReader } from "./ArtifactReader";
import { InteractiveCards } from "./InteractiveCards";
import { expandPreset, PromptPresets } from "./PromptPresets";
import type { AssistantMetrics } from "./SessionSidebar";
import { historyTurns, liveTurn, type ChatBlock, type ChatTurn } from "./chatRecords";
import { openSession } from "./sessionActions";
import { sessionKey, type SessionOpen, type UndoResult } from "./sessionTypes";
import { startTurn, streamFor, subscribeTurn } from "./turnStream";

const undoHint = "检测到外部修改，请前往「版本 → 配置快照」恢复";
const outcomes = {
  completed: "", cancelled: "本轮已取消。", stopped_by_feedback: "本轮已根据反馈结束。",
  stopped_turn_limit: "本轮已达到工具轮数上限。", stopped_no_progress: "连续多步未获进展，已结束诊断。",
};
const STARTERS: readonly [string, string][] = [
  ["排查当前启动与依赖异常", "请排查当前项目的启动异常与依赖冲突"],
  ["核对内存与帧率优化参数", "请检查内存分配、G1GC 与渲染模组优化方案"],
  ["总结最近一次运行日志", "读取最近一次运行日志并总结关键报错与警告"],
];

interface ChatProps {
  initial: SessionOpen;
  title: string;
  projectLabel: string;
  projectBadge: string;
  profiles: AiProfileSafeView[];
  onRunning: (busy: boolean) => void;
  onSettled: () => void;
  onFork: (session: SessionOpen, seq: number) => void;
  onMetrics: (metrics: AssistantMetrics) => void;
}

export function ChatStream({
  initial, title, projectLabel, projectBadge, profiles, onRunning, onSettled, onFork, onMetrics,
}: ChatProps) {
  const { state, subscribeAiStream } = useAppStore();
  const key = sessionKey(initial.scope, initial.session_id);
  const subscribe = useCallback((listener: () => void) => subscribeTurn(key, listener), [key]);
  const job = useSyncExternalStore(subscribe, () => streamFor(key));
  const running = job?.running ?? false;
  const [session, setSession] = useState(initial);
  const [draft, setDraft] = useState("");
  const [chosenProfile, setChosenProfile] = useState("");
  const [artifact, setArtifact] = useState<string>();
  const [operation, setOperation] = useState<"undo" | "cancel">();
  const [notice, setNotice] = useState("");
  const [undoBlocked, setUndoBlocked] = useState("");
  const flow = useRef<HTMLDivElement>(null);
  const follow = useRef(true);
  const outcomeSeen = useRef<typeof job>(undefined);
  const textarea = useRef<HTMLTextAreaElement>(null);

  const activeProfile = profiles.find(({ id }) => id === chosenProfile)
    ?? profiles.find((profile) => profile.is_active && profile.role === "primary")
    ?? profiles[0];
  const modelId = activeProfile?.id;
  const history = useMemo(() => historyTurns(session), [session]);
  const pending = [...state.pendingAiFeedback.values()].filter((item) =>
    item.session_id === session.session_id && running && !history.some(({ id }) => id === item.turn_id));
  const live = job && (running || (!job.settled && job.events.length > 0))
    ? liveTurn(job.input, job.events, pending[0]?.turn_id) : undefined;
  const activeId = live?.id;
  const cards = pending.filter((item) => item.turn_id === activeId);
  const last = live ?? history.at(-1);
  const stats = last?.usage.reduce((value, usage) => {
    const hits = usage.prompt_cache_hit_tokens ?? usage.cached_tokens;
    return { total: value.total + usage.total_tokens, hit: value.hit + (hits ?? 0),
      measured: value.measured + (hits === null ? 0 : usage.prompt_tokens) };
  }, { total: 0, hit: 0, measured: 0 });
  const latestForkSeq = history.at(-1)?.blocks.reduce<number | undefined>((acc, b) => ("seq" in b && b.seq !== undefined ? b.seq : acc), undefined);

  useEffect(() => {
    const cachePct = stats?.measured ? Math.round((stats.hit / stats.measured) * 100) : null;
    const ctxWin = activeProfile?.context_window || 65536;
    const memPct = stats?.total ? Math.min(100, Math.round((stats.total / ctxWin) * 100)) : 0;
    onMetrics({
      cachePct, memPct, steps: last?.steps ?? 0,
      modelLabel: activeProfile?.model_id || activeProfile?.name || "未配置模型",
    });
  }, [stats?.measured, stats?.hit, stats?.total, last?.steps, activeProfile, onMetrics]);

  useEffect(() => { onRunning(running || Boolean(operation)); }, [onRunning, running, operation]);
  useEffect(() => {
    if (!job || job.running || outcomeSeen.current === job) return;
    outcomeSeen.current = job;
    if (job.settled && job.settled.events.length >= initial.events.length) setSession(job.settled);
    setOperation((current) => current === "cancel" ? undefined : current);
    onSettled();
  }, [initial, job, onSettled]);
  useEffect(() => {
    if (follow.current && flow.current) flow.current.scrollTop = flow.current.scrollHeight;
  }, [history, job, cards.length]);
  useEffect(() => {
    if (running || operation || !session.can_undo) return;
    let alive = true;
    let checking = false;
    async function revalidate() {
      if (checking || document.hidden) return;
      checking = true;
      try {
        const latest = await openSession(session.scope, session.session_id);
        if (alive && (!latest.can_undo || latest.events.length !== session.events.length)) setSession(latest);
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
  }, [operation, running, session]);

  function submitText(text: string) {
    const trimmed = text.trim();
    if (!modelId || !trimmed || running || operation || streamFor(key)?.running) return;
    setNotice("");
    startTurn(session, expandPreset(trimmed), modelId, subscribeAiStream);
    setDraft("");
    follow.current = true;
  }

  async function cancel() {
    setOperation("cancel");
    try {
      const result = await dmcCall<{ cancelled: boolean }>("ai.cancel", { session_id: session.session_id });
      if (!result.cancelled) setOperation(undefined);
    } catch (failure) {
      setNotice(toDmcError(failure).message);
      setOperation(undefined);
    }
  }

  async function undo(snapshot: TurnSnapshotRef) {
    setOperation("undo");
    setNotice("");
    const params = { scope: session.scope, session_id: session.session_id, turn_id: snapshot.turn_id,
      instance_id: snapshot.instance_id };
    try {
      const result = await dmcCall<UndoResult>("ai.undo_turn", params);
      setUndoBlocked(snapshot.snapshot_id);
      setNotice(result.outcome.status === "rolled_back" ? "已撤回本次修改。" : undoHint);
    } catch (failure) {
      const error = toDmcError(failure);
      if (error.code === "CLONE_BASE_CONFLICT" || error.code === "CONFLICT") setUndoBlocked(snapshot.snapshot_id);
      setNotice(error.message);
    } finally {
      try { setSession(await openSession(session.scope, session.session_id)); }
      catch { /* 维持最近一次已确认的撤回状态。 */ }
      setOperation(undefined);
    }
  }

  function renderTurn(turn: ChatTurn, isLive: boolean) {
    return <article key={turn.id} className="chat-msg">
      {turn.blocks.map((block, index) => <MessageBlock key={index} block={block}
        onArtifact={(id) => { setArtifact(id); follow.current = false; }} />)}
      {isLive && cards.map((card) => <InteractiveCards key={card.request_id} request={card} />)}
      {turn.anchors.map(({ snapshot, canUndo }) => {
        const available = canUndo && undoBlocked !== snapshot.snapshot_id;
        return <span key={snapshot.snapshot_id} title={available ? undefined : undoHint}
          tabIndex={available ? undefined : 0} aria-label={available ? undefined : undoHint}>
          <button type="button" className="btn a-undo" disabled={!available || running || Boolean(operation)}
            onClick={() => void undo(snapshot)}>↩ 撤回本次修改</button>
        </span>;
      })}
    </article>;
  }

  return <div className="a-main">
    <header className="bindbar bar">
      <div className="tools">
        <div className="a-binding"><strong>{projectLabel}</strong><span className="micro">{title}</span></div>
        <span className="badge">{projectBadge}</span>
      </div>
      <div className="tools">
        {profiles.length > 1 && <SwSelect value={modelId ?? ""} options={profiles.map(({ id, name }) => ({ value: id, label: name }))}
          variant="inline" label="切换模型" disabled={running} onChange={setChosenProfile} />}
        <button className="btn" type="button" disabled={latestForkSeq === undefined || running}
          onClick={() => latestForkSeq !== undefined && onFork(session, latestForkSeq)}>分叉会话</button>
        {running && <button type="button" className="btn danger" disabled={operation === "cancel"}
          onClick={() => void cancel()}>{operation === "cancel" ? "正在取消…" : "取消生成"}</button>}
      </div>
    </header>
    <div ref={flow} className="chatflow scroll" role="log" aria-label="会话消息" aria-live="off" onScroll={(event) => {
      const node = event.currentTarget;
      follow.current = node.scrollHeight - node.scrollTop - node.clientHeight < 48;
    }}>
      {!history.length && !live && <div className="blank">
        <p>当前处于项目「{projectLabel}」，选择下方快捷建议、提示词预设或直接输入问题开始排查。</p>
        <div className="a-starters">
          {STARTERS.map(([label, prompt]) => <button type="button" key={label} className="a-starter"
            disabled={!modelId || running} onClick={() => submitText(prompt)}>{label}</button>)}
        </div>
      </div>}
      {history.map((turn) => renderTurn(turn, false))}
      {live && renderTurn(live, true)}
    </div>
    {artifact && <ArtifactReader key={artifact} sessionId={session.session_id}
      artifactId={artifact} onClose={() => setArtifact(undefined)} />}
    {(notice || job?.error || job?.outcome && outcomes[job.outcome.status.kind]) && <p className="a-notice" role="status">
      {notice || job?.error?.message || (job?.outcome && outcomes[job.outcome.status.kind])}
    </p>}
    <PromptPresets disabled={running || Boolean(operation)} onChoose={(value) => {
      setDraft(value);
      textarea.current?.focus();
    }} />
    <form className="composer" onSubmit={(event) => { event.preventDefault(); submitText(draft); }}>
      <textarea ref={textarea} aria-label="诊断问题" placeholder="输入诊断问题或斜杠指令（Enter 发送，Shift+Enter 换行）"
        value={draft} onChange={(event) => setDraft(event.currentTarget.value)}
        onKeyDown={(event) => {
          if (event.key === "Enter" && !event.shiftKey && !event.nativeEvent.isComposing) {
            event.preventDefault();
            submitText(draft);
          }
        }} />
      <button type="submit" className="cta" disabled={!modelId || !draft.trim() || running || Boolean(operation)}>发送</button>
    </form>
  </div>;
}

function MessageBlock({ block, onArtifact }: {
  block: ChatBlock;
  onArtifact: (id: string) => void;
}) {
  if (block.kind === "tool") {
    const artifact = block.artifactId;
    const detail = block.content == null ? "" : typeof block.content === "string" ? block.content : JSON.stringify(block.content, null, 2);
    return <div className="a-tool-row">
      <code>{block.toolName}</code><span className="st-chip">{block.status ?? "待结账"}</span>
      {artifact && <button type="button" className="btn" onClick={() => onArtifact(artifact)}>查看产物</button>}
      {detail && <details><summary>结果详情</summary><pre>{detail}</pre></details>}
    </div>;
  }
  return <div className={`a-message a-${block.kind}`}>
    {block.kind !== "reasoning" && <div className="a-inline-actions">
      <span className="micro">{block.kind === "user" ? "玩家" : "本地诊断"}</span>
    </div>}
    {block.kind === "reasoning" ? <details><summary>思考链</summary><p>{block.text}</p></details> : <p>{block.text}</p>}
  </div>;
}
