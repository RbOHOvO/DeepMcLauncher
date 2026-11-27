/** 下载页七大分区的矢量图标、核心版本说明、加载器元数据与 PCL 风格分类筛选选项。 */
import type { LoaderKind } from "@/api/types";
import type { Category } from "./navigation";
import type { CompanionSlug } from "./Tiles";

export type DownloadTab = "core" | Category | "import";
export type CoreFilter = "release" | "snapshot" | "old" | "april";

export const DOWNLOAD_TABS: readonly { id: DownloadTab; label: string; icon: string }[] = [
  {
    id: "core", label: "游戏核心",
    icon: '<svg class="tab-ico" viewBox="0 0 16 16" aria-hidden="true"><path fill="currentColor" d="M8 1 15 4.5 8 8 1 4.5ZM1 6.2 7.2 9.3V15L1 11.9ZM15 6.2V11.9L8.8 15V9.3Z"/></svg>',
  },
  {
    id: "mod", label: "模组",
    icon: '<svg class="tab-ico" viewBox="0 0 16 16" aria-hidden="true"><path fill="currentColor" d="M1 1h6v6H1ZM9 1h6v6H9ZM1 9h6v6H1ZM10.5 9H15v6h-4.5v-1.8H9V10.8h1.5Z"/></svg>',
  },
  {
    id: "shader", label: "光影包",
    icon: '<svg class="tab-ico" viewBox="0 0 16 16" aria-hidden="true"><circle cx="8" cy="8" r="3.4" fill="currentColor"/><path fill="currentColor" d="M7.1 0h1.8v3H7.1ZM7.1 13h1.8v3H7.1ZM0 7.1h3v1.8H0ZM13 7.1h3v1.8h-3ZM2.1 3.4l1.3-1.3 2.1 2.1-1.3 1.3ZM10.5 11.8l1.3-1.3 2.1 2.1-1.3 1.3ZM12.6 2.1l1.3 1.3-2.1 2.1-1.3-1.3ZM4.2 10.5l1.3 1.3-2.1 2.1-1.3-1.3Z"/></svg>',
  },
  {
    id: "resourcepack", label: "资源包",
    icon: '<svg class="tab-ico" viewBox="0 0 16 16" aria-hidden="true"><path fill="currentColor" d="M1 1h6.2v6.2H1ZM8.8 1H15v6.2H8.8ZM1 8.8h6.2V15H1Z"/><rect x="9.6" y="9.6" width="4.6" height="4.6" fill="none" stroke="currentColor" stroke-width="1.6"/></svg>',
  },
  {
    id: "datapack", label: "数据包",
    icon: '<svg class="tab-ico" viewBox="0 0 16 16" aria-hidden="true"><path fill="currentColor" d="M2 2h12v12H2V2Zm1.7 1.7v8.6h8.6V3.7H3.7ZM6.8 5.4 4.7 8l2.1 2.6-1.1.9L3.1 8l2.6-3.5 1.1.9Zm2.4 0 1.1-.9L12.9 8l-2.6 3.5-1.1-.9L11.3 8 9.2 5.4Z"/></svg>',
  },
  {
    id: "modpack", label: "整合包",
    icon: '<svg class="tab-ico" viewBox="0 0 16 16" aria-hidden="true"><path fill="currentColor" d="M1 2h14v3H1ZM2 6.5h12V15H2Zm3.5 2.5v1.8h5V9Z"/></svg>',
  },
  {
    id: "import", label: "导入整合包",
    icon: '<svg class="tab-ico" viewBox="0 0 16 16" aria-hidden="true"><path fill="currentColor" d="M6.5 1h3v5.5h2.8L8 11.2 3.7 6.5h2.8ZM1 11h2.2v2.8h9.6V11H15v5H1Z"/></svg>',
  },
];

export const CORE_FILTERS: readonly { id: CoreFilter; label: string }[] = [
  { id: "release", label: "正式版" },
  { id: "snapshot", label: "快照版" },
  { id: "old", label: "远古版" },
  { id: "april", label: "愚人节版" },
];

