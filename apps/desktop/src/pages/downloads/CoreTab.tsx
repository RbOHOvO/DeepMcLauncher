/** 游戏核心安装页：还原 v26 完整安装单与 2×2 规格表，合并单入口四类图标筛选与随时取消。 */
import { useEffect, useState } from "react";
import { toDmcError } from "@/api/dmc";
import type { LoaderKind } from "@/api/types";
import { prewarmLoadersForGame } from "@/state/prewarm";
import { useAppStore } from "@/state/store";
import { SwSelect } from "@/components/SwSelect";
import { launchGame } from "@/pages/versions/runHistory";
import {
  classifyCore, CORE_FILTERS, CORE_NOTES, expectedJavaMajor, LOADER_LIST,
  type CompanionOption, type CoreFilter,
} from "./dlMeta";
import { InlineSpinner, LoadingState, QueryError, TaskStrip } from "./DownloadParts";
import { cancelCoreInstall, clearInstallOutcome, startCoreInstall, useCoreInstallState } from "./installTracker";
import { BlockTile, CompanionTile, LoaderTile, type CompanionSlug } from "./Tiles";
import { useDownloadQuery } from "./query";

interface Entry { id: string; type: string; releaseTime: string }
interface Manifest { latest: { release: string; snapshot: string }; versions: Entry[] }
interface LoaderVersion { version: string; mc_version: string; stable: boolean }

