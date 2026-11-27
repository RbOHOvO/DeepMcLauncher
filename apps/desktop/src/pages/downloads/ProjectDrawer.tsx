/** 资源详情抽屉：还原 v26 2×2 参数规格表、带大小发布版本列表与目标版本安装步骤卡。 */
import { useEffect, useRef, useState } from "react";
import { cancelDmcCall, dmcCall, openExternalUrl, toDmcError } from "@/api/dmc";
import type { InstanceRecord } from "@/api/types";
import { useAppStore } from "@/state/store";
import type { ProjectChoice } from "./ContentTab";
import { formatDownloads, InlineSpinner, ProjectIcon, QueryError } from "./DownloadParts";
import { FormatTile, SourceBadge } from "./Tiles";
import type { Category } from "./navigation";
import { useDownloadQuery } from "./query";

interface Detail {
  id: string; slug: string; display_title: string; description: string; project_type: string; mcmod_url: string | null;
}
interface ReleaseFile { filename: string; primary?: boolean; size?: number }
interface Release {
  id: string; version_number: string; date_published: string;
  loaders: string[]; game_versions: string[]; files?: ReleaseFile[];
}
interface Props {
  target?: InstanceRecord; category: Category; choice: ProjectChoice; filterGame?: string; onClose: () => void;
}

function formatFileSize(files?: ReleaseFile[]): string {
  const primary = files?.find((f) => f.primary) ?? files?.[0];
  const bytes = primary?.size;
  if (!bytes || bytes <= 0) return "—";
  return bytes >= 1048576 ? `${(bytes / 1048576).toFixed(2)} MiB` : `${(bytes / 1024).toFixed(1)} KiB`;
}

