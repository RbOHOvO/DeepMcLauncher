//! 绘制带有独立选择、展开与图标状态的版本模组行。
import { memo, useState } from "react";
import { openExternalUrl, openInstanceSubdir, toDmcError } from "@/api/dmc";
import { PROJECT_FALLBACK_ICON } from "@/assets/icons";
import { CompanionTile, type CompanionSlug } from "@/pages/downloads/Tiles";
import { useAppActions } from "@/state/store";
import { formatBytes } from "@/utils/format";
import type { InstalledMod, ModUpdateItem } from "./modFiles";

const KNOWN_SLUGS = new Set<CompanionSlug>(["fabric-api", "sodium", "iris", "embeddium", "oculus", "qsl"]);

export function shortVersion(raw?: string): string {
  if (!raw) return "";
  const cleaned = raw.trim().split("+")[0];
  return cleaned.length > 18 ? `${cleaned.slice(0, 17)}…` : cleaned;
}

export function formatModSize(bytes: number): string {
  return formatBytes(bytes, { iec: true });
}

export const ModIcon = memo(function ModIcon({ item }: { item: InstalledMod }) {
  const src = item.icon_data_url || item.icon_url;
  const [brokenSrc, setBrokenSrc] = useState<string | null>(null);
  if (src && brokenSrc !== src) {
    return <img className="proj-icon" src={src} alt="" loading="eager" decoding="async"
      referrerPolicy="no-referrer" onError={() => setBrokenSrc(src)} />;
  }
  const slug = item.mod_id?.toLowerCase() as CompanionSlug | undefined;
  if (slug && KNOWN_SLUGS.has(slug)) {
    return <span className="proj-icon"><CompanionTile slug={slug} size={38} /></span>;
  }
  return <span className="proj-icon" aria-hidden="true" dangerouslySetInnerHTML={{ __html: PROJECT_FALLBACK_ICON }} />;
});

export interface ModRowProps {
  instanceId: string;
  item: InstalledMod;
  baseFile: string;
  isOpen: boolean;
  isPicked: boolean;
  updateItem?: ModUpdateItem;
  needsManualUpdate: boolean;
  updating: boolean;
  onCheck: (fileName: string, checked: boolean, shiftKey: boolean) => void;
  onToggleExpand: (fileName: string) => void;
  onToggleEnabled: (item: InstalledMod) => void;
  onUpdate: (updateItem: ModUpdateItem) => void;
  onRemove: (item: InstalledMod) => void;
}

export const ModRow = memo(function ModRow({
  instanceId, item, baseFile, isOpen, isPicked,
  updateItem, needsManualUpdate, updating,
  onCheck, onToggleExpand, onToggleEnabled, onUpdate, onRemove,
}: ModRowProps) {
  const { pushToast } = useAppActions();
  const name = item.display_name || item.file_name.replace(/\.jar(?:\.disabled)?$/i, "");
  const ver = shortVersion(item.version);
  const subline = item.description || `${baseFile} · ${formatModSize(item.size_bytes)}`;
  const nextVer = updateItem ? shortVersion(updateItem.latest.version_number) : "";
  const openExternal = (url: string, label: string) => {
    void openExternalUrl(url).catch((failure) => {
      pushToast({ tone: "error", message: `打开${label}失败`, error: toDmcError(failure) });
    });
  };
  return <div className={`res-row-wrap${isOpen ? " is-open" : ""}${isPicked ? " is-picked" : ""}`}>
    <div className={`res-item${item.enabled ? "" : " is-off"}`}>
      <input className="res-check" type="checkbox" aria-label={`选择 ${name}`} checked={isPicked}
        onChange={(event) => onCheck(item.file_name, event.target.checked, (event.nativeEvent as MouseEvent).shiftKey)} />
      <div className="res-main-hit" onClick={() => onToggleExpand(item.file_name)}>
        <ModIcon item={item} />
        <div className="res-title">
          <b>
            <span className="res-name">{name}</span>
            {ver && <span className="res-ver-tag mono">v{ver}</span>}
            {nextVer && <span className="res-upd-tag mono" title={`可更新至 ${updateItem?.latest.version_number}`}>→ v{nextVer}</span>}
            {needsManualUpdate && !nextVer && <span className="res-manual-tag" title="远端存在多个发布文件，请前往 Modrinth 手动挑选">需手动更新</span>}
            {!item.enabled && <span className="res-off-tag">已禁用</span>}
          </b>
          <small title={item.description || item.file_name}>{subline}</small>
        </div>
      </div>
      <div className="res-actions">
        {updateItem && <button type="button" className="res-upd-btn" disabled={updating}
          title={`更新至 ${updateItem.latest.version_number}`} onClick={() => onUpdate(updateItem)}>
          {updating ? "更新中…" : "更新"}
        </button>}
        {item.mcmod_url && <button type="button" className="res-ico-btn" title="在 MC 百科查看"
          aria-label={`在 MC 百科查看 ${name}`} onClick={() => openExternal(item.mcmod_url!, "MC 百科")}>
          <svg viewBox="0 0 16 16" aria-hidden="true">
            <path fill="none" stroke="currentColor" strokeWidth="1.45" d="M2.5 3.2h4.2c.8 0 1.3.4 1.3 1.2v8.8c0-.7-.6-1.1-1.4-1.1H2.5V3.2Zm11 0H9.3c-.8 0-1.3.4-1.3 1.2v8.8c0-.7.6-1.1 1.4-1.1h4.1V3.2Z" />
          </svg>
        </button>}
        <button type="button" role="switch" className="toggle res-toggle" aria-label={`${item.enabled ? "禁用" : "启用"} ${name}`}
          aria-checked={item.enabled} onClick={() => onToggleEnabled(item)}>
          <span>ON</span><span>OFF</span>
        </button>
        <button type="button" className="res-ico-btn del" title="移入回收区" aria-label={`移入回收区 ${name}`}
          onClick={() => onRemove(item)}>
          <svg viewBox="0 0 16 16" aria-hidden="true">
            <path fill="none" stroke="currentColor" strokeWidth="1.45" d="M2.5 4.2h11M5.8 4.2V2.7h4.4v1.5M4.2 4.2l.6 9.3h6.4l.6-9.3M6.7 6.8v4.5M9.3 6.8v4.5" />
          </svg>
        </button>
      </div>
    </div>
    {isOpen && <div className="res-detail">
      <div className="res-detail-meta mono">
        <span title={item.file_name}>{baseFile}</span>
        <span>{formatModSize(item.size_bytes)}</span>
        {item.mod_id && <span>ID: {item.mod_id}</span>}
        {item.authors?.length ? <span>作者: {item.authors.join(", ")}</span> : null}
        {updateItem && <span className="res-detail-upd">新版文件: {updateItem.file.filename}</span>}
      </div>
      <div className="res-detail-links">
        {item.mcmod_url && <button type="button" className="res-link-btn"
          onClick={() => openExternal(item.mcmod_url!, "MC 百科")}>MC 百科 ↗</button>}
        {item.modrinth_url && <button type="button" className="res-link-btn"
          onClick={() => openExternal(item.modrinth_url!, "Modrinth 页面")}>Modrinth ↗</button>}
        <button type="button" className="res-link-btn"
          onClick={() => void openInstanceSubdir(instanceId, "mods").catch((failure) => {
            pushToast({ tone: "error", message: "打开模组目录失败", error: toDmcError(failure) });
          })}>打开目录</button>
      </div>
    </div>}
  </div>;
});
