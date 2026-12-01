/** 展示消息中的图片附件、灯箱预览与单轮工具轨迹。 */
import { useEffect, useState } from "react";
import { createPortal } from "react-dom";
import { useLauncherPrefs } from "@/state/launcherPrefs";
import type { ChatTurn } from "../chatRecords";
import { formatDuration, formatTokens, humanToolName, humanToolStatus } from "../humanFormat";
import { readSessionImage } from "../sessionActions";
import type { ImageAttachmentRef } from "../sessionTypes";

function PersistedThumb({
  sessionId, item, onPreview,
}: {
  sessionId: string;
  item: ImageAttachmentRef;
  onPreview: (src: string, name: string) => void;
}) {
  const [src, setSrc] = useState<string | null>(null);
  const [failed, setFailed] = useState(false);

  useEffect(() => {
    let alive = true;
    void readSessionImage(sessionId, item.attachment_id).then((url) => {
      if (alive) setSrc(url);
    }).catch(() => {
      if (alive) setFailed(true);
    });
    return () => { alive = false; };
  }, [sessionId, item.attachment_id]);

  if (failed) {
    return <span className="a-user-img-miss mono" title="图片附件已被清理">[{item.file_name}]</span>;
  }
  if (!src) {
    return <span className="a-user-img-loading" aria-label={`加载图片 ${item.file_name}`} />;
  }
  return <button type="button" className="a-user-img-thumb" title={`点击查看大图：${item.file_name}`}
    onClick={() => onPreview(src, item.file_name)}>
    <img src={src} alt={item.file_name} />
  </button>;
}

export function UserImageStrip({
  sessionId, images, localPreviews,
}: {
  sessionId?: string;
  images?: ImageAttachmentRef[];
  localPreviews?: { name: string; dataUrl: string }[];
}) {
  const [preview, setPreview] = useState<{ src: string; name: string } | null>(null);

  useEffect(() => {
    if (!preview) return;
    const onKey = (e: KeyboardEvent) => { if (e.key === "Escape") setPreview(null); };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [preview]);

  const hasPersisted = Boolean(sessionId && images && images.length > 0);
  const hasLocal = Boolean(localPreviews && localPreviews.length > 0);
  if (!hasPersisted && !hasLocal) return null;

  return <>
    <div className="a-user-imgs">
      {hasLocal && localPreviews!.map((p, i) => (
        <button key={`l_${i}`} type="button" className="a-user-img-thumb" title={p.name}
          onClick={() => setPreview({ src: p.dataUrl, name: p.name })}>
          <img src={p.dataUrl} alt={p.name} />
        </button>
      ))}
      {!hasLocal && hasPersisted && images!.map((img) => (
        <PersistedThumb key={img.attachment_id} sessionId={sessionId!} item={img}
          onPreview={(src, name) => setPreview({ src, name })} />
      ))}
    </div>
    {preview && createPortal(
      <div className="a-lightbox" role="dialog" aria-modal="true" aria-label={preview.name}
        onClick={() => setPreview(null)}>
        <div className="a-lightbox-box" onClick={(e) => e.stopPropagation()}>
          <div className="a-lightbox-head">
            <span className="mono">{preview.name}</span>
            <button type="button" className="btn a-mini-btn" onClick={() => setPreview(null)}>关闭</button>
          </div>
          <img src={preview.src} alt={preview.name} />
        </div>
      </div>,
      document.body,
    )}
  </>;
}

/** 展开单轮 DSH 轨迹明细：按模型步骤展示输入/输出 Token、KV 缓存命中率与工具执行耗时。 */
export function TurnTrajectoryPanel({ turn }: { turn: ChatTurn }) {
  const { devTelemetry } = useLauncherPrefs();
  if (!devTelemetry || turn.steps.length === 0) return null;
  return <div className="a-traj-panel" role="region" aria-label="轮次执行轨迹">
    <div className="a-traj-head">
      <span className="micro">步骤轨迹</span>
      <span className="micro mono">{turn.steps.length} 步</span>
    </div>
    <table className="a-traj-table mono">
      <thead>
        <tr>
          <th>#</th>
          <th>输入</th>
          <th>缓存命中</th>
          <th>输出</th>
          <th>工具调用与耗时</th>
        </tr>
      </thead>
      <tbody>
        {turn.steps.map((step) => {
          const u = step.usage;
          const hit = u ? (u.prompt_cache_hit_tokens ?? u.cached_tokens ?? 0) : 0;
          const pct = u && u.prompt_tokens > 0 ? Math.min(100, Math.round((hit / u.prompt_tokens) * 100)) : null;
          return <tr key={step.index}>
            <td>#{step.index}</td>
            <td>{u ? formatTokens(u.prompt_tokens) : "—"}</td>
            <td>{pct !== null ? `${pct}% (${formatTokens(hit)})` : "—"}</td>
            <td>{u ? formatTokens(u.completion_tokens) : "—"}</td>
            <td className="a-traj-tools">
              {step.tools.length === 0
                ? <span className="muted">{step.hasText ? "最终答复" : "推理"}</span>
                : step.tools.map((t, i) => {
                  const st = humanToolStatus(t.status);
                  const dur = formatDuration(t.durationMs);
                  return <span key={i} className={`a-traj-chip ${st.tone}`} title={t.toolName}>
                    {humanToolName(t.toolName).title}{dur ? ` · ${dur}` : ""}
                  </span>;
                })}
            </td>
          </tr>;
        })}
      </tbody>
    </table>
  </div>;
}
