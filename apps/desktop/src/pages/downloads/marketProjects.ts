/** 将不同数据源的搜索命中转为抽屉选择项；旧缓存靠项目前缀识别数据源。 */
import type { ContentSearchHit, ContentSource } from "@/api/types";

export const SOURCE_LABELS = { modrinth: "Modrinth", bbsmc: "BBSMC", curseforge: "CurseForge" } as const;
export const ICON_TONES = { shader: "sig", modpack: "sig", resourcepack: "muted", mod: "ink", datapack: "ink" } as const;

export interface ProjectChoice {
  id: string;
  source: ContentSource;
  slug?: string;
  title: string;
  description?: string;
  projectType?: string;
  icon?: string | null;
  downloads?: number;
  mcmodUrl?: string | null;
  websiteUrl?: string | null;
  allowDistribution?: boolean;
}

export function resolveHitSource(hit: { project_id: string; source?: ContentSource }): ContentSource {
  if (hit.source === "bbsmc" || hit.project_id.startsWith("bbsmc:")) return "bbsmc";
  if (hit.source === "curseforge" || hit.project_id.startsWith("cf:")) return "curseforge";
  return "modrinth";
}

export function choiceFromHit(hit: ContentSearchHit): ProjectChoice {
  return {
    id: hit.project_id,
    source: resolveHitSource(hit),
    slug: hit.slug,
    title: hit.title,
    description: hit.description,
    projectType: hit.project_type,
    icon: hit.icon_url,
    downloads: hit.downloads,
    mcmodUrl: hit.mcmod_url,
    websiteUrl: hit.website_url,
    allowDistribution: hit.allow_distribution ?? true,
  };
}