export default function ProjectDrawer({ target, category, choice, filterGame, onClose }: Props) {
  const { navigate, refreshAll, pushToast } = useAppStore();
  const [chosenId, setChosenId] = useState("");
  const [installed, setInstalled] = useState("");
  const [busy, setBusy] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const lock = useRef(false);
  const callIdRef = useRef<string | null>(null);

  useEffect(() => {
    setChosenId("");
    setInstalled("");
  }, [choice.id, target?.id, filterGame]);

  const queryGameVersion = filterGame ?? (category !== "modpack" ? target?.game.mc_version : undefined);
  const queryLoaders = (category === "mod" || category === "modpack")
    && target && target.game.loader !== "vanilla" ? [target.game.loader] : [];

  // 市场列表已携带完整标题、简介、slug 与项目类型时直接同步复用，不再重复请求 content.get_project。
  const hasInlineDetail = Boolean(choice.slug && choice.projectType && choice.description !== undefined);
  const detail = useDownloadQuery<Detail>("content.get_project", hasInlineDetail ? null : { id_or_slug: choice.id }, 0, false);
  const releases = useDownloadQuery<Release[]>("content.list_versions", {
    id_or_slug: choice.id,
    loaders: queryLoaders,
    game_versions: queryGameVersion ? [queryGameVersion] : [],
  }, 0, false);
  const [slowFetch, setSlowFetch] = useState(false);
  const loadingAny = detail.loading || releases.loading;
  useEffect(() => {
    if (!loadingAny) { setSlowFetch(false); return; }
    const timer = window.setTimeout(() => setSlowFetch(true), 180);
    return () => window.clearTimeout(timer);
  }, [loadingAny, choice.id]);
  const releaseList = category === "datapack"
    ? (releases.data?.filter((v) => v.loaders.includes("datapack")).length
      ? releases.data.filter((v) => v.loaders.includes("datapack"))
      : releases.data ?? [])
    : (releases.data ?? []);
  const release = releaseList.find((v) => v.id === chosenId) ?? releaseList[0];
  const resolvedTitle = detail.data?.display_title ?? choice.title;
  const resolvedDesc = detail.data?.description ?? choice.description ?? "";
  const resolvedType = detail.data?.project_type ?? choice.projectType;
  const mcmodUrl = detail.data?.mcmod_url ?? choice.mcmodUrl ?? null;
  const hasMcmod = Boolean(mcmodUrl?.startsWith("https://www.mcmod.cn/"));
  const modrinthSlug = detail.data?.slug ?? choice.slug ?? choice.id;
  const modrinthUrl = `https://modrinth.com/${category}/${encodeURIComponent(modrinthSlug)}`;
  const mod = category === "mod" && resolvedType === "mod";
  const compatible = Boolean(target && release?.game_versions.includes(target.game.mc_version)
    && release.loaders.includes(target.game.loader));
  const disabled = !mod || !compatible || busy || installed === release?.id;

  async function install() {
    if (disabled || !target || !release || lock.current) return;
    lock.current = true; setBusy(true); setCancelling(false);
    const callId = `mod_install_${crypto.randomUUID()}`;
    callIdRef.current = callId;
    try {
      await dmcCall("mod.install", { instance_id: target.id, project_id_or_slug: choice.id, version_id: release.id }, undefined, callId);
      setInstalled(release.id);
      pushToast({ tone: "success", message: `已将 ${choice.title} 安装到「${target.name}」` });
      await refreshAll();
    } catch (failure) {
      const error = toDmcError(failure);
      if (error.code === "CANCELLED") pushToast({ tone: "info", message: `已取消安装 ${choice.title}` });
      else pushToast({ tone: "error", message: "安装模组失败", error });
    } finally {
      callIdRef.current = null; lock.current = false; setCancelling(false); setBusy(false);
    }
  }

  function cancel() {
    if (!callIdRef.current || cancelling) return;
    setCancelling(true);
    void cancelDmcCall(callIdRef.current).catch(() => false);
  }

  return <aside className="d-detail" aria-label="项目详情">
    <div className="dl-head-card">
      <ProjectIcon url={choice.icon} large />
      <div className="dl-head-copy">
        <span className="dl-row-meta micro">
          <SourceBadge source="Modrinth" />
          {choice.downloads !== undefined && <span>· {formatDownloads(choice.downloads)}</span>}
        </span>
        <h2>{resolvedTitle}</h2>
      </div>
      <button className="close" aria-label="关闭项目详情" onClick={onClose}>×</button>
    </div>
    <QueryError message={detail.error} retry={detail.retry} />
    {detail.loading && slowFetch && <InlineSpinner label="正在读取项目简介…" />}
    {resolvedDesc && <p className="dl-desc">{resolvedDesc}</p>}
    <div className="dl-ext-actions">
      {hasMcmod && mcmodUrl && <button type="button" className="btn dl-ext-btn"
        onClick={() => void openExternalUrl(mcmodUrl).catch((failure) => pushToast({ tone: "error", message: "打开百科失败", error: toDmcError(failure) }))}>
        <svg className="dl-ext-ico" viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.6" aria-hidden="true">
          <path d="M2.5 3h4.5a1.5 1.5 0 0 1 1 1.4V13a1.5 1.5 0 0 0-1-.4H2.5V3ZM13.5 3H9a1.5 1.5 0 0 0-1 1.4V13a1.5 1.5 0 0 1 1-.4h4.5V3Z" />
        </svg>
        <span>查看百科</span>
      </button>}
      <button type="button" className="btn dl-ext-btn"
        onClick={() => void openExternalUrl(modrinthUrl).catch((failure) => pushToast({ tone: "error", message: "打开 Modrinth 失败", error: toDmcError(failure) }))}>
        <FormatTile kind="modrinth" size={15} />
        <span>Modrinth</span>
      </button>
    </div>
    <div className="dl-spec-grid">
      <div className="dl-spec-cell"><span>支持加载器</span><b>{release ? (release.loaders.join(" / ") || "通用") : "—"}</b></div>
      <div className="dl-spec-cell"><span>适配游戏</span><b>{release ? (release.game_versions.slice(0, 3).join(" / ") || "—") : "—"}</b></div>
      <div className="dl-spec-cell"><span>发布日期</span><b>{release ? release.date_published.slice(0, 10) : "—"}</b></div>
      <div className="dl-spec-cell"><span>文件大小</span><b>{release ? formatFileSize(release.files) : "—"}</b></div>
    </div>
    <p className="dl-kicker">选择发布版本（点击即选）</p>
    <QueryError message={releases.error} retry={releases.retry} />
    {releases.loading && slowFetch && <InlineSpinner label="正在获取发布构件…" />}
    {releases.data && releaseList.length === 0 && <p className="blank">当前版本暂无匹配构件。</p>}
    {releaseList.length > 0 && <div className="dl-release-scroll scroll"><div className="dl-rel-list">{releaseList.map((v) => {
      const fits = category === "modpack" || Boolean(target && v.game_versions.includes(target.game.mc_version));
      return <button key={v.id} disabled={busy} className={`dl-rel-item ${release?.id === v.id ? "sel" : ""}`}
        aria-pressed={release?.id === v.id} onClick={() => setChosenId(v.id)}>
        <div><b>{v.version_number}</b><small>适配 {v.game_versions.slice(0, 2).join(" / ")} · {v.date_published.slice(0, 10)}</small></div>
        <div className="dl-row-meta"><span className="micro">{formatFileSize(v.files)}</span>{fits && <span className="compat-tag ok">适配</span>}</div>
      </button>;
    })}</div></div>}
    <div className="dl-step-item">
      <span className="dl-step-num">→</span>
      <div>
        <b>{category === "modpack" ? "将创建全新独立版本" : category === "datapack" ? "世界数据包（ZIP）"
          : target ? `安装到 ${target.name}` : "尚未选择目标版本"}</b>
        <small>{category === "modpack" ? "会新建独立目录，不影响现有版本"
          : category === "datapack" ? "下载后放入对应存档的 datapacks 目录生效"
            : target ? `${target.game.mc_version} / ${target.game.loader.toUpperCase()}` : "请先在顶部下拉框选择目标版本"}</small>
      </div>
    </div>
    <div className="tail">
      {resolvedType && !mod ? <button type="button" className="btn wide"
        onClick={() => void openExternalUrl(`${modrinthUrl}/${release ? `version/${encodeURIComponent(release.id)}` : "versions"}`)}>打开发布页下载 ↗</button>
        : installed && installed === release?.id ? <div className="dl-done-bar">
          <button type="button" className="cta" disabled>✓ 已安装</button>
          <button type="button" className="btn" onClick={() => navigate("versions")}>查看已装模组</button>
        </div> : <div className="dl-tail-actions">
          <button className="cta wide" disabled={disabled} onClick={() => void install()}>
            {busy ? (cancelling ? "正在取消…" : "正在安装…") : !target ? "请先创建目标版本" : "安装到目标版本"}
          </button>
          {busy && <button type="button" className="btn danger dl-cancel-btn" disabled={cancelling} onClick={cancel}>取消</button>}
        </div>}
    </div>
  </aside>;
}
