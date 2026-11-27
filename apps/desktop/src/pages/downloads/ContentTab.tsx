/** 模组/光影/资源包/数据包/整合包下载页：对齐 PCL 推荐逻辑、无小方块分类下拉、综合排序同列对齐与真实分页切页。 */
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { InstanceRecord, ZhModSearchHit } from "@/api/types";
import { SwSelect } from "@/components/SwSelect";
import {
  CATEGORY_LABELS_ZH, MARKET_CATEGORIES, MARKET_GAME_VERSIONS, MARKET_LOADERS,
  MARKET_PLACEHOLDERS, MARKET_SORT_OPTIONS,
} from "./dlMeta";
import { formatDownloads, LoadingState, ProjectIcon, QueryError } from "./DownloadParts";
import ProjectDrawer from "./ProjectDrawer";
import { SourceBadge } from "./Tiles";
import { consumePrefillTarget, type Category } from "./navigation";
import { prefetchDownloadQuery, useDownloadQuery } from "./query";

const PAGE_SIZE = 20;

interface Hit {
  project_id: string; slug: string; title: string; description: string;
  project_type: string; downloads: number; follows?: number;
  display_categories?: string[]; versions?: string[]; date_modified?: string | null;
  icon_url: string | null; mcmod_url: string | null;
}
interface Outcome {
  hits: Hit[]; local_hits: ZhModSearchHit[]; offline: boolean;
  total_hits?: number; offset?: number; limit?: number;
}
export interface ProjectChoice {
  id: string;
  slug?: string;
  title: string;
  description?: string;
  projectType?: string;
  icon?: string | null;
  downloads?: number;
  mcmodUrl?: string | null;
}

function choiceFromHit(hit: Hit): ProjectChoice {
  return {
    id: hit.project_id,
    slug: hit.slug,
    title: hit.title,
    description: hit.description,
    projectType: hit.project_type,
    icon: hit.icon_url,
    downloads: hit.downloads,
    mcmodUrl: hit.mcmod_url,
  };
}
interface Props { target?: InstanceRecord; category: Category }

function buildPageSlots(page: number, totalPages: number): (number | "…")[] {
  if (totalPages <= 7) return Array.from({ length: totalPages }, (_, i) => i + 1);
  const pages = new Set<number>([1, totalPages, page, Math.max(1, page - 1), Math.min(totalPages, page + 1)]);
  if (page <= 3) { pages.add(2); pages.add(3); pages.add(4); }
  if (page >= totalPages - 2) { pages.add(totalPages - 1); pages.add(totalPages - 2); pages.add(totalPages - 3); }
  const sorted = [...pages].filter((n) => n >= 1 && n <= totalPages).sort((a, b) => a - b);
  const out: (number | "…")[] = [];
  for (let i = 0; i < sorted.length; i++) {
    if (i > 0 && sorted[i] - sorted[i - 1] > 1) out.push("…");
    out.push(sorted[i]);
  }
  return out;
}

function hitTags(hit: Hit): string[] {
  const labels: string[] = [];
  for (const cat of hit.display_categories ?? []) {
    const zh = CATEGORY_LABELS_ZH[cat];
    if (zh && !labels.includes(zh)) {
      labels.push(zh);
      if (labels.length >= 2) break;
    }
  }
  return labels;
}

