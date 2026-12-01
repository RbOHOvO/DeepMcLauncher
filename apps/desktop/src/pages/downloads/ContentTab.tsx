//! 模组/光影/资源包/数据包/整合包下载页：支持 Modrinth + CurseForge 双源筛选、中文词典反查与平滑分页切页。
import { ProjectDrawer } from "./chunks";
import { memo, Suspense, useCallback, useDeferredValue, useEffect, useMemo, useRef, useState } from "react";
import type { ContentSearchHit, ContentSearchResponse, ContentSource, InstanceRecord, ZhModSearchHit } from "@/api/types";
import { openSettingsSection } from "@/components/accountHelpers";
import { SwSelect } from "@/components/SwSelect";
import { useAppActions } from "@/state/store";
import {
  MARKET_CATEGORIES, MARKET_GAME_VERSIONS, MARKET_LOADERS,
  MARKET_PLACEHOLDERS, MARKET_SORT_OPTIONS, MARKET_SOURCES,
} from "./marketFilters";
import { LoadingState, ProjectIcon, QueryError } from "./DownloadParts";
import { MarketResultRow } from "./MarketResultRow";
import { choiceFromHit, resolveHitSource, type ProjectChoice } from "./marketProjects";
import { MarketPagination, marketPageCount, PAGE_SIZE } from "./MarketPagination";
import type { Category } from "./navigation";
import { releaseQuery } from "./projectRelease";
import { prefetchCommand } from "@/state/dataCache";
import { useDelayedLoading } from "@/utils/useDelayedLoading";
import { useDownloadQuery } from "./query";

const EMPTY_HITS: ContentSearchHit[] = [];
interface Props { target?: InstanceRecord; category: Category; prefill?: boolean; initialQuery?: string }

