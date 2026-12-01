/** 描述已安装模组和更新计划。操作使用后端原始文件名，展示可省略停用后缀。 */
export interface InstalledMod {
  file_name: string;
  rel_path: string;
  enabled: boolean;
  size_bytes: number;
  mod_id?: string;
  display_name?: string;
  version?: string;
  description?: string;
  authors?: string[];
  icon_data_url?: string;
  icon_url?: string;
  mcmod_url?: string;
  modrinth_url?: string;
}

interface ModUpdateRelease {
  id: string;
  project_id: string;
  version_number: string;
  date_published: string;
  game_versions?: string[];
  loaders?: string[];
  files?: unknown[];
}

export interface ModUpdateItem {
  installed: InstalledMod;
  current: ModUpdateRelease;
  latest: ModUpdateRelease;
  file: {
    filename: string;
    url: string;
    primary: boolean;
    size: number;
    hashes: Record<string, string>;
  };
}

export interface UpdatePlan {
  updatable: ModUpdateItem[];
  up_to_date: string[];
  needs_manual_selection: string[];
  unmatched_local: string[];
}

export const baseFileName = (name: string) => name.replace(/\.disabled$/i, "");
