//! 展示市场项目详情、兼容发布文件与安装操作。
import { memo, useEffect, useMemo, useRef, useState } from "react";
import { cancelDmcCall, dmcCall, openExternalUrl, toDmcError } from "@/api/dmc";
import type { InstanceRecord, MarketInstallReceipt } from "@/api/types";
import { syncAfterInstanceMutation } from "@/state/dataCache";
import { useAppActions } from "@/state/store";
import {
  formatFileSize, projectPage, releasePage, releaseQuery, MANUAL_IMPORT_HINTS, type Detail, type Release,
} from "./projectRelease";
import { ICON_TONES, SOURCE_LABELS, resolveHitSource, type ProjectChoice } from "./marketProjects";
import { installOutcome } from "./installOutcome";
import { safeMarketDownloadUrl } from "@/api/marketDownloadUrl";
import { formatDownloads, InlineSpinner, ProjectIcon, QueryError } from "./DownloadParts";
import { FormatTile, SourceBadge } from "./Tiles";
import type { Category } from "./navigation";
import { useDelayedLoading } from "@/utils/useDelayedLoading";
import { useDownloadQuery } from "./query";

interface Props {
  target?: InstanceRecord;
  category: Category;
  choice: ProjectChoice;
  filterGame?: string;
  filterLoader?: string;
  onClose: () => void;
}

