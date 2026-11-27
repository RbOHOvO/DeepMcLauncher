/** 版本图标：优先显示自定义图标，缺省时按 PCL 规则回退为对应加载器或核心方块图标。 */
import { useState } from "react";
import type { InstanceRecord, LoaderKind } from "@/api/types";
import { BlockTile, LoaderTile } from "@/pages/downloads/Tiles";

const LOADERS = new Set<string>(["fabric", "neoforge", "forge", "quilt", "vanilla"]);
const BLOCKS = new Set<string>(["release", "snapshot", "old", "april"]);

function inferVanillaBlockType(mcVersion: string): "release" | "snapshot" | "old" | "april" {
  const id = mcVersion.trim().toLowerCase();
  if (/craftmine|potato|infinite|or_b|3d_shareware|15w14a|1\.rv-pre1/.test(id)) return "april";
  if (/^(?:a|b|c|inf-|in-|rd-)\d|^0\./.test(id)) return "old";
  if (/^\d{2}w\d{2}[a-z]|-pre|-rc|-snapshot|\b(?:pre|rc|snapshot)\b/.test(id)) return "snapshot";
  return "release";
}

function safeImageUrl(raw: string): string | undefined {
  const trimmed = raw.trim();
  if (!trimmed) return undefined;
  if (/^data:image\/(?:png|jpeg|webp|gif|svg\+xml);base64,/i.test(trimmed)) return trimmed;
  try {
    const parsed = new URL(trimmed);
    if ((parsed.protocol === "https:" || parsed.protocol === "http:") && !parsed.username && !parsed.password) {
      return parsed.href;
    }
  } catch { /* 非 URL 格式时尝试按内置标识或回退加载器图标。 */ }
  return undefined;
}

export function VersionIcon({ instance, size = 36 }: { instance: InstanceRecord; size?: number }) {
  const [failedSrc, setFailedSrc] = useState<string>();
  const raw = instance.icon?.trim() ?? "";
  const customUrl = safeImageUrl(raw);
  const showCustom = Boolean(customUrl && failedSrc !== customUrl);

  if (showCustom && customUrl) {
    return <span className="ver-icon">
      <img src={customUrl} width={size} height={size} alt="" referrerPolicy="no-referrer"
        onError={() => setFailedSrc(customUrl)} />
    </span>;
  }

  const preset = raw.toLowerCase();
  if (BLOCKS.has(preset)) {
    return <span className="ver-icon"><BlockTile type={preset} size={size} /></span>;
  }
  if (LOADERS.has(preset) && preset !== "vanilla") {
    return <span className="ver-icon"><LoaderTile loader={preset as LoaderKind} size={size} /></span>;
  }

  const loader = instance.game.loader;
  return <span className="ver-icon">
    {loader === "vanilla"
      ? <BlockTile type={inferVanillaBlockType(instance.game.mc_version)} size={size} />
      : <LoaderTile loader={loader} size={size} />}
  </span>;
}
