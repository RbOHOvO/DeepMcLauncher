/** 游戏截图画廊与灯箱大图预览（对标 v26 截图页，仅读取当前版本 screenshots/ 目录）。 */
import { memo, useCallback, useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import {
  dmcCall, listScreenshots, openInstanceSubdir, readScreenshotDataUrl,
  type ScreenshotEntry,
} from "@/api/dmc";
import type { InstanceRecord } from "@/api/types";
import {
  invalidatePrefix, peekCached, shotDataUrlKey, shotsListKey, STATIC_TTL_MS, useCachedQuery,
} from "@/state/dataCache";
import { useAppActions } from "@/state/store";
import { FileStatus, formatSize } from "./FileStatus";
import { useOperation, useQuery } from "./operations";

function formatShotTitle(fileName: string): string {
  return fileName.replace(/\.(?:png|jpe?g|webp)$/i, "").replace(/_/g, " ");
}

function formatShotTime(ts: number | null): string {
  if (ts == null) return "本地截图";
  const d = new Date(ts * 1000);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

const ShotPreview = memo(function ShotPreview({ instanceId, fileName, fit = "cover" }: {
  instanceId: string; fileName: string; fit?: "cover" | "contain";
}) {
  const cacheKey = shotDataUrlKey(instanceId, fileName);
  const lazy = fit === "cover";
  const placeholderRef = useRef<HTMLSpanElement>(null);
  const [observedKey, setObservedKey] = useState<string | null>(null);
  const isVisible = !lazy || observedKey === cacheKey || peekCached<string>(cacheKey) !== undefined;

  useEffect(() => {
    if (isVisible) return;
    const node = placeholderRef.current;
    if (!node || typeof IntersectionObserver === "undefined") {
      setObservedKey(cacheKey);
      return;
    }
    const target = node.closest(".shot-card") ?? node;
    const root = node.closest(".scroll");
    const observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((entry) => entry.isIntersecting)) {
          setObservedKey(cacheKey);
          observer.disconnect();
        }
      },
      { root, rootMargin: "240px" },
    );
    observer.observe(target);
    return () => observer.disconnect();
  }, [isVisible, cacheKey]);

  const loadUrl = useCallback(
    () => readScreenshotDataUrl(instanceId, fileName),
    [instanceId, fileName],
  );
  const query = useCachedQuery<string>(isVisible ? cacheKey : null, loadUrl, {
    ttlMs: STATIC_TTL_MS,
  });

  if (query.error) return <span className="shot-placeholder micro">预览加载失败</span>;
  if (!query.data) return <span ref={placeholderRef} className="shot-placeholder" aria-hidden="true" />;
  return <img src={query.data} alt={fileName} loading="lazy" decoding="async" style={{ objectFit: fit }} />;
});

