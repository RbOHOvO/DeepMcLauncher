/** 渲染消息正文、思考过程和工具执行步骤。 */
import { Fragment, useEffect, useMemo, useState, type ReactNode } from "react";
import type { ChatBlock, CompactionItem } from "../chatRecords";
import {
  formatDuration, humanToolName, humanToolStatus, summarizeToolArgs, summarizeToolResult,
} from "../humanFormat";
import { MarkdownView } from "./MarkdownView";
import { UserImageStrip } from "./TurnAttachments";

const USER_TOKEN_RE = /(@[^\s@]+|\/[a-z0-9_-]+)/gi;

export const CopyGlyph = () => <svg viewBox="0 0 14 14" aria-hidden="true">
  <rect x="4.8" y="4.8" width="7.4" height="7.4" rx="1" fill="none" stroke="currentColor" strokeWidth="1.35" />
  <path fill="none" stroke="currentColor" strokeWidth="1.35" d="M9.2 4.8V2.8a1 1 0 0 0-1-1H2.8a1 1 0 0 0-1 1v5.4a1 1 0 0 0 1 1h2" />
</svg>;

export const QuoteGlyph = () => <svg viewBox="0 0 14 14" aria-hidden="true">
  <path fill="none" stroke="currentColor" strokeWidth="1.5" d="M2.4 2.5v9" />
  <path fill="none" stroke="currentColor" strokeWidth="1.35" d="M5.2 4.2h6.8M5.2 7h5.6M5.2 9.8h4.2" />
</svg>;

export const ForkGlyph = () => <svg viewBox="0 0 14 14" aria-hidden="true">
  <circle cx="4" cy="3.2" r="1.5" fill="none" stroke="currentColor" strokeWidth="1.35" />
  <circle cx="10" cy="3.2" r="1.5" fill="none" stroke="currentColor" strokeWidth="1.35" />
  <circle cx="4" cy="10.8" r="1.5" fill="none" stroke="currentColor" strokeWidth="1.35" />
  <path fill="none" stroke="currentColor" strokeWidth="1.35" d="M4 4.7v4.6M10 4.7c0 2.5-6 1.5-6 4.6" />
</svg>;

export const RetryGlyph = () => <svg viewBox="0 0 14 14" aria-hidden="true">
  <path fill="none" stroke="currentColor" strokeWidth="1.35" d="M11.5 7A4.5 4.5 0 1 1 9.8 3.5M10.2 1.8v2.4H7.8" />
</svg>;

export const EditGlyph = () => <svg viewBox="0 0 14 14" aria-hidden="true">
  <path fill="none" stroke="currentColor" strokeWidth="1.35" d="M2.2 11.8h2.4l6.8-6.8-2.4-2.4-6.8 6.8Z" />
</svg>;

type WorkBlock = Extract<ChatBlock, { kind: "reasoning" | "tool" }>;
type TurnSegment =
  | { kind: "single"; block: ChatBlock; index: number }
  | { kind: "work"; blocks: WorkBlock[]; index: number };

function renderUserText(text: string): ReactNode[] {
  const out: ReactNode[] = [];
  let last = 0;
  let key = 0;
  for (const m of text.matchAll(USER_TOKEN_RE)) {
    const idx = m.index ?? 0;
    const prev = idx > 0 ? text[idx - 1] : " ";
    if (!/\s/.test(prev) && idx !== 0) continue;
    if (idx > last) out.push(<Fragment key={key++}>{text.slice(last, idx)}</Fragment>);
    out.push(<code key={key++} className="a-user-token">{m[0]}</code>);
    last = idx + m[0].length;
  }
  if (last < text.length) out.push(<Fragment key={key++}>{text.slice(last)}</Fragment>);
  return out;
}

function previewSnippet(text: string, max = 48): string {
  const clean = text.replace(/\s+/g, " ").trim();
  if (!clean) return "";
  return clean.length > max ? `${clean.slice(0, max - 1)}…` : clean;
}

function groupSegments(blocks: ChatBlock[]): TurnSegment[] {
  const segments: TurnSegment[] = [];
  let buf: WorkBlock[] = [];
  let bufStart = 0;
  const flush = () => {
    if (buf.length === 0) return;
    if (buf.length === 1 && buf[0].kind === "reasoning") {
      segments.push({ kind: "single", block: buf[0], index: bufStart });
    } else {
      segments.push({ kind: "work", blocks: buf, index: bufStart });
    }
    buf = [];
  };
  blocks.forEach((block, index) => {
    if (block.kind === "reasoning" || block.kind === "tool") {
      if (buf.length === 0) bufStart = index;
      buf.push(block);
    } else {
      flush();
      segments.push({ kind: "single", block, index });
    }
  });
  flush();
  return segments;
}

