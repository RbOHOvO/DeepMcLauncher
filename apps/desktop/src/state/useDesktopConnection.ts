/** 管理 IPC 订阅、限速重连及连接后的权威快照恢复。 */
import { useEffect, useRef, type RefObject } from "react";
import { subscribeDmcEvents } from "@/api/dmc";
import type { DmcEventEnvelope } from "@/api/types";

export function useDesktopConnection(
  active: RefObject<boolean>,
  handleEvent: (event: DmcEventEnvelope) => void,
  reconcile: () => Promise<void>,
  report: (message: string, failure: unknown) => void,
) {
  const connection = useRef<ReturnType<typeof subscribeDmcEvents> | null>(null);
  const retry = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);

  useEffect(() => {
    active.current = true;
    let delay = 250;

    function connect() {
      if (!active.current) return;
      const listener = Promise.resolve().then(() =>
        subscribeDmcEvents((event) => {
          if (active.current && connection.current === listener) handleEvent(event);
        }));
      connection.current = listener;
      void listener.then(
        () => {
          if (active.current && connection.current === listener) void reconcile();
        },
        (failure: unknown) => {
          if (connection.current !== listener) return;
          connection.current = null;
          if (!active.current) return;
          if (delay === 250) {
            report("连接实时事件失败", failure);
            void reconcile();
          }
          retry.current = setTimeout(connect, delay);
          delay = Math.min(delay * 2, 4000);
        },
      );
    }

    if (!connection.current) connect();
    return () => {
      active.current = false;
      // StrictMode 在同一轮重新挂载，可复用尚未释放的订阅。
      queueMicrotask(() => {
        if (active.current) return;
        clearTimeout(retry.current);
        const listener = connection.current;
        connection.current = null;
        void listener?.then((unlisten) => unlisten()).catch(() => {});
      });
    };
  }, [active, handleEvent, reconcile, report]);
}
