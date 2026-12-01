/** 浏览器预览的市场项目、中文词典、核心版本列表与模组元数据样本。 */
import type { DmcError, ErrorCode, ZhModSearchHit } from "./types";

export const PREVIEW_UPDATED_AT = "2026-01-01T00:00:00Z";

export const mockDictionary: ZhModSearchHit[] = [
  { modrinth_slug: "create", en_name: "Create", zh_name: "机械动力", aliases: "jxdl jixiedongli" },
  { modrinth_slug: "sodium", en_name: "Sodium", zh_name: "钠", aliases: "na" },
  { modrinth_slug: "fabric-api", en_name: "Fabric API", zh_name: "Fabric API", aliases: "前置" },
].map((hit) => ({ ...hit, curseforge_id: null, mcmod_id: null, updated_at: PREVIEW_UPDATED_AT, score: 0 }));

export function searchZh(p: Record<string, unknown>) {
  const query = String(p.query ?? "").trim().toLowerCase();
  const limit = typeof p.limit === "number" ? Math.max(0, p.limit) : 20;
  return query ? mockDictionary.filter((hit) => [hit.en_name, hit.zh_name, hit.aliases]
    .some((item) => item.toLowerCase().includes(query))).slice(0, limit) : [];
}

export const previewReleases = ["26.1", "1.21.4", "1.21.1", "1.20.1", "1.18.2", "1.12.2", "1.8.9"];

export const previewVersions = [
  ...previewReleases.map((id) => ({ id, type: "release" })),
  { id: "25w09a", type: "snapshot" },
  { id: "b1.7.3", type: "old_beta" },
].map((entry, index) => ({
  ...entry,
  releaseTime: new Date(Date.UTC(2026 - index, 2, 5)).toISOString(),
  time: PREVIEW_UPDATED_AT,
  url: "",
  sha1: "",
  complianceLevel: 1,
}));

export const previewLoaderVersions = {
  fabric: ["0.16.14", "0.16.13"],
  neoforge: ["21.4.147"],
  forge: ["54.1.0", "47.4.0"],
  quilt: ["0.29.1"],
};