export function CompactionBanner({ item }: { item: CompactionItem }) {
  return <details className="a-compact-card">
    <summary>
      <span className="a-step-pill muted">已压缩</span>
      <span className="a-compact-title">较早对话已归档为摘要</span>
    </summary>
    <div className="a-compact-body">
      <div className="a-kv"><span>诊断</span><p>{item.card.core_problem_and_inspection || "—"}</p></div>
      <div className="a-kv"><span>后续</span><p>{item.card.next_plan || "—"}</p></div>
      {item.card.tried_and_failed.length > 0 && (
        <div className="a-kv"><span>已排除</span><p>{item.card.tried_and_failed.join("；")}</p></div>
      )}
    </div>
  </details>;
}

function ReasoningFold({
  block, isLive, defaultOpen,
}: {
  block: Extract<ChatBlock, { kind: "reasoning" }>;
  isLive?: boolean;
  defaultOpen?: boolean;
}) {
  const [open, setOpen] = useState(Boolean(defaultOpen));
  useEffect(() => { setOpen(Boolean(defaultOpen)); }, [defaultOpen]);
  const dur = formatDuration(block.durationMs);
  const liveHint = isLive && !open ? previewSnippet(block.text) : "";

  return <details className="a-thought-card" open={open}
    onToggle={(e) => setOpen(e.currentTarget.open)}>
    <summary>
      <span className={`a-dot ${isLive ? "running" : "muted"}`} aria-hidden="true" />
      <span className="a-thought-label">{isLive ? "思考中…" : "思考过程"}</span>
      {liveHint && <span className="a-tool-hint">{liveHint}</span>}
      {dur && <span className="a-thought-dur mono">{dur}</span>}
    </summary>
    <div className="a-thought-body">
      <p>{block.text}</p>
    </div>
  </details>;
}

function WorkProcessFold({
  blocks, isLive, expandByDefault, onArtifact,
}: {
  blocks: WorkBlock[];
  isLive?: boolean;
  expandByDefault?: boolean;
  onArtifact: (id: string) => void;
}) {
  const [open, setOpen] = useState(Boolean(expandByDefault));
  useEffect(() => { setOpen(Boolean(expandByDefault)); }, [expandByDefault]);

  const tools = blocks.filter((b): b is Extract<ChatBlock, { kind: "tool" }> => b.kind === "tool");
  const totalMs = blocks.reduce((sum, b) => sum + (b.kind === "reasoning" ? (b.durationMs ?? 0) : 0), 0);
  const errorCount = tools.filter((t) => t.status === "ERROR").length;
  const activeStep = isLive ? blocks.at(-1) : undefined;
  const activeHint = activeStep?.kind === "tool"
    ? humanToolName(activeStep.toolName).title
    : activeStep?.kind === "reasoning"
      ? previewSnippet(activeStep.text, 40)
      : "";
  const statParts = [
    tools.length > 0 ? `${tools.length} 步工具` : "",
    formatDuration(totalMs),
  ].filter(Boolean).join(" · ");
  const dotTone = isLive ? "running" : errorCount > 0 ? "warn" : "ok";

  return <details className="a-work-fold" open={open}
    onToggle={(e) => setOpen(e.currentTarget.open)}>
    <summary className="a-work-head">
      <span className={`a-dot ${dotTone}`} aria-hidden="true" />
      <span className="a-work-title">{isLive ? "执行中…" : "思考与工具"}</span>
      {activeHint && <span className="a-tool-hint">{activeHint}</span>}
      {!activeHint && tools.length > 0 && (
        <span className="a-tool-hint">{tools.slice(0, 3).map((t) => humanToolName(t.toolName).title).join(" → ")}</span>
      )}
      <span className="a-work-meta mono">
        {statParts}
        {errorCount > 0 && <span className="a-step-pill warn">{errorCount} 失败</span>}
      </span>
    </summary>
    <div className="a-work-body">
      {blocks.map((block, idx) => (
        <MessageBlock key={idx} block={block} isLive={isLive && idx === blocks.length - 1}
          expandThinking={block.kind === "reasoning"} onArtifact={onArtifact} />
      ))}
    </div>
  </details>;
}

export interface TurnBlockExtras {
  sessionId?: string;
  editingUser?: boolean;
  editDraft?: string;
  onEditDraft?: (value: string) => void;
  onEditCommit?: () => void;
  onEditCancel?: () => void;
  onRetryError?: () => void;
  retryDisabled?: boolean;
}

/** 将整轮对话块分组渲染：连续的思考与工具调用折叠归组，提问与正文直接呈现。 */
export function TurnBlocks({
  blocks, isLive, expandThinking, onArtifact, extras,
}: {
  blocks: ChatBlock[];
  isLive?: boolean;
  expandThinking?: boolean;
  onArtifact: (id: string) => void;
  extras?: TurnBlockExtras;
}) {
  const segments = useMemo(() => groupSegments(blocks), [blocks]);
  return <>
    {segments.map((seg, idx) => {
      const lastSeg = idx === segments.length - 1;
      if (seg.kind === "work") {
        return <WorkProcessFold key={`w_${seg.index}`} blocks={seg.blocks}
          isLive={isLive && lastSeg} expandByDefault={expandThinking} onArtifact={onArtifact} />;
      }
      return <MessageBlock key={`s_${seg.index}`} block={seg.block}
        isLive={isLive && lastSeg} expandThinking={expandThinking} onArtifact={onArtifact} extras={extras} />;
    })}
  </>;
}