export default function ContentTab({ target, category }: Props) {
  const [prefill] = useState(() => consumePrefillTarget());
  const loaderOptions = MARKET_LOADERS[category];
  const hasLoaderFilter = loaderOptions.length > 0;
  const initialGame = prefill && category !== "modpack" && target ? target.game.mc_version : "全部";
  const initialLoader = prefill && (category === "mod" || category === "modpack") && target
    && loaderOptions.some((o) => o.value === target.game.loader) ? target.game.loader : "全部";

  const [query, setQuery] = useState("");
  const [debouncedQuery, setDebouncedQuery] = useState("");
  const [fGame, setFGame] = useState(initialGame);
  const [fLoader, setFLoader] = useState(initialLoader);
  const [fCategory, setFCategory] = useState("全部");
  const [fSort, setFSort] = useState("default");
  const [page, setPage] = useState(1);
  const [manualChoice, setChoice] = useState<ProjectChoice>();
  const listRef = useRef<HTMLDivElement>(null);

  // 仅对手动键入搜索词防抖 120ms；清空输入、下拉筛选、排序、切页与切页签全部 0ms 即刻触发。
  useEffect(() => {
    const trimmed = query.trim();
    if (!trimmed) { setDebouncedQuery(""); return; }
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
  const effectiveGame = fGame === "全部" ? undefined : fGame;
  const effectiveLoader = (category === "mod" || category === "modpack") && fLoader !== "全部" ? fLoader : undefined;
  const extraCategories = category === "shader" && fLoader !== "全部" ? [fLoader] : [];
  const effectiveCategory = fCategory === "全部" ? undefined : fCategory;
  const isFiltered = Boolean(trimmedQuery || fGame !== "全部" || fLoader !== "全部"
    || fCategory !== "全部" || fSort !== "default");

  const local = useDownloadQuery<ZhModSearchHit[]>("content.search_zh",
    page === 1 && (category === "mod" || category === "datapack") && trimmedQuery
      ? { query: trimmedQuery, limit: 12 } : null);
  const market = useDownloadQuery<Outcome>("content.search", {
    project_type: category,
    query: debouncedQuery,
    mc_version: effectiveGame,
    loader: effectiveLoader,
    category: effectiveCategory,
    extra_categories: extraCategories,
    sort: fSort,
    offset: (page - 1) * PAGE_SIZE,
    limit: PAGE_SIZE,
  }, 0, true);

  const dictionary = page === 1 ? (local.data ?? market.data?.local_hits ?? []) : [];
  const matches = market.data?.hits ?? [];
  const totalHits = market.data?.total_hits ?? matches.length;
  const totalPages = Math.max(1, Math.ceil(totalHits / PAGE_SIZE));
  const pageSlots = useMemo(() => buildPageSlots(page, totalPages), [page, totalPages]);

  const choice = manualChoice ?? (matches[0] ? choiceFromHit(matches[0]) : undefined);

  // 当前页就绪后静默预取下一页，点击「下一页」0ms 秒出。
  useEffect(() => {
    if (!market.data || market.data.offline || page >= totalPages) return;
    void prefetchDownloadQuery("content.search", {
      project_type: category,
      query: debouncedQuery,
      mc_version: effectiveGame,
      loader: effectiveLoader,
      category: effectiveCategory,
      extra_categories: extraCategories,
      sort: fSort,
      offset: page * PAGE_SIZE,
      limit: PAGE_SIZE,
    });
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [market.data, page, totalPages, category, debouncedQuery, effectiveGame, effectiveLoader, effectiveCategory, fSort, fLoader]);

  const prefetchRowVersions = useCallback((projectId: string) => {
    const queryGameVersion = effectiveGame ?? (category !== "modpack" ? target?.game.mc_version : undefined);
    const queryLoaders = (category === "mod" || category === "modpack")
      && target && target.game.loader !== "vanilla" ? [target.game.loader] : [];
    void prefetchDownloadQuery("content.list_versions", {
      id_or_slug: projectId,
      loaders: queryLoaders,
      game_versions: queryGameVersion ? [queryGameVersion] : [],
    });
  }, [category, effectiveGame, target]);

  function goToPage(nextPage: number) {
    const clamped = Math.max(1, Math.min(totalPages, nextPage));
    if (clamped === page) return;
    setPage(clamped);
    setChoice(undefined);
    listRef.current?.scrollTo({ top: 0, behavior: "smooth" });
  }

  function updateFilter(apply: () => void) {
    apply();
    setPage(1);
    setChoice(undefined);
    listRef.current?.scrollTo({ top: 0 });
  }

  function resetFilters() {
    updateFilter(() => {
      setQuery(""); setFGame("全部"); setFLoader("全部"); setFCategory("全部"); setFSort("default");
    });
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
      <div className={`dl-filter-row${hasLoaderFilter ? "" : " cols-3"}`}>
        <SwSelect label="游戏版本筛选" value={fGame} active={fGame !== "全部"}
          options={gameOptions} onChange={(val) => updateFilter(() => setFGame(val))} />
        {hasLoaderFilter && <SwSelect label="加载器筛选" value={fLoader} active={fLoader !== "全部"}
          options={[...loaderOptions]} onChange={(val) => updateFilter(() => setFLoader(val))} />}
        <SwSelect label="类型筛选" value={fCategory} active={fCategory !== "全部"}
          options={[...categoryOptions]} onChange={(val) => updateFilter(() => setFCategory(val))} />
        <SwSelect label="排序方式" value={fSort} active={fSort !== "default"} alignRight
          options={[...MARKET_SORT_OPTIONS]} onChange={(val) => updateFilter(() => setFSort(val))} />
      </div>
      <div className="dl-result-shell">
        {market.fetching && matches.length > 0 && <div className="dl-fetch-bar" aria-hidden="true" />}
        <div className={`scroll dl-result-scroll${market.fetching && matches.length > 0 ? " is-updating" : ""}`} ref={listRef}>
        {page === 1 && (category === "mod" || category === "datapack") && trimmedQuery && dictionary.length > 0 && <>
          <h4 className="dl-kicker dl-index-heading">本地中文词典</h4>
          <QueryError message={local.error} retry={local.retry} />
          {dictionary.map((item) => <button key={item.modrinth_slug ?? item.en_name}
            className={`flat resource-row ${choice?.id === item.modrinth_slug ? "sel" : ""}`}
            disabled={!item.modrinth_slug}
            onClick={() => {
              if (item.modrinth_slug) {
                setChoice({
                  id: item.modrinth_slug, title: item.zh_name,
                  mcmodUrl: item.mcmod_id != null ? `https://www.mcmod.cn/class/${item.mcmod_id}.html` : null,
                });
              }
            }}>
            <ProjectIcon />
            <span className="resource-row-main"><strong>{item.zh_name}</strong>
              <span className="row-desc">{item.en_name}</span></span>
            <span className="resource-row-right">
              <span className="compat-tag info">中文词典</span>
            </span>
          </button>)}
        </>}
        {market.loading && <LoadingState title="正在加载推荐列表…" />}
        {market.data?.offline && <p className="notice">市场连接中断，仍可查看本地词典。<button className="btn" onClick={market.retry}>重试</button></p>}
        <QueryError message={market.error} retry={market.retry} />
        {market.data && !market.data.offline && !matches.length && <p className="blank">当前筛选条件下没有匹配的资源，可点击右上角「重置筛选」恢复默认推荐。</p>}
        {matches.map((hit) => {
          const tags = hitTags(hit);
          const fitsTarget = Boolean(target && hit.versions?.includes(target.game.mc_version));
          const updatedDate = hit.date_modified?.slice(0, 10);
          return <button key={hit.project_id}
            className={`flat resource-row ${hit.project_id === choice?.id || hit.slug === choice?.id ? "sel" : ""}`}
            onMouseEnter={() => prefetchRowVersions(hit.project_id)}
            onFocus={() => prefetchRowVersions(hit.project_id)}
            onClick={() => setChoice(choiceFromHit(hit))}>
            <ProjectIcon url={hit.icon_url} />
            <span className="resource-row-main">
              <strong>{hit.title}</strong>
              <span className="row-desc">{hit.description}</span>
            </span>
            <span className="resource-row-right">
              <span className="dl-row-tags">
                {tags.map((tag) => <span key={tag} className="dl-cat-badge">{tag}</span>)}
                {category === "modpack" ? <span className="compat-tag info">新建版本</span>
                  : fitsTarget && target ? <span className="compat-tag ok">适配 {target.game.mc_version}</span>
                    : effectiveGame ? <span className="compat-tag ok">适配 {effectiveGame}</span> : null}
              </span>
              <span className="dl-row-meta">
                <SourceBadge source="Modrinth" />
                <span className="micro">· {formatDownloads(hit.downloads)}{updatedDate ? ` · ${updatedDate}` : ""}</span>
              </span>
            </span>
          </button>;
        })}
        </div>
      </div>
      {totalHits > 0 && <div className="dl-pager" aria-label="分页导航">
        <span className="micro">共 {totalHits.toLocaleString("zh-CN")} 项 · 第 {page} / {totalPages} 页</span>
        <div className="dl-pager-controls">
          <button type="button" className="dl-page-btn" disabled={page <= 1 || market.loading}
            onClick={() => goToPage(page - 1)}>上一页</button>
          {pageSlots.map((slot, index) => slot === "…"
            ? <span key={`ellipsis-${index}`} className="dl-page-ellipsis" aria-hidden="true">…</span>
            : <button key={slot} type="button" className={`dl-page-btn num${slot === page ? " sel" : ""}`}
              aria-current={slot === page ? "page" : undefined} disabled={market.loading}
              onClick={() => goToPage(slot)}>{slot}</button>)}
          <button type="button" className="dl-page-btn" disabled={page >= totalPages || market.loading}
            onClick={() => goToPage(page + 1)}>下一页</button>
        </div>
      </div>}
    </section>
    {choice ? <ProjectDrawer choice={choice} target={target}
      category={category} filterGame={effectiveGame} onClose={() => setChoice(undefined)} />
      : <aside className="d-detail"><h2>资源详情</h2><p className="blank">点击左侧项目查看简介与可用版本。</p></aside>}
  </div>;
}
