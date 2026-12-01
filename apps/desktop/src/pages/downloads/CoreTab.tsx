//! 游戏核心选择、Java 匹配与按原版本恢复安装的入口。
import { memo, useCallback, useDeferredValue, useEffect, useMemo, useState } from "react";
import { dmcCall, toDmcError } from "@/api/dmc";
import type { InstanceRecord, LoaderKind } from "@/api/types";
import { prewarmLoadersForGame } from "@/state/prewarm";
import { useAppActions, useAppSelector, useLiveTasks } from "@/state/store";
import { SwSelect } from "@/components/SwSelect";
import { launchGame } from "@/pages/versions/runHistory";
import {
  classifyCore, CORE_FILTERS, CORE_NOTES, expectedJavaMajor, LOADER_LIST,
  type CompanionOption, type CoreFilter,
} from "./dlMeta";
import { InlineSpinner, LoadingState, QueryError, TaskStrip } from "./DownloadParts";
import { cancelCoreInstall, startCoreInstall, useCoreInstallState } from "./installTracker";
import { BlockTile, CompanionTile, LoaderTile, type CompanionSlug } from "./Tiles";
import { javaDescription } from "./installPlan";
import { InstallPlanStatus } from "./InstallPlanStatus";
import { useInstallJavaMatch } from "./useInstallJavaMatch";
import { useDelayedLoading } from "@/utils/useDelayedLoading";
import { useDownloadQuery } from "./query";

import { CoreManifestRow, type ManifestEntry as Entry } from "./CoreManifestRow";

interface Manifest { latest: { release: string; snapshot: string }; versions: Entry[] }
interface LoaderVersion { version: string; mc_version: string; stable: boolean }
const EMPTY_ENTRIES: readonly Entry[] = [];

const CoreInstallTasks = memo(function CoreInstallTasks({ activeInstanceId }: { activeInstanceId?: string }) {
  const { tasks } = useLiveTasks();
  const activeTasks = [...tasks.values()].filter((task) => task.label === "mc.install_instance"
    && (!activeInstanceId || !task.instance_id || task.instance_id === activeInstanceId));
  return <>{activeTasks.map((task) => <TaskStrip key={task.task_id} task={task} />)}</>;
});

