//! 市场发布文件的显示规则与兼容版本查询。
import type { ContentSource, LoaderKind } from "@/api/types";
import { formatBytes } from "@/utils/format";
import type { ProjectChoice } from "./marketProjects";
import type { Category } from "./navigation";

export interface Detail {
  id: string;
  slug: string;
  display_title: string;
  description: string;
  project_type: string;
  mcmod_url: string | null;
  source?: ContentSource;
  website_url?: string | null;
}

interface ReleaseFile {
  filename: string;
  primary?: boolean;
  size?: number;
}

export interface Release {
  id: string;
  version_number: string;
  date_published: string;
  loaders: string[];
  game_versions: string[];
  files?: ReleaseFile[];
  source?: ContentSource;
  third_party_download_allowed?: boolean;
  website_url?: string | null;
}

interface ReleaseFilters {
  category: Category;
  targetGame?: string;
  targetLoader?: LoaderKind;
  filterGame?: string;
  filterLoader?: string;
}

/** 悬停预取与详情抽屉共用查询条件，确保两次请求命中同一缓存键。 */
export function releaseQuery(
  projectId: string,
  source: ContentSource,
  { category, targetGame, targetLoader, filterGame, filterLoader }: ReleaseFilters,
): Record<string, unknown> {
  const gameVersion = filterGame ?? (category === "modpack" ? undefined : targetGame);
  let loader: string | undefined;
  if (category === "modpack" || category === "mod") loader = filterLoader;
  if (category === "mod" && targetLoader && targetLoader !== "vanilla") loader = targetLoader;
  return {
    id_or_slug: projectId,
    loaders: loader ? [loader] : [],
    game_versions: gameVersion ? [gameVersion] : [],
    ...(source === "modrinth" ? {} : { source }),
  };
}

export function formatFileSize(files?: ReleaseFile[]): string {
  const primary = files?.find((f) => f.primary) ?? files?.[0];
  const bytes = primary?.size;
  return bytes && bytes > 0 ? formatBytes(bytes, { iec: true }) : "—";
}

export function projectPage(choice: ProjectChoice, slug: string, category: Category): string {
  if (choice.source === "bbsmc") {
    const section = category === "resourcepack" ? "texturepack" : category;
    return `https://bbsmc.net/${section}/${encodeURIComponent(slug.replace(/^bbsmc:/i, ""))}`;
  }
  if (choice.source === "curseforge") {
    return `https://www.curseforge.com/projects/${encodeURIComponent(choice.id.replace(/^cf:/i, ""))}`;
  }
  return `https://modrinth.com/${category}/${encodeURIComponent(slug)}`;
}

export function releasePage(source: ContentSource, projectUrl: string, releaseId?: string): string {
  const base = projectUrl.replace(/\/$/, "");
  if (source === "bbsmc") return base;
  if (source === "curseforge") return base + "/files";
  return releaseId ? `${base}/version/${encodeURIComponent(releaseId)}` : base + "/versions";
}

// 各类文件由不同拖入入口处理；数据包只能放入目标目录，不能引导玩家把它当整合包导入。
export const MANUAL_IMPORT_HINTS: Record<Category, string> = {
  mod: "请从发布页下载，再选中目标版本，将模组文件拖入启动器安装。",
  modpack: "请从发布页下载，再将整合包拖入启动器安装。",
  shader: "请从发布页下载，再将文件拖入目标版本的「资源 → 光影包」安装。",
  resourcepack: "请从发布页下载，再将文件拖入目标版本的「资源 → 资源包」安装。",
  datapack: "请从发布页下载，再将数据包拖入目标版本的 datapacks/ 目录。",
};
