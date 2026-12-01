//! Render only viewport rows, retaining row identity across scrolling and log eviction.
import { memo, useLayoutEffect, useRef, useState } from "react";
import type { LogView } from "@/state/logWindow";

const LINE_HEIGHT = 25;
const VIEW_HEIGHT = 300;
const OVERSCAN = 4;

const LogLine = memo(function LogLine({ text }: { text: string }) {
  return <div className="virtual-log-line" style={{ height: LINE_HEIGHT }} title={text}>{text}</div>;
});

export const VirtualLogPane = memo(function VirtualLogPane({ view }: { view: LogView }) {
  const viewport = useRef<HTMLDivElement>(null);
  const follow = useRef(true);
  const [scrollTop, setScrollTop] = useState(0);
  const totalHeight = view.length * LINE_HEIGHT;
  const top = follow.current ? Math.max(0, totalHeight - VIEW_HEIGHT) : scrollTop;
  const first = Math.max(0, Math.floor(top / LINE_HEIGHT) - OVERSCAN);
  const last = Math.min(view.length, Math.ceil((top + VIEW_HEIGHT) / LINE_HEIGHT) + OVERSCAN);

  useLayoutEffect(() => {
    const element = viewport.current;
    if (element && follow.current) element.scrollTop = element.scrollHeight;
  }, [totalHeight]);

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
          {view.rows(first, last).map(({ id, text }) => <LogLine key={id} text={text} />)}
        </div>
      </div>
    </div>
  );
});