export const CORE_NOTES: Record<string, string> = {
  "26.1": "2026 最新正式版 · 需 Java 25",
  "1.21.5": "春日跃动 · 1.21 最新更新",
  "1.21.4": "苍白之园 · 1.21 稳定版",
  "1.21.1": "模组与整合包最全 · 推荐",
  "1.20.6": "1.20 收官版 · 升级至 Java 21",
  "1.20.4": "轻量插件服与光影常用版本",
  "1.20.1": "大型整合包常用版本 · 模组丰富",
  "1.19.4": "荒野更新收官 · 老牌服务器常用",
  "1.18.2": "洞穴与崖壁 · 地形大改经典版",
  "1.16.5": "下界更新经典 · 怀旧科技整合包",
  "1.12.2": "经典大型科技与魔法模组版本",
  "1.8.9": "老牌 PVP 与小游戏服务器常用",
  "b1.7.3": "早期 Beta 经典怀旧版",
  "25w14craftmine": "2025 愚人节 · 合成世界特别版",
  "24w14potato": "2024 愚人节 · 毒马铃薯维度",
  "23w13a_or_b": "2023 愚人节 · 全民投票规则版",
  "20w14infinite": "2020 愚人节 · 无限随机维度书",
};

export interface CompanionOption {
  name: string;
  slug: CompanionSlug;
  desc: string;
  requires?: CompanionSlug;
}

export interface LoaderMeta {
  id: LoaderKind;
  label: string;
  desc: string;
  companions: readonly CompanionOption[];
}

export const LOADER_LIST: readonly LoaderMeta[] = [
  {
    id: "fabric", label: "Fabric", desc: "轻量流畅 · 新版主流",
    companions: [
      { name: "Fabric API", slug: "fabric-api", desc: "必装前置" },
      { name: "Sodium", slug: "sodium", desc: "优化帧率" },
      { name: "Iris", slug: "iris", desc: "支持光影", requires: "sodium" },
    ],
  },
  {
    id: "neoforge", label: "NeoForge", desc: "新版大型模组常用",
    companions: [
      { name: "Sodium", slug: "sodium", desc: "优化帧率" },
      { name: "Iris", slug: "iris", desc: "支持光影", requires: "sodium" },
    ],
  },
  {
    id: "forge", label: "Forge", desc: "老牌经典整合包",
    companions: [
      { name: "Embeddium", slug: "embeddium", desc: "优化帧率" },
      { name: "Oculus", slug: "oculus", desc: "支持光影", requires: "embeddium" },
    ],
  },
  {
    id: "quilt", label: "Quilt", desc: "兼容部分 Fabric 模组",
    companions: [
      { name: "QSL", slug: "qsl", desc: "标准前置" },
      { name: "Sodium", slug: "sodium", desc: "优化帧率" },
      { name: "Iris", slug: "iris", desc: "支持光影", requires: "sodium" },
    ],
  },
  { id: "vanilla", label: "仅原版", desc: "不装加载器", companions: [] },
];

export const MARKET_GAME_VERSIONS = [
  "全部", "26.1", "1.21.4", "1.21.1", "1.20.4", "1.20.1", "1.19.4", "1.18.2", "1.16.5", "1.12.2", "1.8.9",
] as const;

export const MARKET_LOADERS: Record<Category, readonly { value: string; label: string }[]> = {
  mod: [
    { value: "全部", label: "全部加载器" },
    { value: "fabric", label: "Fabric" },
    { value: "neoforge", label: "NeoForge" },
    { value: "forge", label: "Forge" },
    { value: "quilt", label: "Quilt" },
  ],
  modpack: [
    { value: "全部", label: "全部加载器" },
    { value: "fabric", label: "Fabric" },
    { value: "neoforge", label: "NeoForge" },
    { value: "forge", label: "Forge" },
    { value: "quilt", label: "Quilt" },
  ],
  shader: [
    { value: "全部", label: "全部光影加载器" },
    { value: "iris", label: "Iris" },
    { value: "optifine", label: "OptiFine" },
  ],
  resourcepack: [],
  datapack: [],
};

