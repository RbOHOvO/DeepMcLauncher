//! 展示单条市场结果，仅在项目、选择或兼容条件变化时重绘。
import { ProjectDrawer } from "./chunks";
import { preloadOnIntent } from "@/components/preloadable";
import { memo } from "react";
import type { ContentSearchHit } from "@/api/types";
import { CATEGORY_LABELS_ZH } from "./marketFilters";
import { formatDownloads, ProjectIcon } from "./DownloadParts";
import { choiceFromHit, ICON_TONES, resolveHitSource, SOURCE_LABELS, type ProjectChoice } from "./marketProjects";
import type { Category } from "./navigation";
import { SourceBadge } from "./Tiles";

interface Props {
  hit: ContentSearchHit;
  selected: boolean;
  category: Category;
  targetVersion?: string;
  filterGame?: string;
  prefetch: (hit: ContentSearchHit) => void;
  select: (choice: ProjectChoice, trigger: HTMLButtonElement) => void;
}

function hitTags(hit: ContentSearchHit): string[] {
  const tags = new Set<string>();
  for (const category of hit.display_categories ?? []) {
    const label = CATEGORY_LABELS_ZH[category];
    if (label) tags.add(label);
    if (tags.size === 2) break;
  }
  return Array.from(tags);
}

export const MarketResultRow = memo(function MarketResultRow({
  hit, selected, category, targetVersion, filterGame, prefetch, select,
}: Props) {
  const match = targetVersion && hit.versions?.includes(targetVersion) ? targetVersion : filterGame;
  const date = hit.date_modified?.slice(0, 10);
  return <button data-project-id={hit.project_id}
    className={`flat resource-row ${selected ? "sel" : ""}`}
    {...preloadOnIntent(() => { void ProjectDrawer.preload(); prefetch(hit); })}
    onClick={(event) => select(choiceFromHit(hit), event.currentTarget)}>
    <ProjectIcon url={hit.icon_url} title={hit.title} tone={ICON_TONES[category]} />
    <span className="resource-row-main">
      <strong>{hit.title}</strong>
      <span className="row-desc">{hit.description}</span>
    </span>
    <span className="resource-row-right">
      <span className="dl-row-tags">
        {hitTags(hit).map((tag) => <span key={tag} className="dl-cat-badge">{tag}</span>)}
        {category === "modpack"
          ? <span className="compat-tag info">新建版本</span>
          : match && <span className="compat-tag ok">适配 {match}</span>}
      </span>
      <span className="dl-row-meta">
        <SourceBadge source={SOURCE_LABELS[resolveHitSource(hit)]} />
        <span className="micro">{"\u2009·\u2009"}{formatDownloads(hit.downloads)}{date && `\u2009·\u2009${date}`}</span>
      </span>
    </span>
  </button>;
});
