/** 渲染无边框的两层像素头：未登录或无皮肤时默认展示原版 Steve，正版与自定义皮肤自动裁切双层头。 */
import { memo, useMemo, useState, type SyntheticEvent } from "react";
import { pixelFace, STEVE_SKIN } from "@/assets/pixelFace";

interface PixelFaceProps {
  identity?: string;
  variant?: number;
  skinUrl?: string;
  avatarUrl?: string;
  className?: string;
  id?: string;
}

interface LoadedSkin {
  source: string;
  width: number;
  height: number;
  scale: number;
}

const PNG_DATA_URL_PREFIX = "data:image/png;base64,";
const PNG_DATA_URL_RE = /^data:image\/png;base64,[A-Za-z0-9+/=]+$/;
const MAX_SKIN_BYTES = 128 * 1024;
const MAX_PNG_DATA_URL_LEN = 176_000;

function decodedBytes(base64: string): number {
  const pad = base64.endsWith("==") ? 2 : base64.endsWith("=") ? 1 : 0;
  return Math.max(0, Math.floor((base64.length * 3) / 4) - pad);
}

function imageUrl(candidate?: string): string | undefined {
  if (!candidate) return undefined;
  const trimmed = candidate.trim();
  if (
    trimmed.length <= MAX_PNG_DATA_URL_LEN
    && PNG_DATA_URL_RE.test(trimmed)
    && decodedBytes(trimmed.slice(PNG_DATA_URL_PREFIX.length)) <= MAX_SKIN_BYTES
  ) {
    return trimmed;
  }
  try {
    const url = new URL(trimmed);
    if ((url.protocol === "https:" || url.protocol === "http:") && !url.username && !url.password) {
      if (url.protocol === "http:" && url.hostname.toLowerCase() === "textures.minecraft.net") {
        url.protocol = "https:";
      }
      return url.href;
    }
  } catch { /* 沿用默认原版 Steve 头像。 */ }
  return undefined;
}

export const PixelFace = memo(function PixelFace({
  variant, skinUrl, avatarUrl, className, id,
}: PixelFaceProps) {
  const avatar = imageUrl(avatarUrl);
  const source = avatar ?? imageUrl(skinUrl);
  const [loaded, setLoaded] = useState<LoadedSkin>();
  const head = useMemo(() => ({ __html: pixelFace(variant ?? STEVE_SKIN) }), [variant]);
  const skin = loaded?.source === source ? loaded : undefined;

  function inspectSkin(event: SyntheticEvent<HTMLImageElement>, url: string) {
    const { naturalWidth, naturalHeight } = event.currentTarget;
    if (naturalWidth >= 64 && naturalWidth % 64 === 0
      && (naturalWidth === naturalHeight || naturalWidth === naturalHeight * 2)) {
      setLoaded({ source: url, width: naturalWidth, height: naturalHeight, scale: naturalWidth / 64 });
    }
  }

  if (source && avatar) {
    return <svg id={id} className={className} viewBox="-0.8 -0.8 9.6 9.6" shapeRendering="crispEdges" aria-hidden="true">
      <g dangerouslySetInnerHTML={head} />
      <image href={source} width="8" height="8" preserveAspectRatio="xMidYMid slice" style={{ imageRendering: "pixelated" }} />
    </svg>;
  }

  if (source && skin) {
    const unit = 8 * skin.scale;
    return (
      <svg id={id} className={className} viewBox="-0.8 -0.8 9.6 9.6" shapeRendering="crispEdges" aria-hidden="true">
        <svg viewBox={`${unit} ${unit} ${unit} ${unit}`} width="8" height="8" overflow="hidden">
          <image href={source} width={skin.width} height={skin.height} preserveAspectRatio="xMinYMin meet"
            style={{ imageRendering: "pixelated" }} />
        </svg>
        <g transform="translate(4 4) scale(1.12) translate(-4 -4)">
          <svg viewBox={`${40 * skin.scale} ${unit} ${unit} ${unit}`} width="8" height="8" overflow="hidden">
            <image href={source} width={skin.width} height={skin.height} preserveAspectRatio="xMinYMin meet"
              style={{ imageRendering: "pixelated" }} />
          </svg>
        </g>
      </svg>
    );
  }

  return (
    <>
      <svg id={id} className={className} viewBox="-0.8 -0.8 9.6 9.6" shapeRendering="crispEdges"
        aria-hidden="true" dangerouslySetInnerHTML={head} />
      {source && <img src={source} alt="" hidden referrerPolicy="no-referrer"
        onLoad={(event) => inspectSkin(event, source)}
        onError={() => setLoaded((prev) => (prev?.source === source ? undefined : prev))} />}
    </>
  );
});