const rawProjects: readonly [
  string, string, string, string, string[], number, number, string, number | null, ("modrinth" | "curseforge")?,
][] = [
  ["sodium", "钠 (Sodium)", "na sodium 渲染优化", "mod", ["optimization"], 256_740_000, 43_107, "2026-11-16", 2785],
  ["cf:394468", "钠 (Sodium)", "na sodium curseforge 渲染优化", "mod", ["optimization"], 167_143_203, 18_420, "2026-11-25", 2785, "curseforge"],
  ["cf:328085", "机械动力 (Create)", "jxdl create curseforge 齿轮 科技", "mod", ["technology", "decoration"], 124_800_000, 15_200, "2026-11-22", 2021, "curseforge"],
  ["cf:238222", "JEI 物品管理器 (JEI)", "wpglq jei curseforge 合成表", "mod", ["utility"], 412_500_000, 29_100, "2026-11-21", 459, "curseforge"],
  ["iris", "虹膜光影 (Iris Shaders)", "hmgy iris 光影", "mod", ["optimization", "decoration"], 197_717_000, 30_955, "2026-11-15", 3697],
  ["modmenu", "模组菜单 (Mod Menu)", "mzcd modmenu", "mod", ["utility"], 163_974_000, 28_385, "2026-11-14", 1675],
  ["lithium", "锂 (Lithium)", "li lithium 逻辑优化", "mod", ["optimization"], 146_519_000, 24_466, "2026-11-12", 2292],
  ["xaeros-minimap", "Xaero 的小地图 (Xaero's Minimap)", "xdt 小地图", "mod", ["adventure", "utility"], 122_216_000, 19_577, "2026-11-10", 1701],
  ["appleskin", "苹果皮 (AppleSkin)", "pgp 饱食度", "mod", ["food", "utility"], 100_679_000, 18_913, "2026-11-08", 744],
  ["entityculling", "实体渲染优化 (Entity Culling)", "strryh 实体剔除", "mod", ["optimization"], 192_845_000, 18_402, "2026-11-11", 3629],
  ["continuity", "连接纹理 (Continuity)", "ljwl 玻璃", "mod", ["decoration"], 81_221_000, 17_185, "2026-11-05", 5074],
  ["ferrite-core", "铁氧体核心 (FerriteCore)", "tythx 内存优化", "mod", ["optimization", "utility"], 170_443_000, 17_098, "2026-11-09", 3888],
  ["lambdynamiclights", "动态光源 (LambDynamicLights)", "dtgy 光源", "mod", ["decoration", "utility"], 64_935_000, 15_215, "2026-11-02", 3098],
  ["simple-voice-chat", "简单语音聊天 (Simple Voice Chat)", "yylt 语音", "mod", ["social"], 78_059_000, 14_957, "2026-11-14", 4820],
  ["distanthorizons", "遥远的地平线 (Distant Horizons)", "yydpx lod", "mod", ["optimization", "worldgen"], 38_474_000, 14_914, "2026-11-18", 5736],
  ["xaeros-world-map", "Xaero 的世界地图 (Xaero's World Map)", "sjdt 世界地图", "mod", ["adventure", "utility"], 107_354_000, 14_778, "2026-11-10", 1702],
  ["sodium-extra", "钠：扩展 (Sodium Extra)", "nkz 钠扩展", "mod", ["optimization", "utility"], 108_957_000, 13_990, "2026-11-13", 3701],
  ["3dskinlayers", "3D 皮肤层 (3D Skin Layers)", "3dpfc 立体皮肤", "mod", ["decoration"], 85_946_000, 12_211, "2026-11-01", 4880],
  ["create", "机械动力 (Create)", "jxdl 齿轮 科技", "mod", ["technology", "decoration"], 96_500_000, 12_040, "2026-11-17", 2021],
  ["jei", "JEI 物品管理器 (JEI)", "wpglq jei 合成表", "mod", ["utility"], 112_400_000, 11_800, "2026-11-16", 459],
  ["jade", "玉 (Jade)", "yu 方块信息", "mod", ["utility"], 94_200_000, 11_420, "2026-11-12", 3482],
  ["immediatelyfast", "极速渲染 (ImmediatelyFast)", "jsrr 优化", "mod", ["optimization"], 140_394_000, 11_110, "2026-11-15", 7948],
  ["farmers-delight", "农夫乐事 (Farmer's Delight)", "nfls 农业", "mod", ["food"], 58_300_000, 10_880, "2026-11-04", 2820],
  ["waystones", "传送石碑 (Waystones)", "cssb 传送", "mod", ["adventure", "magic"], 74_100_000, 10_400, "2026-10-29", 1126],
  ["sophisticated-backpacks", "精妙背包 (Sophisticated Backpacks)", "jmbb 背包", "mod", ["storage", "utility"], 67_800_000, 9_950, "2026-10-25", 3452],
  ["mouse-tweaks", "鼠标手势 (Mouse Tweaks)", "sbss 鼠标", "mod", ["utility"], 89_100_000, 9_620, "2026-10-20", 1162],
  ["fabric-api", "Fabric API", "前置 library", "mod", ["library"], 312_000_000, 29_500, "2026-11-18", 3124],
  ["complementary-reimagined", "互补光影 · 重构 (Complementary Reimagined)", "hbgy 光影", "shader", ["semi-realistic", "iris"], 74_037_000, 18_400, "2026-11-18", 8566],
  ["bsl-shaders", "BSL 光影 (BSL Shaders)", "bsl 光影", "shader", ["realistic", "iris", "optifine"], 32_373_000, 14_200, "2026-09-21", 4039],
  ["fresh-animations", "鲜活动画 (Fresh Animations)", "xhdh 动画", "resourcepack", ["models", "tweaks"], 53_036_000, 19_800, "2026-11-01", 5546],
  ["bare-bones", "极简材质 (Bare Bones)", "jjcz 材质", "resourcepack", ["simplistic"], 28_400_000, 11_200, "2026-10-18", 4895],
  ["dungeons-and-taverns", "地牢与酒馆 (Dungeons and Taverns)", "dlyjg 结构 数据包", "datapack", ["adventure", "worldgen"], 22_450_000, 12_900, "2026-11-18", 10437],
  ["terralith", "泰拉地形 (Terralith)", "tldx 地形 数据包", "datapack", ["worldgen"], 25_200_000, 12_500, "2026-09-27", 6278],
  ["tectonic", "板块构造地形 (Tectonic)", "bkgz 地形 数据包", "datapack", ["worldgen", "adventure"], 17_972_000, 9_800, "2026-11-07", 9743],
  ["towns-and-towers", "城镇与高塔 (Towns and Towers)", "czygt 村庄 数据包", "datapack", ["worldgen", "adventure"], 19_067_000, 8_600, "2026-10-27", 7265],
  ["fabulously-optimized", "极致优化整合包 (Fabulously Optimized)", "jzyh fo 整合包", "modpack", ["optimization"], 19_606_000, 16_900, "2026-11-14", 5094],
  ["preview-sky-pack", "云端工坊", "pack 科技 整合包", "modpack", ["technology"], 4_200_000, 3_100, "2026-10-12", null],
];

