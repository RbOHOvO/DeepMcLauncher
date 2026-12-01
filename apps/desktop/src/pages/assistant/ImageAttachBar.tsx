/** 选择、压缩并预览来自剪贴板、本地文件或版本截图的图片附件。 */
import { useEffect, useRef, useState } from "react";
import { listScreenshots, readScreenshotDataUrl, type ScreenshotEntry } from "@/api/dmc";
import { readSessionImage } from "./sessionActions";
import type { ImageAttachmentRef, PendingImage, SessionScope } from "./sessionTypes";

export const MAX_ATTACH_IMAGES = 4;
const MAX_DIMENSION = 1920;
const TARGET_MAX_BYTES = 2 * 1024 * 1024;
const ALLOWED_MIME = new Set(["image/png", "image/jpeg", "image/webp", "image/gif"]);

let nextImgId = 1;

function estimateBase64Bytes(b64: string): number {
  return Math.floor((b64.length * 3) / 4);
}

function splitDataUrl(dataUrl: string): { mime: string; b64: string } | null {
  const m = /^data:(image\/[a-z0-9+.-]+);base64,(.+)$/i.exec(dataUrl.trim());
  if (!m) return null;
  const mime = m[1].toLowerCase() === "image/jpg" ? "image/jpeg" : m[1].toLowerCase();
  return ALLOWED_MIME.has(mime) ? { mime, b64: m[2] } : null;
}

function loadBitmap(dataUrl: string): Promise<HTMLImageElement> {
  return new Promise((resolve, reject) => {
    const img = new Image();
    img.onload = () => resolve(img);
    img.onerror = () => reject(new Error("无法解析图片"));
    img.src = dataUrl;
  });
}

function fileToDataUrl(file: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result ?? ""));
    reader.onerror = () => reject(new Error("读取图片失败"));
    reader.readAsDataURL(file);
  });
}

/** 将本地图片或版本截图规范化为安全体积（<= 2 MiB、<= 1920px）的待发送附件。 */
export async function preparePendingImage(dataUrl: string, fileName: string): Promise<PendingImage> {
  const parsed = splitDataUrl(dataUrl);
  if (!parsed) throw new Error("仅支持 PNG / JPEG / WebP / GIF 格式图片");
  let finalDataUrl = dataUrl;
  let mime = parsed.mime;
  let b64 = parsed.b64;
  let width: number | undefined;
  let height: number | undefined;

  try {
    const img = await loadBitmap(dataUrl);
    width = img.naturalWidth || undefined;
    height = img.naturalHeight || undefined;
    const rawBytes = estimateBase64Bytes(b64);
    const needsResize = (width ?? 0) > MAX_DIMENSION || (height ?? 0) > MAX_DIMENSION || rawBytes > TARGET_MAX_BYTES;
    if (needsResize && mime !== "image/gif" && width && height) {
      const scale = Math.min(1, MAX_DIMENSION / Math.max(width, height));
      const tw = Math.max(1, Math.round(width * scale));
      const th = Math.max(1, Math.round(height * scale));
      const canvas = document.createElement("canvas");
      canvas.width = tw;
      canvas.height = th;
      const ctx = canvas.getContext("2d");
      if (ctx) {
        ctx.drawImage(img, 0, 0, tw, th);
        const outMime = rawBytes > TARGET_MAX_BYTES ? "image/jpeg" : mime;
        const encoded = canvas.toDataURL(outMime, 0.86);
        const re = splitDataUrl(encoded);
        if (re) {
          finalDataUrl = encoded;
          mime = re.mime;
          b64 = re.b64;
          width = tw;
          height = th;
        }
      }
    }
  } catch { /* 非关键尺寸探测失败时保留原图 */ }

  const size_bytes = estimateBase64Bytes(b64);
  if (size_bytes > 4 * 1024 * 1024) {
    throw new Error("图片超过 4 MiB 上限，请先缩小尺寸");
  }
  return {
    id: `pimg_${nextImgId++}`,
    mime_type: mime,
    data_base64: b64,
    data_url: finalDataUrl,
    file_name: fileName || "screenshot.png",
    width,
    height,
    size_bytes,
  };
}

/** 旧附件可能已被清理。重新发送历史提问时仍保留其余可读图片。 */
export async function restoreTurnImages(sessionId: string, refs: ImageAttachmentRef[]) {
  const images: PendingImage[] = [];
  for (const ref of refs) {
    try {
      const dataUrl = await readSessionImage(sessionId, ref.attachment_id);
      images.push(await preparePendingImage(dataUrl, ref.file_name));
    } catch { /* 跳过已不可读的附件。 */ }
  }
  return images.length ? images : undefined;
}

export async function preparePendingImageFile(file: File): Promise<PendingImage> {
  const url = await fileToDataUrl(file);
  return preparePendingImage(url, file.name || "pasted-image.png");
}

const ImageGlyph = () => <svg viewBox="0 0 14 14" aria-hidden="true">
  <rect x="1.5" y="2.2" width="11" height="9.6" rx="1" fill="none" stroke="currentColor" strokeWidth="1.35" />
  <circle cx="4.8" cy="5.3" r="1.1" fill="currentColor" />
  <path fill="none" stroke="currentColor" strokeWidth="1.35" d="M2.2 10.6 5.4 7.5l2.2 2.1 2-1.8 2.2 2.4" />
