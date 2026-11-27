/** 版本资源管理辅助视图组件：真实 JAR 图标、PCL2 模组行卡片与资源包/光影包目录列表。 */
import { useState } from "react";
import { dmcCall, openExternalUrl, openInstanceSubdir } from "@/api/dmc";
import { PROJECT_FALLBACK_ICON } from "@/assets/icons";
import { CompanionTile, type CompanionSlug } from "@/pages/downloads/Tiles";
import type { InstalledMod, ModUpdateItem } from "./modActions";
import { useQuery } from "./operations";

const KNOWN_SLUGS = new Set<CompanionSlug>(["fabric-api", "sodium", "iris", "embeddium", "oculus", "qsl"]);

const PACK_ICON: Record<"shader" | "resourcepack", string> = {
  shader: '<svg viewBox="0 0 20 20" aria-hidden="true"><circle cx="10" cy="10" r="3.6" fill="currentColor"/><path fill="currentColor" d="M9.1 1.5h1.8v3.2H9.1ZM9.1 15.3h1.8v3.2H9.1ZM1.5 9.1h3.2v1.8H1.5ZM15.3 9.1h3.2v1.8h-3.2ZM3.4 4.7l1.3-1.3 2.2 2.2-1.3 1.3ZM13.1 14.4l1.3-1.3 2.2 2.2-1.3 1.3ZM15.3 3.4l1.3 1.3-2.2 2.2-1.3-1.3ZM5.6 13.1l1.3 1.3-2.2 2.2-1.3-1.3Z"/></svg>',
  resourcepack: '<svg viewBox="0 0 20 20" aria-hidden="true"><path fill="currentColor" d="M2 2h7.2v7.2H2ZM10.8 2H18v7.2h-7.2ZM2 10.8h7.2V18H2Z"/><rect x="11.6" y="11.6" width="5.6" height="5.6" fill="none" stroke="currentColor" stroke-width="1.8"/></svg>',
};

const PACK_LABELS = { resourcepack: "资源包", shader: "光影包" } as const;

export function shortVersion(raw?: string): string {
  if (!raw) return "";
  const cleaned = raw.trim().split("+")[0];
  return cleaned.length > 18 ? `${cleaned.slice(0, 17)}…` : cleaned;
}

export function formatModSize(bytes: number): string {
  return bytes >= 1048576 ? `${(bytes / 1048576).toFixed(2)} MiB` : `${Math.max(1, Math.round(bytes / 1024))} KiB`;
}

export function ModIcon({ item }: { item: InstalledMod }) {
  const [broken, setBroken] = useState(false);
  if (item.icon_data_url && !broken) {
    return <img className="proj-icon" src={item.icon_data_url} alt="" loading="eager" decoding="async"
      onError={() => setBroken(true)} />;
  }
  const slug = item.mod_id?.toLowerCase() as CompanionSlug | undefined;
  if (slug && KNOWN_SLUGS.has(slug)) {
    return <span className="proj-icon"><CompanionTile slug={slug} size={38} /></span>;
  }
  return <span className="proj-icon" aria-hidden="true" dangerouslySetInnerHTML={{ __html: PROJECT_FALLBACK_ICON }} />;
}

export interface ModRowProps {
  instanceId: string;
  item: InstalledMod;
  name: string;
  ver: string;
  baseFile: string;
  isOpen: boolean;
  isPicked: boolean;
  updateItem?: ModUpdateItem;
  needsManualUpdate: boolean;
  updating: boolean;
  onCheck: (checked: boolean, shiftKey: boolean) => void;
  onToggleExpand: () => void;
  onToggleEnabled: () => void;
  onUpdate: () => void;
  onRemove: () => void;
}

