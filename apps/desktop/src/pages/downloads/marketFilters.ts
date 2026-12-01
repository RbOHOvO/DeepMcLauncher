//! Category, source and compatibility filters for the on-demand resource marketplace.
import type { Category } from "./navigation";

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

export const MARKET_SOURCES = [
  { value: "all", label: "全部来源" },
  { value: "modrinth", label: "Modrinth" },
  { value: "curseforge", label: "CurseForge" },
  { value: "bbsmc", label: "BBSMC 中文站" },
] as const;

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
  modpack: "搜索整合包名称（如 香草纪元 / 乌托邦 / 极致优化 / RLCraft）",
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
