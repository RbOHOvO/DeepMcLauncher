/** 将实时运行版本显示为 v26 的单列滚动 RUN 链。 */
import { memo, useEffect, useMemo, useRef, useState } from "react";
import { toDmcError } from "@/api/dmc";
import { useAppActions, useAppSelector } from "@/state/store";

export const HomeRunRail = memo(function HomeRunRail() {
  const runs = useAppSelector((s) => s.runningInstances);
  const instances = useAppSelector((s) => s.instances);
  const { navigate, pushToast, setSelectedInstanceId, stopRun } = useAppActions();
  const byId = useMemo(() => new Map(instances.map((item) => [item.id, item])), [instances]);
  const chain = useRef<HTMLDivElement>(null);
  const wrap = useRef<HTMLDivElement>(null);
  const popover = useRef<HTMLDivElement>(null);
  const [selected, setSelected] = useState<{ id: string; top: number }>();
  const [stopping, setStopping] = useState(false);
  const run = runs.find(({ run_id }) => run_id === selected?.id);
  const instance = run && byId.get(run.instance_id);
  const scrollable = runs.length > 7;
  const occurrences = new Map<string, number>();
  for (const item of runs) occurrences.set(item.instance_id, (occurrences.get(item.instance_id) ?? 0) + 1);
  const seen = new Map<string, number>();

  useEffect(() => {
    if (!selected) return;
    const closeOutside = (event: PointerEvent) => {
      if (event.target instanceof Node && !wrap.current?.contains(event.target) && !popover.current?.contains(event.target)) {
        setSelected(undefined);
      }
    };
    document.addEventListener("pointerdown", closeOutside);
    return () => document.removeEventListener("pointerdown", closeOutside);
  }, [selected]);

  async function stop() {
    if (!run || stopping) return;
    setStopping(true);
    try { await stopRun(run.run_id); }
    catch (failure) { pushToast({ tone: "error", message: "停止游戏失败", error: toDmcError(failure) }); }
    finally { setStopping(false); }
  }

  return (
    <>
      <div ref={wrap} className={`chain-wrap${runs.length ? "" : " empty"}`} aria-label="运行中的版本"
        onKeyDown={(event) => { if (event.key === "Escape") setSelected(undefined); }}>
        <span className="chain-head">RUN</span>
        <span className="chain-count" id="chain-count" hidden={!scrollable}>{runs.length}</span>
        <button type="button" className="chain-nav up" aria-label="向上滚动运行列表" hidden={!scrollable}
          onClick={() => chain.current?.scrollBy({ top: -111 })}>▲</button>
        <div ref={chain} className="chain" tabIndex={0} onScroll={() => setSelected(undefined)}>
          {runs.map((item) => {
            const ordinal = (seen.get(item.instance_id) ?? 0) + 1;
            seen.set(item.instance_id, ordinal);
            const name = byId.get(item.instance_id)?.name ?? item.instance_id;
            const active = item.run_id === run?.run_id;
            return (
              <div key={item.run_id} className={`run${active ? " active" : ""}`} data-run-id={item.run_id}>
                <button type="button" className="run-dot" aria-label={`查看运行任务 ${name}`}
                  aria-expanded={active} aria-controls="run-popover" onClick={(event) => {
                    const dot = event.currentTarget;
                    const pageBox = wrap.current?.parentElement?.getBoundingClientRect();
                    const box = dot.getBoundingClientRect();
                    const rawTop = pageBox?.height ? (box.top + box.height / 2 - pageBox.top) * 749 / pageBox.height : 100;
                    const top = Math.max(76, Math.min(688, rawTop));
                    setSelected(active ? undefined : { id: item.run_id, top });
                  }}>
                  {(occurrences.get(item.instance_id) ?? 0) > 1 && <span className="run-idx">{ordinal}</span>}
                </button>
              </div>
            );
          })}
        </div>
        <button type="button" className="chain-nav down" aria-label="向下滚动运行列表" hidden={!scrollable}
          onClick={() => chain.current?.scrollBy({ top: 111 })}>▼</button>
      </div>
      <div ref={popover} className="run-popover" id="run-popover" hidden={!run} style={{ top: selected?.top }}
        onKeyDown={(event) => { if (event.key === "Escape") setSelected(undefined); }}>
        {run && <div>
          <button type="button" className="run-select" onClick={() => {
            setSelectedInstanceId(run.instance_id);
            setSelected(undefined);
            navigate("versions");
          }}>{instance?.name ?? run.instance_id}</button>
          <span className={`micro ${run.state === "STARTING" ? "amber" : "good"}`}>
            <i className="dot" aria-hidden="true" />{run.state === "STARTING" ? "启动中" : "运行中"}
          </span>
          <button type="button" className="stop-btn" disabled={stopping} onClick={() => void stop()}>
            <i className="stop-sq" />{stopping ? "停止中…" : "停止"}
          </button>
        </div>}
      </div>
    </>
  );
});