export const MARKET_CATEGORIES: Record<Category, readonly { value: string; label: string }[]> = {
  mod: [
    { value: "全部", label: "全部类型" },
    { value: "optimization", label: "性能优化" },
    { value: "technology", label: "科技" },
    { value: "magic", label: "魔法" },
    { value: "adventure", label: "冒险" },
    { value: "utility", label: "实用工具" },
    { value: "worldgen", label: "世界生成" },
    { value: "decoration", label: "装饰建筑" },
    { value: "equipment", label: "装备武器" },
    { value: "food", label: "食物农业" },
    { value: "mobs", label: "生物" },
    { value: "storage", label: "存储物流" },
    { value: "game-mechanics", label: "游戏机制" },
    { value: "management", label: "管理界面" },
    { value: "social", label: "社交联机" },
    { value: "library", label: "前置库" },
  ],
  modpack: [
    { value: "全部", label: "全部类型" },
    { value: "optimization", label: "优化轻量" },
    { value: "technology", label: "科技工业" },
    { value: "magic", label: "魔法奇幻" },
    { value: "adventure", label: "冒险探索" },
    { value: "challenging", label: "硬核挑战" },
    { value: "combat", label: "战斗动作" },
    { value: "kitchen-sink", label: "大型综合" },
    { value: "quests", label: "任务剧情" },
    { value: "multiplayer", label: "多人联机" },
  ],
  shader: [
    { value: "全部", label: "全部类型" },
    { value: "realistic", label: "写实光影" },
    { value: "semi-realistic", label: "半写实" },
    { value: "vanilla-like", label: "原版增强" },
    { value: "fantasy", label: "幻想风格" },
    { value: "cartoon", label: "卡通风格" },
    { value: "potato", label: "低配轻量" },
    { value: "path-tracing", label: "路径追踪" },
  ],
  resourcepack: [
    { value: "全部", label: "全部类型" },
    { value: "tweaks", label: "原版微调" },
    { value: "simplistic", label: "极简像素" },
    { value: "realistic", label: "高清写实" },
    { value: "gui", label: "界面美化" },
    { value: "models", label: "3D 模型" },
    { value: "audio", label: "音效音乐" },
    { value: "combat", label: "PVP 战斗" },
    { value: "decoration", label: "建筑装饰" },
    { value: "themed", label: "主题风格" },
  ],
  datapack: [
    { value: "全部", label: "全部类型" },
    { value: "worldgen", label: "世界生成" },
    { value: "adventure", label: "冒险探索" },
    { value: "game-mechanics", label: "游戏机制" },
    { value: "optimization", label: "性能优化" },
    { value: "utility", label: "实用辅助" },
    { value: "decoration", label: "装饰建筑" },
    { value: "equipment", label: "装备物品" },
    { value: "food", label: "食物农业" },
    { value: "magic", label: "魔法" },
    { value: "mobs", label: "生物" },
  ],
};

export const MARKET_SORT_OPTIONS = [
  { value: "default", label: "综合排序" },
  { value: "downloads", label: "最多下载" },
  { value: "updated", label: "最近更新" },
  { value: "newest", label: "最新发布" },
  { value: "follows", label: "最多收藏" },
] as const;

export const MARKET_PLACEHOLDERS: Record<Category, string> = {
  mod: "搜索中文名、英文名、拼音首字母或 ID（如 钠 / jxdl / JEI）",
  shader: "搜索光影包名称（如 互补光影 / BSL / Photon）",
  resourcepack: "搜索资源包名称（如 鲜活动画 / 极简材质 / Dark Mode）",
  datapack: "搜索数据包名称（如 泰拉地形 / Terralith / 地牢与酒馆）",
  modpack: "搜索整合包名称（如 极致优化 / Cobblemon / Create）",
};

export const CATEGORY_LABELS_ZH: Record<string, string> = {
  optimization: "性能优化",
  technology: "科技",
  magic: "魔法",
  adventure: "冒险",
  utility: "实用",
  worldgen: "世界生成",
  decoration: "装饰",
  equipment: "装备",
  food: "农业",
  mobs: "生物",
  storage: "存储",
  "game-mechanics": "机制",
  management: "界面",
  social: "联机",
  library: "前置",
  transportation: "交通",
  challenging: "硬核",
  combat: "战斗",
  "kitchen-sink": "综合",
  quests: "任务",
  multiplayer: "多人",
  realistic: "写实",
  "semi-realistic": "半写实",
  "vanilla-like": "原版风",
  fantasy: "幻想",
  cartoon: "卡通",
  potato: "轻量",
  "path-tracing": "光追",
  tweaks: "微调",
  simplistic: "极简",
  gui: "界面",
  models: "3D模型",
  audio: "音效",
  themed: "主题",
};

export function classifyCore(id: string, type: string): CoreFilter {
  if (/craftmine|potato|infinite|or_b|3d_shareware|15w14a|1\.rv-pre1/i.test(id)) return "april";
  if (type.startsWith("old_")) return "old";
  if (type === "snapshot") return "snapshot";
  return "release";
}

export function expectedJavaMajor(mcVersion: string): number {
  const parts = mcVersion.split(".").map((segment) => Number.parseInt(segment, 10));
  if (parts[0] >= 26) return 25;
  if (parts[0] === 1 && parts[1] >= 21) return 21;
  if (parts[0] === 1 && parts[1] === 20 && (parts[2] ?? 0) >= 5) return 21;
  if (parts[0] === 1 && parts[1] >= 18) return 17;
  return 8;
}