export default function ShotsTab({ instance }: { instance: InstanceRecord }) {
  const { pushToast } = useAppActions();
  const shots = useQuery(() => listScreenshots(instance.id), shotsListKey(instance.id));
  const { busy, error, run } = useOperation();
  const [activeIndex, setActiveIndex] = useState<number | null>(null);
  const [confirmFile, setConfirmFile] = useState<string | null>(null);
  const items = shots.data ?? [];
  const totalBytes = items.reduce((sum, item) => sum + item.size_bytes, 0);
  const activeShot = activeIndex !== null ? items[activeIndex] : undefined;

  useEffect(() => {
    if (activeIndex === null) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") setActiveIndex(null);
      else if (event.key === "ArrowLeft" && items.length > 1) {
        setActiveIndex((prev) => prev === null ? null : (prev - 1 + items.length) % items.length);
      } else if (event.key === "ArrowRight" && items.length > 1) {
        setActiveIndex((prev) => prev === null ? null : (prev + 1) % items.length);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [activeIndex, items.length]);

  function openFolder() {
    void run("正在打开截图目录…", async () => {
      await openInstanceSubdir(instance.id, "screenshots");
    });
  }

  function copyPath(shot: ScreenshotEntry) {
    void navigator.clipboard.writeText(shot.rel_path).then(
      () => pushToast({ tone: "success", message: `已复制路径：${shot.rel_path}` }),
      () => pushToast({ tone: "info", message: shot.rel_path }),
    );
  }

  function removeShot(shot: ScreenshotEntry) {
    setConfirmFile(null);
    void run("正在删除截图…", async () => {
      await dmcCall("workspace.delete", { instance_id: instance.id, rel_path: shot.rel_path });
      invalidatePrefix(shotDataUrlKey(instance.id, shot.file_name), false);
      setActiveIndex(null);
      shots.reload();
      pushToast({ tone: "info", message: `已删除截图 ${shot.file_name}` });
    });
  }

  const sheetHost = typeof document !== "undefined" ? document.getElementById("sheet") : null;
  const modal = activeShot && activeIndex !== null ? (
    <div id="shot-layer" onClick={(event) => { if (event.target === event.currentTarget) setActiveIndex(null); }}>
      <section id="shot-modal" role="dialog" aria-modal="true" aria-labelledby="shot-title">
        <header>
          <div>
            <h3 id="shot-title">{formatShotTitle(activeShot.file_name)}</h3>
            <span className="mono muted">
              {activeShot.file_name} · {formatShotTime(activeShot.modified_at)} · {formatSize(activeShot.size_bytes)}
            </span>
          </div>
          <button type="button" className="close" aria-label="关闭大图" onClick={() => setActiveIndex(null)}>×</button>
        </header>
        <div className="shot-stage">
          <ShotPreview instanceId={instance.id} fileName={activeShot.file_name} fit="contain" />
        </div>
        <footer>
          <div className="tools">
            <button type="button" className="btn" disabled={items.length <= 1}
              onClick={() => setActiveIndex((activeIndex - 1 + items.length) % items.length)}>← 上一张</button>
            <button type="button" className="btn" disabled={items.length <= 1}
              onClick={() => setActiveIndex((activeIndex + 1) % items.length)}>下一张 →</button>
            <span className="mono muted shot-pager">{activeIndex + 1} / {items.length}</span>
          </div>
          <div className="tools">
            <button type="button" className="btn" onClick={() => copyPath(activeShot)}>复制路径</button>
            <button type="button" className="btn" disabled={!!busy} onClick={openFolder}>打开文件夹</button>
            {confirmFile === activeShot.file_name ? <>
              <button type="button" className="btn danger" disabled={!!busy} onClick={() => removeShot(activeShot)}>确认删除</button>
              <button type="button" className="btn" onClick={() => setConfirmFile(null)}>取消</button>
            </> : <button type="button" className="btn danger" disabled={!!busy}
              onClick={() => setConfirmFile(activeShot.file_name)}>删除截图</button>}
          </div>
        </footer>
      </section>
    </div>
  ) : null;

  return <>
    <div className="section-bar">
      <div><h3>游戏截图</h3><span className="micro">点击查看大图 · 游戏内按 F2 拍摄</span></div>
    </div>
    <FileStatus busy={busy || (shots.loading ? "正在读取截图…" : "")} error={error || shots.error} />
    <div className="scroll">
      {items.length > 0 ? <div className="shot-grid">
        {items.map((shot, index) => <article className="shot-card" key={shot.file_name}>
          <button type="button" className="shot-thumb" aria-label={`查看大图 ${shot.file_name}`}
            onClick={() => { setConfirmFile(null); setActiveIndex(index); }}>
            <ShotPreview instanceId={instance.id} fileName={shot.file_name} />
            <span className="shot-tag">{formatSize(shot.size_bytes)}</span>
          </button>
          <div className="shot-foot">
            <div className="shot-meta">
              <b>{formatShotTitle(shot.file_name)}</b>
              <small className="mono muted">{formatShotTime(shot.modified_at)}</small>
            </div>
            <div className="tools">
              {confirmFile === shot.file_name ? <>
                <button type="button" className="btn danger" disabled={!!busy} onClick={() => removeShot(shot)}>确认</button>
                <button type="button" className="btn" onClick={() => setConfirmFile(null)}>取消</button>
              </> : <button type="button" className="btn danger" disabled={!!busy}
                onClick={() => setConfirmFile(shot.file_name)}>删除</button>}
            </div>
          </div>
        </article>)}
      </div> : !shots.loading && <p className="blank">还没有游戏截图。在游戏里按 F2 截图后会自动出现在这里。</p>}
    </div>
    <div className="tail micro">
      <span>共 {items.length} 张截图 · 占用 {formatSize(totalBytes)}</span>
      <span>保存位置：screenshots/</span>
    </div>
    {modal && (sheetHost ? createPortal(modal, sheetHost) : modal)}
  </>;
}