export function MessageBlock({ block, isLive, expandThinking, onArtifact, extras }: {
  block: ChatBlock;
  isLive?: boolean;
  expandThinking?: boolean;
  onArtifact: (id: string) => void;
  extras?: TurnBlockExtras;
}) {
  if (block.kind === "user") {
    if (extras?.editingUser) {
      return <form className="a-message a-msg-user a-msg-editing"
        onSubmit={(e) => { e.preventDefault(); extras.onEditCommit?.(); }}>
        <textarea className="a-edit-area" rows={3} autoFocus
          value={extras.editDraft ?? block.text}
          onChange={(e) => extras.onEditDraft?.(e.currentTarget.value)}
          onKeyDown={(e) => {
            if (e.key === "Escape") { e.preventDefault(); extras.onEditCancel?.(); }
            else if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) { e.preventDefault(); extras.onEditCommit?.(); }
          }} />
        <UserImageStrip sessionId={extras.sessionId} images={block.images} localPreviews={block.localPreviews} />
        <div className="a-edit-acts">
          <button type="button" className="btn a-mini-btn" onClick={extras.onEditCancel}>取消</button>
          <button type="submit" className="cta a-mini-btn"
            disabled={extras.retryDisabled || (!(extras.editDraft ?? "").trim() && !block.images?.length)}>
            保存并重发
          </button>
        </div>
      </form>;
    }
    return <div className="a-message a-msg-user">
      <UserImageStrip sessionId={extras?.sessionId} images={block.images} localPreviews={block.localPreviews} />
      {block.text && <p className="a-user-body">{renderUserText(block.text)}</p>}
    </div>;
  }

  if (block.kind === "reasoning") {
    return <ReasoningFold block={block} isLive={isLive} defaultOpen={expandThinking} />;
  }

  if (block.kind === "incomplete") return <p className="notice amber" role="status">{block.message}</p>;
  if (block.kind === "error") {
    return <div className="a-turn-error" role="alert">
      <div className="a-turn-error-head">
        <span className="a-dot bad" aria-hidden="true" />
        <strong>本轮执行中断</strong>
        {block.code && <span className="a-step-pill bad mono">{block.code}</span>}
        {extras?.onRetryError && (
          <button type="button" className="a-tool-act a-err-retry" disabled={extras.retryDisabled}
            onClick={extras.onRetryError}>↻ 重试</button>
        )}
      </div>
      <p className="a-turn-error-msg">{block.message}</p>
      {block.hint && <p className="a-turn-error-hint">{block.hint}</p>}
    </div>;
  }

  if (block.kind === "tool") {
    const { title } = humanToolName(block.toolName);
    const st = humanToolStatus(block.status);
    const dur = formatDuration(block.durationMs);
    const hint = summarizeToolResult(block.content) || summarizeToolArgs(block.arguments);
    const argsStr = block.arguments && Object.keys(block.arguments as Record<string, unknown>).length > 0
      ? JSON.stringify(block.arguments, null, 2) : "";
    const detail = block.content == null ? "" : typeof block.content === "string"
      ? block.content : JSON.stringify(block.content, null, 2);
    const hasDetails = Boolean(argsStr || detail);

    const head = <>
      <span className={`a-dot ${st.tone}`} aria-hidden="true" />
      <span className="a-tool-title">{title}</span>
      {hint && <span className="a-tool-hint" title={hint}>{hint}</span>}
      <span className="a-tool-right">
        {dur && <span className="a-thought-dur mono">{dur}</span>}
        {block.artifactId && (
          <button type="button" className="a-tool-act" onClick={(e) => {
            e.preventDefault();
            e.stopPropagation();
            onArtifact(block.artifactId!);
          }}>查看输出</button>
        )}
        <span className={`a-step-pill ${st.tone}`}>{st.label}</span>
      </span>
    </>;

    if (!hasDetails) {
      return <div className="a-tool-card static"><div className="a-tool-head">{head}</div></div>;
    }

    return <details className="a-tool-card">
      <summary className="a-tool-head">{head}</summary>
      <div className="a-tool-detail">
        {argsStr && <div className="a-tool-sec">
          <span className="a-tool-sec-label">参数</span>
          <pre>{argsStr}</pre>
        </div>}
        {detail && <div className="a-tool-sec">
          <span className="a-tool-sec-label">结果</span>
          <pre>{detail}</pre>
        </div>}
      </div>
    </details>;
  }

  return <div className="a-message a-msg-assistant">
    <MarkdownView text={block.text} />
  </div>;
}