export const previewCatalogProjects = rawProjects.map(([
  slug, title, keywords, project_type, display_categories, downloads, follows, date_modified, mcmodId, source = "modrinth",
]) => ({
  slug: slug.replace(/^cf:/, ""),
  project_id: slug,
  title,
  keywords,
  project_type,
  display_categories,
  downloads,
  follows,
  date_modified,
  versions: ["1.20.1", "1.21.1", "1.21.4"],
  description: `${title} · 浏览器预览资源`,
  icon_url: null,
  mcmod_url: mcmodId ? `https://www.mcmod.cn/class/${mcmodId}.html` : null,
  source,
  curseforge_id: source === "curseforge" ? Number(slug.replace(/^cf:/, "")) : null,
  website_url: source === "curseforge" ? `https://www.curseforge.com/projects/${slug.replace(/^cf:/, "")}` : null,
  allow_distribution: true,
}));

export function getPreviewProject(id: unknown, makeError: (code: ErrorCode, message: string) => DmcError) {
  const item = previewCatalogProjects.find((project) => project.project_id === id || project.slug === id);
  if (!item) throw makeError("NOT_FOUND", "预览资源不存在。");
  return item;
}

const previewModMeta: Record<string, {
  mod_id: string; display_name: string; version: string;
  description: string; authors: string[]; mcmod_url: string; modrinth_url: string;
}> = {
  "create.jar": {
    mod_id: "create", display_name: "机械动力 (Create)", version: "6.0.2",
    description: "基于齿轮、传动轴与动态结构的工业自动化与美学建筑模组。",
    authors: ["simibubi"], mcmod_url: "https://www.mcmod.cn/class/2021.html", modrinth_url: "https://modrinth.com/mod/create",
  },
  "sodium.jar": {
    mod_id: "sodium", display_name: "钠 (Sodium)", version: "0.7.3",
    description: "现代高性能渲染引擎优化，大幅提升帧率并降低微卡顿。",
    authors: ["JellySquid"], mcmod_url: "https://www.mcmod.cn/class/2785.html", modrinth_url: "https://modrinth.com/mod/sodium",
  },
  "iris.jar": {
    mod_id: "iris", display_name: "虹膜光影 (Iris)", version: "1.9.6",
    description: "现代开源光影加载器，完整兼容 Sodium 与主流光影包。",
    authors: ["coderbot", "IMS212"], mcmod_url: "https://www.mcmod.cn/class/3697.html", modrinth_url: "https://modrinth.com/mod/iris",
  },
  "fabric-api.jar": {
    mod_id: "fabric-api", display_name: "Fabric API", version: "0.136.1",
    description: "Fabric 模组生态核心基础钩子与通用前置库。",
    authors: ["FabricMC"], mcmod_url: "https://www.mcmod.cn/class/3124.html", modrinth_url: "https://modrinth.com/mod/fabric-api",
  },
};

export function createPreviewModFile(file_name: string, modified_at: number, enabled = true) {
  const base = file_name.replace(/\.disabled$/i, "");
  const meta = previewModMeta[base];
  return {
    file_name,
    rel_path: `mods/${file_name}`,
    enabled,
    size_bytes: 2_154_496,
    sha256: "0".repeat(64),
    sha1: "0".repeat(40),
    sha512: "0".repeat(128),
    modified_at,
    ...meta,
  };
}
