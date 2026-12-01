/** 内容市场的线协议。旧缓存可能缺少分页上限和安装标志，消费端需兼容。 */
export type ContentSource = "modrinth" | "curseforge" | "bbsmc";

export interface ContentSearchHit {
  project_id: string;
  slug: string;
  title: string;
  description: string;
  project_type: string;
  downloads: number;
  follows?: number;
  display_categories?: string[];
  versions?: string[];
  date_modified?: string | null;
  icon_url: string | null;
  mcmod_url: string | null;
  source?: ContentSource;
  curseforge_id?: number | null;
  website_url?: string | null;
  allow_distribution?: boolean;
}

export interface ZhModSearchHit {
  modrinth_slug: string | null;
  curseforge_id: number | null;
  mcmod_id: number | null;
  en_name: string;
  zh_name: string;
  aliases: string;
  updated_at: string;
  score: number;
}

export interface ContentSearchResponse {
  hits: ContentSearchHit[];
  local_hits: ZhModSearchHit[];
  offline: boolean;
  total_hits?: number;
  /** 双源游标能返回的条数；平台报告的命中数可能远大于它。 */
  reachable_total?: number;
  offset?: number;
  limit?: number;
  curseforge_configured?: boolean;
  curseforge_notice?: string | null;
}

export interface MarketInstallReceipt {
  installed?: boolean;
  requires_manual_download?: boolean;
  external_download_url?: string | null;
  skipped_curseforge_files?: number;
  instance_id?: string;
  name?: string;
}
