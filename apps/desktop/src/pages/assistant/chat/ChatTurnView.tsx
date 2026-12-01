/** 渲染单轮消息、历史操作及轨迹。仅当前轮接收流式增量，编辑草稿留在该轮内。 */
import { memo, useState, type Dispatch, type MouseEvent, type SetStateAction } from "react";
import type { DesktopAiFeedbackEvent, TurnSnapshotRef } from "@/api/types";
import { useContextMenu } from "@/components/ContextMenu";
import { CompactionBanner, CopyGlyph, EditGlyph, ForkGlyph, QuoteGlyph, RetryGlyph, TurnBlocks } from "./ChatBlocks";
import { InteractiveCards } from "./InteractiveCards";
import { TurnTrajectoryPanel } from "./TurnAttachments";
import { buildTurnMenu, copyToClipboard } from "../assistantMenus";
import type { ChatTimelineItem, ChatTurn } from "../chatRecords";
import { formatTokens } from "../humanFormat";
import { undoHint } from "../useChatSession";

function turnUsageLabel(turn: ChatTurn): string {
  const total = turn.usage.reduce((sum, u) => sum + u.total_tokens, 0);
  if (total <= 0) return "";
  const prompt = turn.usage.reduce((sum, u) => sum + u.prompt_tokens, 0);
  const hit = turn.usage.reduce((sum, u) => sum + (u.prompt_cache_hit_tokens ?? u.cached_tokens ?? 0), 0);
  const cacheStr = prompt > 0 && hit > 0 ? ` · 缓存 ${Math.min(100, Math.round((hit / prompt) * 100))}%` : "";
  return `${formatTokens(total)} tok${cacheStr}`;
}

interface TurnProps {
  turn: ChatTurn;
  isLive: boolean;
  cards?: DesktopAiFeedbackEvent[];
  sessionId: string;
  hasModel: boolean;
  locked: boolean;
  undoBlocked: string;
  isEditing: boolean;
  trajOpen: boolean;
  expandThinking: boolean;
  onEditing: Dispatch<SetStateAction<string | undefined>>;
  onTrajectory: Dispatch<SetStateAction<string | undefined>>;
  onQuote: (text: string) => void;
  onArtifact: (id: string) => void;
  onRetry: (turn: ChatTurn, text: string) => void;
  onFork: (seq: number) => void;
  onUndo: (snapshot: TurnSnapshotRef) => void;
  onToast: (message: string) => void;
}