export default function CoreTab() {
  const { state, navigate, refreshAll, setSelectedInstanceId, pushToast } = useAppStore();
  const installState = useCoreInstallState();
  const [filter, setFilter] = useState<CoreFilter>("release");
  const [search, setSearch] = useState("");
  const [chosenGame, setGame] = useState("");
  const [loader, setLoader] = useState<LoaderKind>("fabric");
  const [chosenLoaderVersion, setLoaderVersion] = useState("");
  const [disabledCompanions, setDisabledCompanions] = useState<Set<CompanionSlug>>(() => new Set());
  const [name, setName] = useState("");
  const [launching, setLaunching] = useState(false);

  const manifest = useDownloadQuery<Manifest>("mc.list_versions", { include_snapshots: true }, 0, true, true);
  const entries = manifest.data?.versions ?? [];
  const latestRelease = manifest.data?.latest.release;
  const latestSnapshot = manifest.data?.latest.snapshot;
  const game = chosenGame || latestRelease || entries[0]?.id || "";
  const activeEntry = entries.find((entry) => entry.id === game);
  const activeKind: CoreFilter = activeEntry ? classifyCore(activeEntry.id, activeEntry.type) : "release";
  const activeKindLabel = CORE_FILTERS.find((item) => item.id === activeKind)?.label ?? "正式版";

  const loaderMeta = LOADER_LIST.find((item) => item.id === loader) ?? LOADER_LIST[4];
  const loaderList = useDownloadQuery<LoaderVersion[]>("mc.list_loader_versions",
    game && loader !== "vanilla" ? { mc_version: game, loader } : null, 0, false, true);

  useEffect(() => {
    const mirrors = state.config?.mirrors;
    const hasAnyMirror = Boolean((mirrors?.bmclapi.enabled ?? true) || (mirrors?.mojang.enabled ?? true));
    if (game && hasAnyMirror) prewarmLoadersForGame(game);
  }, [game, state.config?.mirrors]);
  const loaderVersions = loaderList.data ?? [];
  const loaderVersion = loader === "vanilla" ? "" :
    (loaderVersions.find((v) => v.version === chosenLoaderVersion) ??
      loaderVersions.find((v) => v.stable) ?? loaderVersions[0])?.version ?? "";
  const suggestedName = game ? (loader === "vanilla" ? `${game}-原版` : `${game}-${loaderMeta.label}`) : "";
  const versionName = name.trim() || suggestedName;

  const query = search.trim().toLowerCase();
  const counts: Record<CoreFilter, number> = { release: 0, snapshot: 0, old: 0, april: 0 };
  for (const entry of entries) counts[classifyCore(entry.id, entry.type)]++;
  const listed = entries.filter((entry) => {
    const entryKind = classifyCore(entry.id, entry.type);
    if (!query) return entryKind === filter;
    const note = CORE_NOTES[entry.id] ?? "";
    return `${entry.id} ${note}`.toLowerCase().includes(query);
  });

  const busy = installState.active !== null;
  const cancelling = installState.active?.cancelling ?? false;
  const outcome = installState.outcome;
  const duplicateName = Boolean(
    versionName && !busy && outcome?.status !== "done" && state.instances.some((item) => item.name === versionName),
  );
  const activeTasks = [...state.tasks.values()].filter((task) => task.label === "mc.install_instance"
    || (busy && task.status === "running"));
  const ready = Boolean(game && (loader === "vanilla" || loaderVersion));
  const mirrors = state.config?.mirrors;
  const bmcl = mirrors?.bmclapi.enabled ?? true;
  const mojang = mirrors?.mojang.enabled ?? true;
  const paused = !bmcl && !mojang;
  const needJava = game ? expectedJavaMajor(game) : 21;
  const hasJava = state.java.some((item) => item.major_version >= needJava);
  const nextSeq = String(state.instances.length + 1).padStart(2, "0");

  function chooseGame(item: Entry) {
    setGame(item.id);
    setLoaderVersion("");
    clearInstallOutcome();
  }

  function pickLoader(next: LoaderKind) {
    setLoader((prev) => prev === next && next !== "vanilla" ? "vanilla" : next);
    setLoaderVersion("");
    clearInstallOutcome();
  }

  function toggleCompanion(item: CompanionOption, enabled: boolean) {
    clearInstallOutcome();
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
    if (busy || !ready || paused || duplicateName) return;
    const companionSlugs = loaderMeta.companions
      .filter((item) => !disabledCompanions.has(item.slug))
      .map((item) => item.slug);
    await startCoreInstall({
      name: versionName, mcVersion: game, loader, loaderVersion, companionSlugs,
      onCreated: (instance) => { setSelectedInstanceId(instance.id); void refreshAll(); },
      onToast: (tone, message, error) => pushToast({ tone, message, error }),
    });
  }

  async function quickLaunch(instanceId: string) {
    if (launching) return;
    setLaunching(true);
    try {
      setSelectedInstanceId(instanceId);
      await launchGame(instanceId);
      navigate("home");
    } catch (failure) {
      pushToast({ tone: "error", message: "启动游戏失败", error: toDmcError(failure) });
    } finally {
      setLaunching(false);
    }
  }

  return <div className="split core-layout">
    <section className="d-index" aria-label="游戏版本索引">
      <div className="core-bar">
        <nav className="tabs" aria-label="版本类型">{CORE_FILTERS.map((item) =>
          <button key={item.id} className={`tab ${!query && filter === item.id ? "sel" : ""}`}
            aria-pressed={!query && filter === item.id} onClick={() => { setSearch(""); setFilter(item.id); }}>
            <BlockTile type={item.id} size={16} />
            <span>{item.label}</span>
            {counts[item.id] > 0 && <span className="tab-num">{counts[item.id]}</span>}
          </button>)}</nav>
        <div className="core-tools">
          <div className="core-search-wrap">
            <input type="search" aria-label="快速筛选版本号" placeholder="搜版本号，如 1.20 / 25w"
              value={search} onChange={(event) => setSearch(event.target.value)} />
            {search && <button type="button" className="dl-search-clear" aria-label="清空搜索"
              onClick={() => setSearch("")}>×</button>}
          </div>
          <button type="button" className="btn core-refresh" disabled={manifest.loading}
            onClick={manifest.retry} title="重新拉取游戏版本清单">刷新</button>
        </div>
      </div>
      <div className="scroll core-list">
        <QueryError message={manifest.error} retry={manifest.retry} />
        {manifest.loading && <LoadingState title="正在获取版本列表…" detail="正在读取游戏版本清单" />}
        {manifest.data && !listed.length && <p className="blank">没有匹配「{search}」的游戏版本，请清空搜索词重试。</p>}
        {listed.map((entry) => {
          const entryKind = classifyCore(entry.id, entry.type);
          const isLatest = entry.id === latestRelease || entry.id === latestSnapshot;
          const note = CORE_NOTES[entry.id] ?? `${CORE_FILTERS.find((item) => item.id === entryKind)?.label ?? ""} · ${entry.releaseTime.slice(0, 10)}`;
          return <button key={entry.id} disabled={busy}
            className={`flat core-row ${entry.id === game ? "sel" : ""}`} onClick={() => chooseGame(entry)}
            aria-pressed={entry.id === game}>
            <BlockTile type={entryKind} size={28} />
            <span className="core-row-id"><b>{entry.id}</b></span>
            <span className="core-note">{note}</span>
            <span className="core-row-tags">
              {isLatest && <span className="core-badge">最新</span>}
              <span className="core-java">Java {expectedJavaMajor(entry.id)}</span>
            </span>
          </button>;
        })}
      </div>
    </section>
    <aside className="d-detail core-detail" aria-label="核心安装单">
      <div className="dl-detail-body scroll">
        <div className="dl-head-card">
          <BlockTile type={activeKind} size={36} />
          <div>
            <h2>{game ? `Minecraft ${game}` : manifest.loading ? "等待版本清单…" : "选择游戏版本"}</h2>
            {manifest.loading && !game
              ? <InlineSpinner label="加载完成后自动选中最新正式版" />
              : <span className="micro">{activeKindLabel} · 槽位 #{nextSeq}</span>}
          </div>
        </div>
        <div className="dl-field">
          <div className="bar">
            <label htmlFor="dl-core-name">版本名称（可自定义）</label>
            {duplicateName && <span className="dl-warn-note">已有同名版本，请修改名称</span>}
          </div>
          <input id="dl-core-name" value={name} disabled={busy} placeholder={suggestedName || "自定义版本名称"}
            onChange={(e) => { setName(e.target.value); clearInstallOutcome(); }} />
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
            {loaderList.loading ? <InlineSpinner label="获取中…" />
              : loaderList.error ? <span className="dl-warn-note dl-err-note">加载失败 · <button type="button" className="dl-inline-retry" onClick={loaderList.retry}>重试</button></span>
              : loaderList.data?.length === 0 ? <span className="dl-warn-note">此版本暂无可用的 {loaderMeta.label} 构建</span>
              : loaderVersions.length > 0 && <span className="micro">{loaderVersions.length} 个可用</span>}
          </div>
          <SwSelect label={`${loaderMeta.label} 版本`}
            placeholder={loaderList.loading ? "正在获取版本…" : loaderList.data?.length === 0 ? "暂无可用构建" : "—"}
            value={loaderVersion} disabled={busy || loaderList.loading || loaderVersions.length === 0}
            options={loaderVersions.map((v) => ({ value: v.version, label: v.version + (v.stable ? " · 推荐" : "") }))}
            onChange={(value) => { setLoaderVersion(value); clearInstallOutcome(); }} />
        </div>}
        <p className="dl-kicker">推荐顺带安装</p>
        {loaderMeta.companions.length > 0 ? <div className={`dl-extras cols-${loaderMeta.companions.length}`}>
          {loaderMeta.companions.map((item) => {
            const checked = !disabledCompanions.has(item.slug);
            return <label key={item.slug} className={`dl-check-row${checked ? " sel" : ""}`}>
              <input type="checkbox" checked={checked} disabled={busy}
                onChange={(e) => toggleCompanion(item, e.target.checked)} />
              <CompanionTile slug={item.slug} size={22} />
              <span><b>{item.name}</b><small>{item.desc}</small></span>
            </label>;
          })}
        </div> : <div className="dl-check-row muted">纯原版无需预装额外模组</div>}
        <div className="dl-spec-grid">
          <div className="dl-spec-cell"><span>Java 运行时</span><b>Java {needJava}{hasJava ? " · 已就绪" : " · 需安装"}</b></div>
          <div className="dl-spec-cell"><span>目录存放</span><b>独立版本目录</b></div>
          <div className="dl-spec-cell"><span>下载通道</span><b>{bmcl ? "BMCLAPI 镜像" : mojang ? "Mojang 官方" : "已暂停"}</b></div>
          <div className="dl-spec-cell"><span>预计体积</span><b>{loader === "vanilla" ? "约 290 MB" : "约 340 MB"}</b></div>
        </div>
      </div>
      <div className="tail">
        {activeTasks.map((task) => <TaskStrip key={task.task_id} task={task} />)}
        {outcome && <div className={`dl-outcome-row ${outcome.status === "done" ? "good" : outcome.status === "error" ? "bad" : ""}`} role="status">
          <span className="micro" title={outcome.message}>{outcome.message}</span>
        </div>}
        {outcome?.status === "done" && !busy ? <div className="dl-done-bar">
          <button type="button" className="cta" disabled={launching}
            onClick={() => void quickLaunch(outcome.instanceId)}>{launching ? "正在启动…" : "立即启动"}</button>
          <button type="button" className="btn"
            onClick={() => { setSelectedInstanceId(outcome.instanceId); navigate("versions"); }}>管理版本</button>
        </div> : <div className="dl-tail-actions">
          <button className={paused ? "btn-blocked" : "cta wide"} disabled={!ready || busy || paused || duplicateName}
            onClick={() => void runInstall()}>
            {paused ? "下载源已暂停 · 不可安装"
              : busy ? (cancelling ? "正在取消安装…" : `正在安装「${installState.active?.versionName ?? versionName}」…`)
                : duplicateName ? "已有同名版本，请修改名称" : `开始安装 ${game}`}
          </button>
          {busy && <button type="button" className="btn danger dl-cancel-btn" disabled={cancelling}
            onClick={cancelCoreInstall}>{cancelling ? "取消中…" : "取消安装"}</button>}
        </div>}
      </div>
    </aside>
  </div>;
}