</svg>;

export function ImageAttachStrip({
  items, onRemove,
}: {
  items: PendingImage[];
  onRemove: (id: string) => void;
}) {
  if (items.length === 0) return null;
  return <div className="a-img-strip" aria-label="待发送图片附件">
    {items.map((item) => (
      <div key={item.id} className="a-img-chip">
        <img src={item.data_url} alt={item.file_name ?? "图片"} />
        <span className="a-img-chip-name" title={item.file_name}>{item.file_name}</span>
        <button type="button" className="a-img-chip-rm" aria-label={`移除 ${item.file_name ?? "图片"}`}
          onClick={() => onRemove(item.id)}>×</button>
      </div>
    ))}
  </div>;
}

export function ImagePickerButton({
  scope, disabled, remaining, onAdd, onToast,
}: {
  scope: SessionScope;
  disabled: boolean;
  remaining: number;
  onAdd: (images: PendingImage[]) => void;
  onToast: (msg: string) => void;
}) {
  const fileRef = useRef<HTMLInputElement>(null);
  const popRef = useRef<HTMLDivElement>(null);
  const [open, setOpen] = useState(false);
  const [shots, setShots] = useState<ScreenshotEntry[] | null>(null);
  const [loadingShots, setLoadingShots] = useState(false);
  const [pickingShot, setPickingShot] = useState("");
  const instanceId = scope.kind === "instance" ? scope.instance_id : null;

  useEffect(() => {
    if (!open) return;
    const onDown = (e: MouseEvent) => {
      if (popRef.current && !popRef.current.contains(e.target as Node)) setOpen(false);
    };
    const onKey = (e: KeyboardEvent) => { if (e.key === "Escape") setOpen(false); };
    document.addEventListener("mousedown", onDown);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("mousedown", onDown);
      document.removeEventListener("keydown", onKey);
    };
  }, [open]);

  useEffect(() => {
    if (!open || !instanceId) return;
    let alive = true;
    setLoadingShots(true);
    void listScreenshots(instanceId).then((list) => {
      if (alive) setShots(list.slice(0, 8));
    }).catch(() => {
      if (alive) setShots([]);
    }).finally(() => {
      if (alive) setLoadingShots(false);
    });
    return () => { alive = false; };
  }, [open, instanceId]);

  async function handleFiles(fileList: FileList | null) {
    if (!fileList || fileList.length === 0) return;
    const picked = Array.from(fileList).slice(0, remaining);
    const out: PendingImage[] = [];
    for (const file of picked) {
      try {
        out.push(await preparePendingImageFile(file));
      } catch (err) {
        onToast(err instanceof Error ? err.message : "图片处理失败");
      }
    }
    if (out.length > 0) onAdd(out);
    if (fileRef.current) fileRef.current.value = "";
  }

  async function pickVersionShot(shot: ScreenshotEntry) {
    if (!instanceId || pickingShot || remaining <= 0) return;
    setPickingShot(shot.file_name);
    try {
      const dataUrl = await readScreenshotDataUrl(instanceId, shot.file_name);
      const item = await preparePendingImage(dataUrl, shot.file_name);
      onAdd([item]);
      setOpen(false);
    } catch (err) {
      onToast(err instanceof Error ? err.message : "读取版本截图失败");
    } finally {
      setPickingShot("");
    }
  }

  return <div ref={popRef} className="a-img-picker">
    <input ref={fileRef} type="file" accept="image/png,image/jpeg,image/webp,image/gif" multiple hidden
      onChange={(e) => void handleFiles(e.currentTarget.files)} />
    <button type="button" className="a-chip-act" disabled={disabled || remaining <= 0}
      title={remaining <= 0 ? `最多附带 ${MAX_ATTACH_IMAGES} 张图片` : "附带截图或图片（也可直接粘贴/拖入）"}
      onClick={() => {
        if (instanceId) setOpen((v) => !v);
        else fileRef.current?.click();
      }}>
      <ImageGlyph /><span>图片</span>
    </button>
    {open && instanceId && (
      <div className="a-img-pop" role="dialog" aria-label="添加图片">
        <div className="a-img-pop-head">
          <span>添加图片</span>
          <span className="mono">最多 {MAX_ATTACH_IMAGES} 张</span>
        </div>
        <div className="a-img-pop-body">
          <button type="button" className="a-img-pop-local" onClick={() => { setOpen(false); fileRef.current?.click(); }}>
            <span>从本机选择图片…</span>
            <span className="mono">↗</span>
          </button>
          <div className="a-img-pop-sec">
            <span className="micro">当前版本最近截图（F2）</span>
            {loadingShots && <small className="a-img-pop-empty">读取中…</small>}
            {!loadingShots && (!shots || shots.length === 0) && (
              <small className="a-img-pop-empty">screenshots/ 目录暂无截图</small>
            )}
            {!loadingShots && shots && shots.length > 0 && (
              <div className="a-img-shot-list">
                {shots.map((s) => (
                  <button key={s.file_name} type="button" className="a-img-shot-item"
                    disabled={Boolean(pickingShot)} onClick={() => void pickVersionShot(s)}>
                    <span className="mono">{s.file_name}</span>
                    {pickingShot === s.file_name && <small>加载中…</small>}
                  </button>
                ))}
              </div>
            )}
          </div>
        </div>
      </div>
    )}
  </div>;
}
