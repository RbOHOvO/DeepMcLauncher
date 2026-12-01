/** 展示当前会话的排队消息，并在轮次中断后提供恢复入口。 */
import { useCallback, useSyncExternalStore } from "react";
import { clearQueue, queueFor, subscribeQueue } from "../turnQueue";

interface ChatQueueBarProps {
  sessionKey: string;
  running: boolean;
  resumeDisabled: boolean;
  onResume: () => void;
  onRestore: () => void;
}

export function ChatQueueBar({ sessionKey, running, resumeDisabled, onResume, onRestore }: ChatQueueBarProps) {
  const subscribe = useCallback((listener: () => void) => subscribeQueue(sessionKey, listener), [sessionKey]);
  const { items: queue, paused: queuePaused } = useSyncExternalStore(subscribe, () => queueFor(sessionKey));
  if (!queue.length) return null;
  const idle = !running;
  const paused = queuePaused && idle;
  const queueLabel = paused ? `队列已暂停（${queue.length} 条）` : `已排队 ${queue.length} 条`;
  return <div className={`a-queue-bar${paused ? " paused" : ""}`}>
    <span>
      {queueLabel}：{queue[0].text.slice(0, 48)}
    </span>
    <div className="a-queue-acts">
      {idle && <>
        <button type="button" className="a-quiet-act" disabled={resumeDisabled}
          onClick={onResume}>继续发送</button>
        <button type="button" className="a-quiet-act" onClick={onRestore}>放回输入框</button>
      </>}
      <button type="button" className="a-quiet-act" onClick={() => clearQueue(sessionKey)}>清空</button>
    </div>
  </div>;
}
