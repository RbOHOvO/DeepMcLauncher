//! 离线账号本地 PNG 皮肤选择器：按解码字节校验 ≤ 128 KiB PNG 并以双层像素头实时预览。
import { useEffect, useRef, type ChangeEvent } from "react";
import { PixelFace } from "@/components/PixelFace";

const PNG_PREFIX = "data:image/png;base64,";
const MAX_SKIN_BYTES = 128 * 1024;

function decodedBase64Bytes(base64: string): number {
  const clean = base64.trim();
  const pad = clean.endsWith("==") ? 2 : clean.endsWith("=") ? 1 : 0;
  return Math.max(0, Math.floor((clean.length * 3) / 4) - pad);
}

export function OfflineSkinPicker({
  skinUrl,
  disabled,
  onChange,
  onError,
}: {
  skinUrl: string;
  disabled: boolean;
  onChange: (nextDataUrl: string) => void;
  onError: (message: string) => void;
}) {
  const aliveRef = useRef(true);
  useEffect(() => {
    aliveRef.current = true;
    return () => { aliveRef.current = false; };
  }, []);

  function handlePick(event: ChangeEvent<HTMLInputElement>) {
    const file = event.target.files?.[0];
    event.target.value = "";
    if (!file) return;
    if (file.type !== "image/png" && !/\.png$/i.test(file.name)) {
      onError("离线皮肤仅支持 PNG 格式图片（64×64 或 64×32）。");
      return;
    }
    if (file.size > MAX_SKIN_BYTES) {
      onError("本地皮肤 PNG 文件大小须在 128 KiB 以内。");
      return;
    }
    const reader = new FileReader();
    reader.onload = () => {
      if (!aliveRef.current) return;
      const result = typeof reader.result === "string" ? reader.result : "";
      if (!result.startsWith(PNG_PREFIX)) {
        onError("未能读取有效的 PNG 皮肤数据。");
        return;
      }
      if (decodedBase64Bytes(result.slice(PNG_PREFIX.length)) > MAX_SKIN_BYTES) {
        onError("本地皮肤 PNG 文件大小须在 128 KiB 以内。");
        return;
      }
      onChange(result);
    };
    reader.onerror = () => { if (aliveRef.current) onError("读取本地皮肤文件失败。"); };
    reader.readAsDataURL(file);
  }

  return (
    <div className="st-field">
      <span>自定义皮肤（可选）</span>
      <div className="st-skin-upload">
        <span className="st-skin-preview">
          <PixelFace skinUrl={skinUrl || undefined} />
        </span>
        <div className="st-skin-meta">
          <div className="st-skin-btns">
            <label className={`btn st-skin-pick${disabled ? " is-disabled" : ""}`}>
              <input type="file" accept="image/png" hidden disabled={disabled} onChange={handlePick} />
              导入本地皮肤 PNG（可选）
            </label>
            {skinUrl && (
              <button type="button" className="btn" disabled={disabled} onClick={() => onChange("")}>
                清除
              </button>
            )}
          </div>
          <small>{skinUrl ? "已载入本地皮肤，将随离线账号保存并预览头像" : "支持 64×64 或 64×32 标准皮肤 PNG，大小 ≤ 128 KiB"}</small>
        </div>
      </div>
    </div>
  );
}