export function ModRow({
  instanceId, item, name, ver, baseFile, isOpen, isPicked,
  updateItem, needsManualUpdate, updating,
  onCheck, onToggleExpand, onToggleEnabled, onUpdate, onRemove,
}: ModRowProps) {
  const subline = item.description || `${baseFile} · ${formatModSize(item.size_bytes)}`;
  const nextVer = updateItem ? shortVersion(updateItem.latest.version_number) : "";
  return <div className={`res-row-wrap${isOpen ? " is-open" : ""}${isPicked ? " is-picked" : ""}`}>
    <div className={`res-item${item.enabled ? "" : " is-off"}`}>
      <input className="res-check" type="checkbox" aria-label={`选择 ${name}`} checked={isPicked}
        onChange={(event) => onCheck(event.target.checked, (event.nativeEvent as MouseEvent).shiftKey)} />
      <div className="res-main-hit" onClick={onToggleExpand}>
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
          title={`更新至 ${updateItem.latest.version_number}`} onClick={onUpdate}>
          {updating ? "更新中…" : "更新"}
        </button>}
        {item.mcmod_url && <button type="button" className="res-ico-btn" title="在 MC 百科查看"
          aria-label={`在 MC 百科查看 ${name}`} onClick={() => void openExternalUrl(item.mcmod_url!)}>
          <svg viewBox="0 0 16 16" aria-hidden="true">
            <path fill="none" stroke="currentColor" strokeWidth="1.45" d="M2.5 3.2h4.2c.8 0 1.3.4 1.3 1.2v8.8c0-.7-.6-1.1-1.4-1.1H2.5V3.2Zm11 0H9.3c-.8 0-1.3.4-1.3 1.2v8.8c0-.7.6-1.1 1.4-1.1h4.1V3.2Z" />
          </svg>
        </button>}
        <button type="button" role="switch" className="toggle res-toggle" aria-label={`${item.enabled ? "禁用" : "启用"} ${name}`}
          aria-checked={item.enabled} onClick={onToggleEnabled}>
          <span>ON</span><span>OFF</span>
        </button>
        <button type="button" className="res-ico-btn del" title="移入回收区" aria-label={`移入回收区 ${name}`}
          onClick={onRemove}>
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
          onClick={() => void openExternalUrl(item.mcmod_url!)}>MC 百科 ↗</button>}
        {item.modrinth_url && <button type="button" className="res-link-btn"
          onClick={() => void openExternalUrl(item.modrinth_url!)}>Modrinth ↗</button>}
        <button type="button" className="res-link-btn"
          onClick={() => void openInstanceSubdir(instanceId, "mods")}>打开目录</button>
      </div>
    </div>}
  </div>;
}

export function PackFiles({ id, category, keyword }: {
  id: string;
  category: "shader" | "resourcepack";
  keyword: string;
}) {
  const dir = category === "shader" ? "shaderpacks" : "resourcepacks";
  const label = PACK_LABELS[category];
  const files = useQuery(() => dmcCall<{ rel_path: string; is_dir: boolean }[]>("workspace.list",
    { instance_id: id, rel_path: dir }), [id, dir], `workspace.list:${id}:${dir}`);
  const entries = files.data ?? [];
  const q = keyword.trim().toLowerCase();
  const filtered = q ? entries.filter((e) => e.rel_path.toLowerCase().includes(q)) : entries;
  return <>
    <div className="scroll">
      {files.loading && <p role="status" className="blank">正在读取文件…</p>}
      {files.error && <p className="notice bad" role="alert">{files.error}</p>}
      {filtered.map((entry) => <div className="res-pack-item" key={entry.rel_path}>
        <span className="res-pack-ico" aria-hidden="true" dangerouslySetInnerHTML={{ __html: PACK_ICON[category] }} />
        <div className="res-title">
          <b><span className="res-name">{entry.rel_path.slice(dir.length + 1)}</span></b>
          <small>{entry.is_dir ? "文件夹" : "压缩包"}</small>
        </div>
      </div>)}
      {!files.loading && !files.error && filtered.length === 0 && <p className="blank">
        {entries.length ? `未找到匹配「${keyword.trim()}」的${label}。` : `当前版本还没有已安装的${label}。`}
      </p>}
    </div>
    <div className="tail micro">
      <span>{q ? `匹配 ${filtered.length} / ` : ""}共 {entries.length} 个{label}</span>
      <span>{dir}/</span>
    </div>
  </>;
}