function CoreTab() {
  const runtimes = useAppSelector((s) => s.java);
  const mirrors = useAppSelector((s) => s.config?.mirrors);
  const instances = useAppSelector((s) => s.instances);
  const { navigate, refreshAll, setSelectedInstanceId, pushToast } = useAppActions();
  const installState = useCoreInstallState();
  const previous = installState.active ?? installState.outcome;
  const [filter, setFilter] = useState<CoreFilter>("release");
  const [search, setSearch] = useState(previous?.mcVersion ?? "");
  const [chosenGame, setGame] = useState(previous?.mcVersion ?? "");
  const [clearedByFilter, setClearedByFilter] = useState(false);
  const [loader, setLoader] = useState<LoaderKind>(previous?.loader ?? "fabric");
  const [chosenLoaderVersion, setLoaderVersion] = useState(previous?.loaderVersion ?? "");
  const [disabledCompanions, setDisabledCompanions] = useState<Set<CompanionSlug>>(() => new Set());
  const [name, setName] = useState(previous?.versionName ?? "");
  const [launching, setLaunching] = useState(false);

  const manifest = useDownloadQuery<Manifest>("mc.list_versions", { include_snapshots: true }, 0, true, true);
  const entries = manifest.data?.versions ?? EMPTY_ENTRIES;
  const latestRelease = manifest.data?.latest.release;
  const latestSnapshot = manifest.data?.latest.snapshot;

  const deferredSearch = useDeferredValue(search);
  const query = deferredSearch.trim().toLowerCase();
  const { counts, indexed } = useMemo(() => {
    const counts: Record<CoreFilter, number> = { release: 0, snapshot: 0, old: 0, april: 0 };
    const indexed = entries.map((entry) => {
      const kind = classifyCore(entry.id, entry.type);
      counts[kind]++;
      return { entry, kind, searchText: `${entry.id} ${CORE_NOTES[entry.id] ?? ""}`.toLowerCase() };
    });
    return { counts, indexed };
  }, [entries]);
  const { listed, listedIds } = useMemo(() => {
    const filtered = indexed.filter((item) => query ? item.searchText.includes(query) : item.kind === filter);
    return { listed: filtered, listedIds: new Set(filtered.map(({ entry }) => entry.id)) };
  }, [indexed, query, filter]);
  const initialDefault = !clearedByFilter && !query && filter === "release"
    ? ((latestRelease && listedIds.has(latestRelease) ? latestRelease : listed[0]?.entry.id) ?? "")
    : "";
  const restoringGame = !manifest.data && previous?.mcVersion === chosenGame && query === chosenGame.toLowerCase();
  const game = chosenGame && (listedIds.has(chosenGame) || restoringGame) ? chosenGame : initialDefault;
  const activeEntry = useMemo(() => entries.find((entry) => entry.id === game), [entries, game]);
  const activeKind: CoreFilter = activeEntry ? classifyCore(activeEntry.id, activeEntry.type) : filter;
  const activeKindLabel = CORE_FILTERS.find((item) => item.id === activeKind)?.label ?? "正式版";

  const loaderMeta = LOADER_LIST.find((item) => item.id === loader) ?? LOADER_LIST[4];
  const loaderList = useDownloadQuery<LoaderVersion[]>("mc.list_loader_versions",
    game && loader !== "vanilla" ? { mc_version: game, loader } : null, 0, false, true);
  const slowManifest = useDelayedLoading(manifest.loading);
  const slowLoader = useDelayedLoading(loaderList.loading, `${game}:${loader}`);

  useEffect(() => {
    const hasAnyMirror = Boolean((mirrors?.bmclapi.enabled ?? true) || (mirrors?.mojang.enabled ?? true));
    if (game && hasAnyMirror) prewarmLoadersForGame(game);
  }, [game, mirrors]);
  const loaderVersions = loaderList.data ?? [];
  const loaderVersion = loader === "vanilla" ? "" :
    (loaderVersions.find((v) => v.version === chosenLoaderVersion) ??
      loaderVersions.find((v) => v.stable) ?? loaderVersions[0])?.version ?? "";
  const suggestedName = game ? (loader === "vanilla" ? `${game}-原版` : `${game}-${loaderMeta.label}`) : "";
  const versionName = name.trim() || suggestedName;

  const busy = installState.active !== null;
  const cancelling = installState.active?.cancelling ?? false;
  const existing = instances.find((item) => item.name === versionName);
  const saved = existing && installState.outcomes.get(existing.id);
  const outcome = saved?.mcVersion === game && saved.loader === loader ? saved : undefined;
  const duplicateName = Boolean(existing && !saved);
  const java = useInstallJavaMatch(game, runtimes, busy, outcome?.instanceId);
  const ready = Boolean(game && (loader === "vanilla" || loaderVersion));
  const bmcl = mirrors?.bmclapi.enabled ?? true;
  const mojang = mirrors?.mojang.enabled ?? true;
  const paused = !bmcl && !mojang;
  const nextSeq = instances.length + 1;

  /* [POLISH:P1-10] 补齐规格要求的 3 张快速推荐卡（最新正式 / 整合包常驻 / 最新快照） */
  const quickRecs = useMemo(() => {
    const out: { entry: Entry; badge: string; sub: string; kind: CoreFilter }[] = [];
    const pushIf = (id: string | undefined, badge: string, sub: string) => {
      if (!id || out.some((item) => item.entry.id === id)) return;
      const found = entries.find((item) => item.id === id);
      if (found) out.push({ entry: found, badge, sub, kind: classifyCore(found.id, found.type) });
    };
    pushIf(latestRelease, "最新正式", "最新特性与稳定体验");
    pushIf(entries.some((e) => e.id === "1.20.1") ? "1.20.1" : "1.21.1", "模组常驻", "大型整合包生态首选");
    pushIf(latestSnapshot, "抢先快照", "前瞻实验版本尝鲜");
    return out;
  }, [entries, latestRelease, latestSnapshot]);

  function chooseRec(entry: Entry, kind: CoreFilter) {
    setSearch("");
    setFilter(kind);
    chooseGame(entry);
  }

  const chooseGame = useCallback((item: Entry) => {
    setClearedByFilter(false);
    setGame(item.id);
    setLoaderVersion("");
  }, []);

  // Keep the manifest rows while editing the installation form.
  const rows = useMemo(() => listed.map(({ entry, kind }) => (
    <CoreManifestRow key={entry.id} entry={entry} kind={kind} selected={entry.id === game}
      latest={entry.id === latestRelease || entry.id === latestSnapshot} busy={busy} paused={paused} choose={chooseGame} />
  )), [listed, latestRelease, latestSnapshot, busy, game, chooseGame, paused]);

  function switchFilter(nextFilter: CoreFilter) {
    const staysInCategory = Boolean(
      game && entries.some((entry) => entry.id === game && classifyCore(entry.id, entry.type) === nextFilter),
    );
    setSearch("");
    setFilter(nextFilter);
    if (!staysInCategory) {
      setGame("");
      setClearedByFilter(true);
      setLoaderVersion("");
    }
  }

  function pickLoader(next: LoaderKind) {
    setLoader((prev) => prev === next && next !== "vanilla" ? "vanilla" : next);
    setLoaderVersion("");
  }

  function toggleCompanion(item: CompanionOption, enabled: boolean) {
    setDisabledCompanions((prev) => {
      const next = new Set(prev);
      if (enabled) {
        next.delete(item.slug);
        if (item.requires) next.delete(item.requires);
      } else {
        next.add(item.slug);
        for (const dep of loaderMeta.companions) {
          if (dep.requires === item.slug) next.add(dep.slug);
        }
      }
      return next;
    });
  }

  async function runInstall() {
    if (busy || !ready || paused || existing) return;
    await startCoreInstall({
      versionName, mcVersion: game, loader, loaderVersion, refreshAll,
      companions: loaderMeta.companions.filter((item) => !disabledCompanions.has(item.slug)),
      onToast: (tone, message) => pushToast({ tone, message }),
    });
  }

  async function quickLaunch(instanceId: string) {
    if (launching) return;
    setLaunching(true);
    try {
      setSelectedInstanceId(instanceId);
      const instance = instances.find(({ id }) => id === instanceId)
        ?? await dmcCall<InstanceRecord>("instance.get", { instance_id: instanceId });
      await launchGame(instance);
      navigate("home");
    } catch (failure) {
      pushToast({ tone: "error", message: "启动游戏失败", error: toDmcError(failure) });
    } finally {
      setLaunching(false);
    }
  }

  return <div className="split core-layout">
    <section className="d-index" aria-label="游戏版本索引">
      {/* [POLISH:P1-10] 渲染顶部 3 张快速推荐卡，为左栏建立视觉锚点 */}
      {!query && quickRecs.length > 0 && <div className="recs" aria-label="快速推荐版本">
        {quickRecs.map(({ entry, badge, sub, kind }) => (
          <button key={entry.id} type="button" disabled={busy}
            className={`rec${entry.id === game ? " sel" : ""}`}
            aria-pressed={entry.id === game}
            onMouseEnter={() => { if (!paused) prewarmLoadersForGame(entry.id); }}
            onFocus={() => { if (!paused) prewarmLoadersForGame(entry.id); }}
            onClick={() => chooseRec(entry, kind)}>
            <BlockTile type={kind} size={30} />
            <span><strong>{entry.id}</strong><small>{sub}</small></span>
            <span className="rec-badge">{badge}</span>
          </button>
        ))}
      </div>}
      <div className="core-bar">
        <nav className="tabs" aria-label="版本类型">{CORE_FILTERS.map((item) =>
          <button key={item.id} className={`tab ${!query && filter === item.id ? "sel" : ""}`}
            disabled={busy} aria-pressed={!query && filter === item.id} onClick={() => switchFilter(item.id)}>
            <BlockTile type={item.id} size={16} />
            <span>{item.label}</span>
            {counts[item.id] > 0 && <span className="tab-num">{counts[item.id]}</span>}
          </button>)}</nav>
        <div className="core-tools">
          <div className="core-search-wrap">
            <input type="search" aria-label="快速筛选版本号" placeholder="搜版本号，如 1.20 / 25w"
              value={search} disabled={busy} onChange={(event) => setSearch(event.target.value)} />
            {search && <button type="button" className="dl-search-clear" disabled={busy} aria-label="清空搜索"
              onClick={() => setSearch("")}>×</button>}
          </div>
          <button type="button" className="btn core-refresh" disabled={manifest.loading}
            onClick={manifest.retry} title="重新拉取游戏版本清单">刷新</button>
        </div>
      </div>
      <div className="scroll core-list">
        <QueryError message={manifest.error} retry={manifest.retry} />
        {slowManifest && <LoadingState title="正在获取版本列表…" detail="正在读取游戏版本清单" />}
        {manifest.data && !listed.length && <p className="blank">
          {query ? `没有匹配「${deferredSearch.trim()}」的游戏版本，请清空搜索词重试。` : `此分类（${activeKindLabel}）暂无可用版本。`}
        </p>}
        {rows}
      </div>
    </section>
    <aside className="d-detail core-detail" aria-label="核心安装单">
      <div className="dl-detail-body scroll">
        <div className="dl-head-card">
          <BlockTile type={activeKind} size={36} />
          <div>
            <h2>{game ? `Minecraft ${game}` : slowManifest ? "等待版本清单…" : "选择游戏版本"}</h2>
            {slowManifest && !game
              ? <InlineSpinner label="加载完成后自动选中最新正式版" />
              : game
                ? <span className="micro">{activeKindLabel} · {outcome ? outcome.versionName : busy ? "安装中" : `将创建 · 第 ${nextSeq} 个版本`}</span>
                : <span className="micro">{activeKindLabel} · 请从左侧列表选择目标版本</span>}
          </div>
        </div>
        <div className="dl-field">
          <div className="bar">
            <label htmlFor="dl-core-name">版本名称（可自定义）</label>
            {duplicateName && <span className="dl-warn-note">已有同名版本，请修改名称</span>}
          </div>
          <input id="dl-core-name" value={name} disabled={busy} placeholder={suggestedName || "自定义版本名称"}
            onChange={(e) => setName(e.target.value)} />
        </div>
        <p className="dl-kicker">选择模组加载器</p>
        <div className="loader-grid">{LOADER_LIST.map((item) => <button disabled={busy} key={item.id}
          className={`loader-card ${loader === item.id ? "sel" : ""} ${item.id === "vanilla" ? "full" : ""}`}
          aria-pressed={loader === item.id} onClick={() => pickLoader(item.id)}>
          <LoaderTile loader={item.id} size={22} />
          <div><b>{item.label}</b><small>{item.desc}</small></div>
          {loader === item.id && <i className="sel-dot" aria-hidden="true" />}
        </button>)}</div>
        {loader !== "vanilla" && <div className="dl-field">
          <div className="bar">
            <label>{loaderMeta.label} 版本</label>
            {!game ? <span className="micro">请先选择游戏版本</span>
              : slowLoader ? <InlineSpinner label="获取中…" />
              : loaderList.error ? <span className="dl-warn-note dl-err-note">加载失败 · <button type="button" className="dl-inline-retry" onClick={loaderList.retry}>重试</button></span>
              : loaderList.data?.length === 0 ? <span className="dl-warn-note">此版本暂无可用的 {loaderMeta.label} 构建</span>
              : loaderVersions.length > 0 && <span className="micro">{loaderVersions.length} 个可用</span>}
          </div>
          <SwSelect label={`${loaderMeta.label} 版本`}
            placeholder={!game ? "请先选择游戏版本" : slowLoader ? "正在获取版本…" : loaderList.data?.length === 0 ? "暂无可用构建" : "—"}
            value={outcome?.loaderVersion ?? loaderVersion} disabled={!game || !!outcome || busy || loaderList.loading || loaderVersions.length === 0}
            options={outcome ? [{ value: outcome.loaderVersion, label: outcome.loaderVersion }] : loaderVersions.map((v) => ({ value: v.version, label: v.version + (v.stable ? " · 推荐" : "") }))}
            onChange={setLoaderVersion} />
        </div>}
        <p className="dl-kicker">推荐顺带安装</p>
        {loaderMeta.companions.length > 0 ? <div className={`dl-extras cols-${loaderMeta.companions.length}`}>
          {loaderMeta.companions.map((item) => {
            const checked = outcome ? outcome.companions.some((entry) => entry.slug === item.slug) : !disabledCompanions.has(item.slug);
            return <label key={item.slug} className={`dl-check-row${checked ? " sel" : ""}`}>
              <input type="checkbox" checked={checked} disabled={busy || !!outcome}
                onChange={(e) => toggleCompanion(item, e.target.checked)} />
              <CompanionTile slug={item.slug} size={22} />
              <span><b>{item.name}</b><small>{item.desc}</small></span>
            </label>;
          })}
        </div> : <div className="dl-check-row muted">纯原版无需预装额外模组</div>}
        <div className="dl-spec-grid">
          <div className="dl-spec-cell"><span>Java 运行时</span><b>{!game ? "待选择版本" : java.match ? javaDescription(java.match)
            : `预计 Java ${expectedJavaMajor(game)} · ${java.error ? "检测失败" : "待核对"}`}</b>
            {java.error && <button type="button" className="dl-inline-retry" title={java.error} onClick={java.retry}>重新检测</button>}</div>
          <div className="dl-spec-cell"><span>目录存放</span><b>独立版本目录</b></div>
          <div className="dl-spec-cell"><span>下载通道</span><b>{bmcl ? "BMCLAPI 镜像" : mojang ? "Mojang 官方" : "已暂停"}</b></div>
          <div className="dl-spec-cell"><span>预计体积</span><b>{loader === "vanilla" ? "约 290 MB" : "约 340 MB"}</b></div>
        </div>
      </div>
      <div className="tail">
        <CoreInstallTasks activeInstanceId={installState.active?.instanceId} />
        {!busy && saved && !outcome ? <button className="btn" onClick={() => {
          setSearch(saved.mcVersion); setGame(saved.mcVersion); setLoader(saved.loader); setLoaderVersion(saved.loaderVersion);
        }}>返回「{saved.versionName}」安装单 · {saved.mcVersion} / {saved.loader}</button>
        : outcome && !busy ? <InstallPlanStatus outcome={outcome} paused={paused} checking={java.loading}
          checkJava={java.retry} launching={launching} launch={quickLaunch} /> : <div className="dl-tail-actions">
          <button className={paused ? "btn-blocked" : "cta wide"} disabled={!ready || busy || paused || duplicateName}
            onClick={() => void runInstall()}>
            {paused ? "下载源已暂停 · 不可安装"
              : busy ? (cancelling ? "正在取消安装…" : `正在安装「${installState.active?.versionName ?? versionName}」…`)
                : !game ? "请先选择游戏版本"
                  : duplicateName ? "已有同名版本，请修改名称" : `开始安装 ${game}`}
          </button>
          {busy && <button type="button" className="btn danger dl-cancel-btn" disabled={cancelling}
            onClick={() => void cancelCoreInstall()}>{cancelling ? "取消中…" : "取消安装"}</button>}
        </div>}
      </div>
    </aside>
  </div>;
}

export default memo(CoreTab);