function ContentTab({ target, category, prefill = false, initialQuery = "" }: Props) {
  const { navigate } = useAppActions();
  const loaderOptions = MARKET_LOADERS[category];
  const hasLoaderFilter = loaderOptions.length > 0;
  const initialGame = prefill && category !== "modpack" && target ? target.game.mc_version : "全部";
  const initialLoader = prefill && category === "mod" && target
    && loaderOptions.some((o) => o.value === target.game.loader) ? target.game.loader : "全部";

  const [query, setQuery] = useState(initialQuery);
  const deferredQuery = useDeferredValue(query);
  const [debouncedQuery, setDebouncedQuery] = useState(initialQuery);
  const [fGame, setFGame] = useState(initialGame);
  const [fLoader, setFLoader] = useState(initialLoader);
  const [fCategory, setFCategory] = useState("全部");
  const [fSource, setFSource] = useState("all");
  const [fSort, setFSort] = useState("default");
  const [page, setPage] = useState(1);
  const [manualChoice, setChoice] = useState<ProjectChoice>();
  const [dismissed, setDismissed] = useState(false);
  const listRef = useRef<HTMLDivElement>(null);
  const lastTriggerRef = useRef<HTMLButtonElement | null>(null);

  useEffect(() => {
    const trimmed = query.trim();
    if (!trimmed) {
      setDebouncedQuery("");
      return;
    }
    const timer = window.setTimeout(() => setDebouncedQuery(trimmed), 120);
    return () => window.clearTimeout(timer);
  }, [query]);

  const gameOptions = useMemo(() => {
    const list: string[] = [...MARKET_GAME_VERSIONS];
    if (target?.game.mc_version && !list.includes(target.game.mc_version)) {
      list.splice(1, 0, target.game.mc_version);
    }
    return list.map((g) => ({ value: g, label: g === "全部" ? "全部游戏版本" : `版本 ${g}` }));
  }, [target?.game.mc_version]);

  const categoryOptions = MARKET_CATEGORIES[category];
  const trimmedQuery = query.trim();
  const deferredTrimmed = deferredQuery.trim();
  const effectiveGame = fGame === "全部" ? undefined : fGame;
  const effectiveLoader = (category === "mod" || category === "modpack") && fLoader !== "全部" ? fLoader : undefined;
  const effectiveCategory = fCategory === "全部" ? undefined : fCategory;
  const effectiveSource = fSource === "all" ? undefined : fSource;
  const isFiltered = Boolean(trimmedQuery || fGame !== "全部" || fLoader !== "全部"
    || fCategory !== "全部" || fSource !== "all" || fSort !== "default");

  const searchParams = useMemo(() => {
    const base: Record<string, unknown> = {
      project_type: category,
      query: debouncedQuery,
      mc_version: effectiveGame,
      loader: effectiveLoader,
      category: effectiveCategory,
      extra_categories: category === "shader" && fLoader !== "全部" ? [fLoader] : [],
      sort: fSort,
      offset: (page - 1) * PAGE_SIZE,
      limit: PAGE_SIZE,
    };
    if (effectiveSource) base.source = effectiveSource;
    return base;
  }, [category, debouncedQuery, effectiveGame, effectiveLoader, effectiveCategory, fLoader, fSort, page, effectiveSource]);

  const local = useDownloadQuery<ZhModSearchHit[]>("content.search_zh",
    page === 1 && (category === "mod" || category === "datapack") && deferredTrimmed
      ? { query: deferredTrimmed, limit: 12 } : null);
  const market = useDownloadQuery<ContentSearchResponse>("content.search", searchParams, 0, true);
  const slowMarket = useDelayedLoading(market.loading);

  const dictionary = page === 1 ? (local.data ?? market.data?.local_hits ?? []) : [];
  const matches = market.data?.hits ?? EMPTY_HITS;
  const totalHits = market.data?.total_hits ?? matches.length;
  const reachableTotal = market.data?.reachable_total;
  const totalPages = marketPageCount(totalHits, reachableTotal);
  // 在旧缓存刷新或远端结果收缩后回到可达末页；切页时上一次的结果不能改写当前页码。
  useEffect(() => {
    if (market.data?.offset === (page - 1) * PAGE_SIZE && page > totalPages) {
      setPage(totalPages);
      setChoice(undefined);
      setDismissed(false);
    }
  }, [market.data?.offset, page, totalPages]);
  const missingCfKey = fSource === "curseforge" && market.data !== undefined && market.data.curseforge_configured === false;

  // 保留选择项引用，使搜索框每次击键不会重绘右侧项目详情。
  const choice = useMemo(() => {
    if (dismissed) return undefined;
    return manualChoice ?? (matches[0] ? choiceFromHit(matches[0]) : undefined);
  }, [dismissed, manualChoice, matches]);

  const selectChoice = useCallback((next: ProjectChoice, trigger?: HTMLButtonElement | null) => {
    lastTriggerRef.current = trigger ?? null;
    setDismissed(false);
    setChoice(next);
  }, []);

  const closeChoice = useCallback(() => {
    const lastId = choice?.id;
    setDismissed(true);
    setChoice(undefined);
    requestAnimationFrame(() => {
      if (lastTriggerRef.current?.isConnected) {
        lastTriggerRef.current.focus();
        return;
      }
      if (lastId && listRef.current) {
        const rows = listRef.current.querySelectorAll<HTMLButtonElement>("button[data-project-id]");
        for (const row of rows) {
          if (row.dataset.projectId === lastId) { row.focus(); return; }
        }
      }
    });
  }, [choice?.id]);

  useEffect(() => {
    if (!market.data || market.fetching || market.data.offline || missingCfKey || page > totalPages) return;
    if (page < totalPages) {
      void prefetchCommand("content.search", { ...searchParams, offset: page * PAGE_SIZE });
    }
    if (page > 1) {
      void prefetchCommand("content.search", { ...searchParams, offset: (page - 2) * PAGE_SIZE });
    }
  }, [market.data, market.fetching, page, totalPages, searchParams, missingCfKey]);

  const targetGame = target?.game.mc_version;
  const targetLoader = target?.game.loader;
  const prefetchRowVersions = useCallback((hit: { project_id: string; source?: ContentSource }, withDetail = false) => {
    const src = resolveHitSource(hit);
    const params = releaseQuery(hit.project_id, src, {
      category, targetGame, targetLoader, filterGame: effectiveGame, filterLoader: effectiveLoader,
    });
    void prefetchCommand("content.list_versions", params);
    if (withDetail) {
      const detailParams: Record<string, unknown> = { id_or_slug: hit.project_id };
      if (src !== "modrinth") detailParams.source = src;
      void prefetchCommand("content.get_project", detailParams);
    }
  }, [category, effectiveGame, effectiveLoader, targetGame, targetLoader]);

  useEffect(() => {
    if (!matches.length || market.data?.offline || missingCfKey) return;
    for (const hit of matches.slice(0, 3)) {
      prefetchRowVersions(hit);
    }
  }, [matches, market.data?.offline, missingCfKey, prefetchRowVersions]);

  function goToPage(nextPage: number) {
    const clamped = Math.max(1, Math.min(totalPages, nextPage));
    if (clamped === page) return;
    setPage(clamped);
    setDismissed(false);
    setChoice(undefined);
    listRef.current?.scrollTo({ top: 0, behavior: "smooth" });
  }

  function updateFilter(apply: () => void) {
    apply();
    setPage(1);
    setDismissed(false);
    setChoice(undefined);
    listRef.current?.scrollTo({ top: 0 });
  }

  function resetFilters() {
    updateFilter(() => {
      setQuery("");
      setFGame("全部");
      setFLoader("全部");
      setFCategory("全部");
      setFSource("all");
      setFSort("default");
    });
  }

  function openNetworkSettings() {
    openSettingsSection("network");
    navigate("settings");
  }

  return <div className="split resource-layout">
    <section className="d-index" aria-label="搜索资源">
      <div className="dl-search-row">
        <div className="dl-search-wrap">
          <svg className="dl-search-ico" viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.8" aria-hidden="true">
            <circle cx="7" cy="7" r="4.8" /><path d="M10.8 10.8 14.5 14.5" />
          </svg>
          <input type="search" placeholder={MARKET_PLACEHOLDERS[category]}
            aria-label="搜索市场与本地词典" value={query}
            onChange={(e) => updateFilter(() => setQuery(e.target.value))} />
          {query && <button type="button" className="dl-search-clear" aria-label="清空搜索"
            onClick={() => updateFilter(() => setQuery(""))}>×</button>}
        </div>
        <button type="button" className={`dl-reset-btn${isFiltered ? " active" : ""}`}
          disabled={!isFiltered} onClick={resetFilters}>重置筛选</button>
      </div>
      <div className={`dl-filter-row ${hasLoaderFilter ? "cols-5" : "cols-4"}`}>
        <SwSelect label="游戏版本筛选" value={fGame} active={fGame !== "全部"}
          options={gameOptions} onChange={(val) => updateFilter(() => setFGame(val))} />
        {hasLoaderFilter && <SwSelect label="加载器筛选" value={fLoader} active={fLoader !== "全部"}
          options={loaderOptions} onChange={(val) => updateFilter(() => setFLoader(val))} />}
        <SwSelect label="类型筛选" value={fCategory} active={fCategory !== "全部"}
          options={categoryOptions} onChange={(val) => updateFilter(() => setFCategory(val))} />
        <SwSelect label="下载来源筛选" value={fSource} active={fSource !== "all"}
          options={MARKET_SOURCES} onChange={(val) => updateFilter(() => setFSource(val))} />
        <SwSelect label="排序方式" value={fSort} active={fSort !== "default"} alignRight
          options={MARKET_SORT_OPTIONS} onChange={(val) => updateFilter(() => setFSort(val))} />
      </div>
      <div className="dl-result-shell">
        {market.fetching && matches.length > 0 && <div className="dl-fetch-bar" aria-hidden="true" />}
        <div className="scroll dl-result-scroll" ref={listRef}>
          {page === 1 && (category === "mod" || category === "datapack") && deferredTrimmed && dictionary.length > 0 && <>
            <h4 className="dl-kicker dl-index-heading">本地中文词典</h4>
            <QueryError message={local.error} retry={local.retry} />
            {dictionary.map((item) => {
              const preferCf = fSource === "curseforge" || (!item.modrinth_slug && item.curseforge_id != null);
              const targetId = preferCf && item.curseforge_id != null ? `cf:${item.curseforge_id}` : item.modrinth_slug;
              const targetSource: ContentSource = preferCf && item.curseforge_id != null ? "curseforge" : "modrinth";
              const prefetch = () => {
                void ProjectDrawer.preload();
                if (targetId) prefetchRowVersions({ project_id: targetId, source: targetSource }, true);
              };
              return <button key={`${item.modrinth_slug ?? ""}:${item.curseforge_id ?? ""}:${item.en_name}`}
                data-project-id={targetId ?? undefined}
                className={`flat resource-row ${targetId && choice?.id === targetId ? "sel" : ""}`}
                disabled={!targetId}
                onPointerEnter={prefetch}
                onFocus={prefetch}
                onClick={(event) => {
                  if (targetId) {
                    selectChoice({
                      id: targetId, source: targetSource, title: item.zh_name,
                      mcmodUrl: item.mcmod_id != null ? `https://www.mcmod.cn/class/${item.mcmod_id}.html` : null,
                    }, event.currentTarget);
                  }
                }}>
                <ProjectIcon title={item.zh_name} tone="ink" />
                <span className="resource-row-main"><strong>{item.zh_name}</strong>
                  <span className="row-desc">{item.en_name}</span></span>
                <span className="resource-row-right">
                  <span className="compat-tag info">中文词典</span>
                </span>
              </button>;
            })}
          </>}
          {missingCfKey && <div className="dl-cf-banner" role="status">
            <p>当前未配置 CurseForge API Key 且国内镜像已关闭。前往网络设置开启镜像或配置 Key 后即可检索与下载 CurseForge 资源。</p>
            <button type="button" className="btn" onClick={openNetworkSettings}>前往设置配置 →</button>
          </div>}
          {!missingCfKey && market.data?.curseforge_notice && <div className="dl-cf-banner" role="status">
            <p>{market.data.curseforge_notice}</p>
            <button type="button" className="btn" onClick={openNetworkSettings}>网络设置</button>
          </div>}
          {slowMarket && <LoadingState title="正在加载推荐列表…" />}
          {market.data?.offline && <p className="notice">
            市场连接中断，仍可查看本地词典。
            <button className="btn" onClick={market.retry}>重试</button>
          </p>}
          <QueryError message={market.error} retry={market.retry} />
          {market.data && !market.data.offline && !missingCfKey && !matches.length && (
            <p className="blank">当前筛选条件下没有匹配的资源，可点击右上角「重置筛选」恢复默认推荐。</p>
          )}
          {matches.map((hit) => (
            <MarketResultRow
              key={hit.project_id}
              hit={hit}
              selected={hit.project_id === choice?.id}
              category={category}
              targetVersion={target?.game.mc_version}
              filterGame={effectiveGame}
              prefetch={prefetchRowVersions}
              select={selectChoice}
            />
          ))}
        </div>
      </div>
      {totalHits > 0 && (
        <MarketPagination
          page={page}
          totalHits={totalHits}
          reachableTotal={reachableTotal}
          totalPages={totalPages}
          loading={market.fetching}
          onSelect={goToPage}
        />
      )}
    </section>
    {choice ? (
      <Suspense fallback={<aside className="d-detail" aria-busy="true" aria-label="资源详情" />}>
        <ProjectDrawer.Component choice={choice} target={target} category={category}
          filterGame={effectiveGame} filterLoader={effectiveLoader} onClose={closeChoice} />
      </Suspense>
    ) : (
      <aside className="d-detail">
        <h2>资源详情</h2>
        <p className="blank">点击左侧项目查看简介与可用版本。</p>
      </aside>
    )}
  </div>;
}

export default memo(ContentTab);
