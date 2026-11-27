/** 仅挂载可见日志行及邻近缓冲区，滚动时保持末尾跟随。 */
import { useLayoutEffect, useRef, useState } from "react";
import type { LogRingBuffer } from "@/state/types";

const LINE_HEIGHT = 25;
const VIEW_HEIGHT = 300;
const OVERSCAN = 4;

export function VirtualLogPane({ buffer }: { buffer: LogRingBuffer }) {
  const viewport = useRef<HTMLDivElement>(null);
  const follow = useRef(true);
  const [scrollTop, setScrollTop] = useState(0);
  const totalHeight = buffer.lines.length * LINE_HEIGHT;
  const first = Math.max(0, Math.floor(scrollTop / LINE_HEIGHT) - OVERSCAN);
  const last = Math.min(buffer.lines.length, Math.ceil((scrollTop + VIEW_HEIGHT) / LINE_HEIGHT) + OVERSCAN);

  useLayoutEffect(() => {
    const element = viewport.current;
    if (element && follow.current) {
      element.scrollTop = element.scrollHeight;
      setScrollTop(element.scrollTop);
    }
  }, [buffer]);

  return (
    <div className="virtual-log scroll mono" aria-label="实时日志" tabIndex={0} ref={viewport}
      style={{ height: VIEW_HEIGHT }}
      onScroll={(event) => {
        const element = event.currentTarget;
        follow.current = element.scrollHeight - element.scrollTop - element.clientHeight <= LINE_HEIGHT;
        setScrollTop(element.scrollTop);
      }}>
      <div style={{ height: totalHeight }}>
        <div style={{ paddingTop: first * LINE_HEIGHT }}>
          {buffer.lines.slice(first, last).map((line, index) => (
            <div className="virtual-log-line" key={first + index} style={{ height: LINE_HEIGHT }} title={line}>{line}</div>
          ))}
        </div>
      </div>
    </div>
  );
}