export const ChatTurnView = memo(function ChatTurnView({
  turn, isLive, cards, sessionId, hasModel, locked, undoBlocked, isEditing, trajOpen, expandThinking,
  onEditing, onTrajectory, onQuote, onArtifact, onRetry, onFork, onUndo, onToast,
}: TurnProps) {
  const { openMenu } = useContextMenu();
  const [editDraft, setEditDraft] = useState("");
  const undoAnchor = turn.anchors.find(({ snapshot, canUndo }) => canUndo && undoBlocked !== snapshot.snapshot_id);
  const replyText = isLive ? "" : turn.blocks
    .filter((block) => block.kind === "text")
    .map((block) => block.text)
    .join("\n\n")
    .trim();
  const usageText = isLive ? "" : turnUsageLabel(turn);
  const canBranch = !isLive && turn.startSeq !== undefined && hasModel;
  const forkSeq = turn.lastSeq;
  const fork = forkSeq === undefined ? undefined : () => onFork(forkSeq);
  const retry = canBranch ? () => onRetry(turn, turn.userText) : undefined;

  function edit() {
    setEditDraft(turn.userText);
    onEditing(turn.id);
  }

  function openTurnMenu(event: MouseEvent<HTMLElement>) {
    openMenu(event, buildTurnMenu({
      turn, isLive, running: locked, selectedText: window.getSelection()?.toString().trim() ?? "",
      canUndo: Boolean(undoAnchor),
      onQuote, onArtifact, onToast,
      onEdit: canBranch ? edit : undefined,
      onRetry: retry,
      onFork: isLive ? undefined : fork,
      onUndo: undoAnchor ? () => onUndo(undoAnchor.snapshot) : undefined,
    }));
  }

  return <article className="chat-msg a-turn" onContextMenu={openTurnMenu}>
    <div className="a-turn-blocks">
      <TurnBlocks
        blocks={turn.blocks}
        isLive={isLive}
        expandThinking={expandThinking}
        onArtifact={onArtifact}
        extras={{
          sessionId, editingUser: isEditing, editDraft,
          onEditDraft: setEditDraft,
          onEditCancel: () => onEditing(undefined),
          onEditCommit: () => onRetry(turn, editDraft),
          onRetryError: retry,
          retryDisabled: locked,
        }}
      />
    </div>
    {cards?.map((card) => <InteractiveCards key={card.request_id} request={card} />)}
    {!isLive && <div className="a-turn-foot">
      <div className="a-turn-actions">
        {turn.anchors.map(({ snapshot, canUndo }) => {
          const available = canUndo && undoBlocked !== snapshot.snapshot_id;
          return <span
            key={snapshot.snapshot_id}
            title={available ? undefined : undoHint}
            tabIndex={available ? undefined : 0}
            aria-label={available ? undefined : undoHint}
          >
            <button type="button" className="btn a-mini-btn" disabled={!available || locked}
              onClick={() => onUndo(snapshot)}>↩ 撤回</button>
          </span>;
        })}
        {replyText && <>
          <button type="button" className="a-quiet-act" onClick={async () => {
            if (await copyToClipboard(replyText)) onToast("已复制");
          }}>
            <CopyGlyph /><span>复制</span>
          </button>
          <button type="button" className="a-quiet-act"
            onClick={() => onQuote(`> ${replyText.slice(0, 260).replace(/\n/g, "\n> ")}\n\n`)}>
            <QuoteGlyph /><span>引用</span>
          </button>
        </>}
        {canBranch && <>
          <button type="button" className="a-quiet-act" disabled={locked} onClick={edit}>
            <EditGlyph /><span>编辑</span>
          </button>
          <button type="button" className="a-quiet-act" disabled={locked}
            title="从此轮前分叉并重新生成" onClick={retry}>
            <RetryGlyph /><span>重试</span>
          </button>
        </>}
        {fork && <button type="button" className="a-quiet-act" disabled={locked} onClick={fork}>
          <ForkGlyph /><span>分叉</span>
        </button>}
      </div>
      {(usageText || turn.steps.length > 0) && (
        <button type="button" className={`a-traj-toggle mono${trajOpen ? " on" : ""}`}
          aria-expanded={trajOpen} title="查看本轮每步 Token、缓存命中与工具耗时轨迹"
          onClick={() => onTrajectory((previous) => previous === turn.id ? undefined : turn.id)}>
          {usageText || `${turn.steps.length} 步`}{" · 轨迹 "}{trajOpen ? "▴" : "▾"}
        </button>
      )}
    </div>}
    {!isLive && trajOpen && <TurnTrajectoryPanel turn={turn} />}
  </article>;
});

type HistoryProps = Omit<TurnProps, "turn" | "cards" | "isLive" | "isEditing" | "trajOpen"> & {
  timeline: ChatTimelineItem[];
  cardsByTurn: ReadonlyMap<string, DesktopAiFeedbackEvent[]>;
  editingTurnId?: string;
  openTrajId?: string;
};

/** 历史与实时轮次分开更新；逐字输出和输入草稿不必遍历整条时间线。 */
export const ChatHistory = memo(function ChatHistory({
  timeline, cardsByTurn, editingTurnId, openTrajId, ...actions
}: HistoryProps) {
  return <>{timeline.map((item) => item.kind === "compaction"
    ? <CompactionBanner key={`c_${item.seq}`} item={item} />
    : <ChatTurnView
        key={item.id}
        {...actions}
        turn={item}
        cards={cardsByTurn.get(item.id)}
        isLive={false}
        isEditing={editingTurnId === item.id}
        trajOpen={openTrajId === item.id}
      />)}</>;
});