function ProjectDrawer({ target, category, choice, filterGame, filterLoader, onClose }: Props) {
  const { navigate, refreshAll, pushToast, setSelectedInstanceId } = useAppActions();
  const [chosenId, setChosenId] = useState("");
  const installTargetId = category === "modpack" ? undefined : target?.id;
  const [installedOn, setInstalledOn] = useState<{ releaseId: string; projectId: string; targetId?: string }>();
  // 进行中的请求属于发起安装时的目标版本；切换版本后不能沿用旧目标的完成标记。
  const installed = installedOn?.projectId === choice.id && installedOn.targetId === installTargetId
    ? installedOn.releaseId : undefined;
  const [busy, setBusy] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const aliveRef = useRef(true);
  const lock = useRef(false);
  const callIdRef = useRef<string | null>(null);
  const drawerRef = useRef<HTMLElement>(null);

  useEffect(() => {
    aliveRef.current = true;
    return () => { aliveRef.current = false; };
  }, []);

  useEffect(() => {
    setChosenId("");
    setInstalledOn(undefined);
  }, [choice.id, installTargetId, filterGame]);

  useEffect(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented) return;
      if (drawerRef.current?.closest("[inert]")) return;
      if (document.querySelector(".sw-select.open, .ctx-menu, #l3-modal, #shot-modal, .wizard-panel")) return;
      const active = document.activeElement;
      const insideDrawer = Boolean(active && drawerRef.current?.contains(active));
      if (!insideDrawer && active instanceof HTMLElement && ["INPUT", "TEXTAREA", "SELECT"].includes(active.tagName)) {
        return;
      }
      event.preventDefault();
      event.stopPropagation();
      onClose();
    };
    document.addEventListener("keydown", handleKeyDown);
    return () => document.removeEventListener("keydown", handleKeyDown);
  }, [onClose]);

  const sourceParam = resolveHitSource({ project_id: choice.id, source: choice.source });
  const isBbsmc = sourceParam === "bbsmc";
  const isCurseForge = sourceParam === "curseforge";
  const sourceDisplay = SOURCE_LABELS[sourceParam];
  const hasInlineDetail = Boolean(choice.slug && choice.projectType && choice.description !== undefined);
  const detailParams = useMemo(() => {
    if (hasInlineDetail) return null;
    const p: Record<string, unknown> = { id_or_slug: choice.id };
    if (sourceParam !== "modrinth") p.source = sourceParam;
    return p;
  }, [hasInlineDetail, choice.id, sourceParam]);

  const targetGame = target?.game.mc_version;
  const targetLoader = target?.game.loader;
  const versionParams = useMemo(() => releaseQuery(choice.id, sourceParam, {
    category, targetGame, targetLoader, filterGame, filterLoader,
  }), [choice.id, sourceParam, category, targetGame, targetLoader, filterGame, filterLoader]);

  const detail = useDownloadQuery<Detail>("content.get_project", detailParams, 0, false);
  const releases = useDownloadQuery<Release[]>("content.list_versions", versionParams, 0, false);
  const slowFetch = useDelayedLoading(detail.loading || releases.loading, choice.id);

  const releaseList = useMemo(() => {
    const list = releases.data ?? [];
    if (category !== "datapack") return list;
    const datapacks = list.filter((item) => item.loaders.includes("datapack"));
    return datapacks.length ? datapacks : list;
  }, [releases.data, category]);
  const release = releaseList.find((v) => v.id === chosenId) ?? releaseList[0];
  const resolvedTitle = detail.data?.display_title ?? choice.title;
  const resolvedDesc = detail.data?.description ?? choice.description ?? "";
  const mcmodUrl = detail.data?.mcmod_url ?? choice.mcmodUrl ?? null;
  const hasMcmod = Boolean(mcmodUrl?.startsWith("https://www.mcmod.cn/"));
  const slug = detail.data?.slug ?? choice.slug ?? choice.id;
  const fallbackExternalUrl = projectPage(choice, slug, category);
  const externalUrl = detail.data?.website_url ?? choice.websiteUrl ?? fallbackExternalUrl;
  const releasePageUrl = safeMarketDownloadUrl(release?.website_url)
    ?? releasePage(sourceParam, safeMarketDownloadUrl(externalUrl) ?? fallbackExternalUrl, release?.id);
  const iconTone = ICON_TONES[category];

  const thirdPartyBlocked = release?.third_party_download_allowed === false;
  const isModpack = category === "modpack";
  const isMod = category === "mod";
  const compatible = isModpack
    ? Boolean(release)
    : isMod
      ? Boolean(target && release?.game_versions.includes(target.game.mc_version)
        && (release.loaders.includes(target.game.loader) || (isCurseForge && release.loaders.length === 0)))
      : Boolean(target && release);
  const disabled = !release || thirdPartyBlocked || !compatible || busy || installed === release.id;

  async function install() {
    if (disabled || !release || lock.current) return;
    if (!isModpack && !target) return;
    lock.current = true;
    setBusy(true);
    setCancelling(false);
    const callId = `content_install_${crypto.randomUUID()}`;
    callIdRef.current = callId;
    try {
      const selection = {
        source: sourceParam,
        project_id_or_slug: choice.id,
        version_id: release.id,
      };
      const report = isMod && target
        ? await dmcCall<MarketInstallReceipt>("mod.install", { ...selection, instance_id: target.id }, undefined, callId)
        : await dmcCall<MarketInstallReceipt>("content.install", {
          ...selection,
          content_kind: category,
          ...(isModpack ? { name: resolvedTitle, install_core: true } : { instance_id: target?.id }),
        }, undefined, callId);
      const outcome = installOutcome(report, releasePageUrl);
      if (outcome.kind === "manual") {
        pushToast({ tone: "info", message: `作者或平台限制第三方直链下载。${MANUAL_IMPORT_HINTS[category]}` });
        if (outcome.downloadUrl) await openDownloadPage(outcome.downloadUrl);
        return;
      }

      if (aliveRef.current) setInstalledOn({ releaseId: release.id, projectId: choice.id, targetId: installTargetId });
      if (isModpack && report.instance_id) setSelectedInstanceId(report.instance_id);
      const success = isModpack
        ? `已下载并创建独立版本「${report.name ?? resolvedTitle}」`
        : `已将 ${resolvedTitle} 安装到「${target?.name}」`;
      pushToast({
        tone: "success",
        message: outcome.kind === "partial"
          ? `${success}，仍需手动补齐 ${outcome.skipped} 个 CurseForge 文件。`
          : success,
      });
      if (target && !isModpack) {
        syncAfterInstanceMutation(target.id, {
          mods: isMod,
          packs: category === "shader" || category === "resourcepack",
          snapshots: isMod,
        });
      }
      await refreshAll();
    } catch (failure) {
      const error = toDmcError(failure);
      if (error.code === "CANCELLED") pushToast({ tone: "info", message: `已取消安装 ${resolvedTitle}` });
      else pushToast({ tone: "error", message: "安装失败", error });
    } finally {
      callIdRef.current = null;
      lock.current = false;
      if (aliveRef.current) {
        setCancelling(false);
        setBusy(false);
      }
    }
  }

  function openProjectLink(url: string, label: string) {
    void openExternalUrl(url).catch((failure) => {
      pushToast({ tone: "error", message: `打开${label}失败`, error: toDmcError(failure) });
    });
  }

  async function openDownloadPage(url: string) {
    // 网盘页由市场的 HTTPS 下载命令处理，打开失败不会把已经收到的手动回执误报为安装失败。
    try {
      await dmcCall("system.open_url", { url });
    } catch (failure) {
      pushToast({ tone: "error", message: "打开下载页面失败", error: toDmcError(failure) });
    }
  }

  function cancel() {
    if (!callIdRef.current || cancelling) return;
    setCancelling(true);
    void cancelDmcCall(callIdRef.current).catch(() => false);
  }

  return <aside ref={drawerRef} className="d-detail" aria-label="项目详情">
    <div className="dl-head-card">
      <ProjectIcon url={choice.icon} title={resolvedTitle} tone={iconTone} large />
      <div className="dl-head-copy">
        <span className="dl-row-meta micro">
          <SourceBadge source={sourceDisplay} />
          {choice.downloads !== undefined && <span>{"\u2009·\u2009"}{formatDownloads(choice.downloads)}</span>}
        </span>
        <h2>{resolvedTitle}</h2>
      </div>
      <button type="button" className="close" aria-label="关闭项目详情" onClick={onClose}>×</button>
    </div>
    <QueryError message={detail.error} retry={detail.retry} />
    {detail.loading && slowFetch && <InlineSpinner label="正在读取项目简介…" />}
    {resolvedDesc && <p className="dl-desc">{resolvedDesc}</p>}
    <div className="dl-ext-actions">
      {hasMcmod && mcmodUrl && <button type="button" className="btn dl-ext-btn"
        onClick={() => openProjectLink(mcmodUrl, "百科")}>
        <svg className="dl-ext-ico" viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.6" aria-hidden="true">
          <path d="M2.5 3h4.5a1.5 1.5 0 0 1 1 1.4V13a1.5 1.5 0 0 0-1-.4H2.5V3ZM13.5 3H9a1.5 1.5 0 0 0-1 1.4V13a1.5 1.5 0 0 1 1-.4h4.5V3Z" />
        </svg>
        <span>查看百科</span>
      </button>}
      <button type="button" className="btn dl-ext-btn"
        onClick={() => openProjectLink(externalUrl, "项目主页")}>
        <FormatTile kind={sourceParam} size={15} />
        <span>{sourceDisplay}</span>
      </button>
    </div>
    <div className="dl-spec-grid">
      <div className="dl-spec-cell">
        <span>支持加载器</span>
        <b className="dl-spec-list">{release ? (release.loaders.length > 0 ? release.loaders.map((loader) => (
          <i key={loader} className="dl-spec-tok">{loader}</i>
        )) : <i className="dl-spec-tok">通用</i>) : "—"}</b>
      </div>
      <div className="dl-spec-cell">
        <span>适配游戏</span>
        <b className="dl-spec-list">{release ? (release.game_versions.length > 0 ? release.game_versions.slice(0, 3).map((ver) => (
          <i key={ver} className="dl-spec-tok">{ver}</i>
        )) : "—") : "—"}</b>
      </div>
      <div className="dl-spec-cell"><span>发布日期</span><b>{release ? release.date_published.slice(0, 10) : "—"}</b></div>
      <div className="dl-spec-cell"><span>文件大小</span><b>{release ? formatFileSize(release.files) : "—"}</b></div>
    </div>
    <p className="dl-kicker">选择发布版本（点击即选）</p>
    <QueryError message={releases.error} retry={releases.retry} />
    {releases.loading && slowFetch && <InlineSpinner label="正在获取发布构件…" />}
    {releases.data && releaseList.length === 0 && <p className="blank">当前版本暂无匹配构件。</p>}
    {releaseList.length > 0 && <div className="dl-release-scroll scroll"><div className="dl-rel-list">{releaseList.map((v) => {
      const fits = isModpack || Boolean(target && v.game_versions.includes(target.game.mc_version));
      const restricted = v.third_party_download_allowed === false;
      return <button key={v.id} disabled={busy} className={`dl-rel-item ${release?.id === v.id ? "sel" : ""}`}
        aria-pressed={release?.id === v.id} onClick={() => setChosenId(v.id)}>
        <div>
          <b>{v.version_number}</b>
          <small>适配 {v.game_versions.slice(0, 2).join(" / ") || "通用"} · {v.date_published.slice(0, 10)}</small>
        </div>
        <div className="dl-row-meta">
          <span className="micro">{formatFileSize(v.files)}</span>
          {restricted ? <span className="dl-rel-warn">需网页下载</span> : fits && <span className="compat-tag ok">适配</span>}
        </div>
      </button>;
    })}</div></div>}
    <div className="dl-step-item">
      <span className="dl-step-num">{thirdPartyBlocked ? "!" : "→"}</span>
      <div>
        <b>{thirdPartyBlocked ? (isBbsmc ? "作者将该版本托管在网盘或外部下载页" : "作者已关闭 CurseForge 第三方直链下载")
          : isModpack ? "将下载并创建全新独立版本"
            : target ? `安装到 ${target.name}` : "尚未选择目标版本"}</b>
        <small>{thirdPartyBlocked ? MANUAL_IMPORT_HINTS[category]
          : isModpack ? "自动解包配置、拉取整合包模组并补齐游戏核心与加载器"
            : category === "datapack" ? "将写入目标版本 datapacks/ 目录"
              : target ? `${target.game.mc_version} / ${target.game.loader.toUpperCase()}` : "请先在顶部下拉框选择目标版本"}</small>
      </div>
    </div>
    <div className="tail">
      {thirdPartyBlocked ? <button type="button" className="btn wide"
        onClick={() => void openDownloadPage(releasePageUrl)}>
        {isBbsmc ? "前往网盘 / 下载页 ↗" : "前往 CurseForge 网页下载 ↗"}
      </button>
        : installed && installed === release?.id ? <div className="dl-done-bar">
          <button type="button" className="cta" disabled>✓ 已安装</button>
          <button type="button" className="btn" onClick={() => navigate("versions")}>前往版本查看</button>
        </div> : <div className="dl-tail-actions">
          <button className="cta wide" disabled={disabled} onClick={() => void install()}>
            {busy ? (cancelling ? "正在取消…" : "正在安装…")
              : isModpack ? "下载并新建版本"
                : !target ? "请先创建目标版本" : "安装到目标版本"}
          </button>
          {busy && <button type="button" className="btn danger dl-cancel-btn" disabled={cancelling} onClick={cancel}>取消</button>}
        </div>}
    </div>
  </aside>;
}

export default memo(ProjectDrawer);
