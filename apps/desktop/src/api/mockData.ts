/** 浏览器预览的版本、资源市场、快照与工作区样本和内存操作。 */
import type { DmcError, ErrorCode, InstanceRecord, LoaderKind, ZhModSearchHit } from "./types";

const updated_at = "2026-01-01T00:00:00Z";

const instanceSpecs = [
  ["01", "机械动力 · 工业纪元", "1.21.4", "fabric", "0.16", 6144],
  ["02", "原版纯净 · 光影探索", "1.21.4", "vanilla", "", 4096],
  ["03", "测试整合包 · 故障演练", "1.21.1", "fabric", "0.16", 8192],
  ["04", "光影建筑 · 叙事工坊", "1.20.1", "forge", "47", 5120],
] as const;

export const mockInstances: InstanceRecord[] = instanceSpecs.map(
  ([id, name, mc_version, loader, loader_version, max_memory_mb]) => ({
    id, name, schema_version: 1, group: "", starred: id === "01", icon: "", mutation_rev: 0,
    created_at: updated_at, game: { mc_version, loader, loader_version },
    runtime: {
      java_mode: "auto", java_path: "", memory_mode: "fixed", max_memory_mb, extra_jvm_args: [],
      window_width: 1280, window_height: 720, fullscreen: false, window_title: "",
      quick_play_server: "", launcher_behavior: "minimize",
    },
    account: { override_account_id: "" }, hooks: { pre_launch: "", post_exit: "" },
    stats: { play_time_sec: 0 },
  }),
);

export const mockDictionary: ZhModSearchHit[] = [
  { modrinth_slug: "create", en_name: "Create", zh_name: "机械动力", aliases: "jxdl jixiedongli" },
  { modrinth_slug: "sodium", en_name: "Sodium", zh_name: "钠", aliases: "na" },
  { modrinth_slug: "fabric-api", en_name: "Fabric API", zh_name: "Fabric API", aliases: "前置" },
].map((hit) => ({ ...hit, curseforge_id: null, mcmod_id: null, updated_at, score: 0 }));
type Params = Record<string, unknown>;
const now = () => Math.floor(Date.now() / 1000);
export function previewError(code: ErrorCode, message: string): DmcError {
  return { code, message, retryable: false };
}

export function previewInstance(id: unknown) {
  const row = mockInstances.find((instance) => instance.id === id);
  if (!row) throw previewError("NOT_FOUND", "指定版本不存在。");
  return row;
}
export function javaMajor(version: unknown) {
  const [major, minor, patch] = String(version).split(".").map(Number);
  if (major >= 26) return 25;
  if (major === 1 && (minor > 20 || minor === 20 && patch >= 5)) return 21;
  if (major === 1 && minor >= 18) return 17;
  return major === 1 && minor === 17 ? 16 : 8;
}
function searchZh(p: Params) {
  const query = String(p.query ?? "").trim().toLowerCase();
  const limit = typeof p.limit === "number" ? Math.max(0, p.limit) : 20;
  return query ? mockDictionary.filter((hit) => [hit.en_name, hit.zh_name, hit.aliases]
    .some((item) => item.toLowerCase().includes(query))).slice(0, limit) : [];
}
const releases = ["26.1", "1.21.4", "1.21.1", "1.20.1", "1.18.2", "1.12.2", "1.8.9"];
const versions = [...releases.map((id) => ({ id, type: "release" })), { id: "25w09a", type: "snapshot" }, { id: "b1.7.3", type: "old_beta" }]
  .map((entry, index) => ({ ...entry, releaseTime: new Date(Date.UTC(2026 - index, 2, 5)).toISOString(),
    time: updated_at, url: "", sha1: "", complianceLevel: 1 }));
const loaderVersions = { fabric: ["0.16.14", "0.16.13"], neoforge: ["21.4.147"], forge: ["54.1.0", "47.4.0"], quilt: ["0.29.1"] };
const previewProjects: readonly [string, string, string, string, string[], number, number, string, number | null][] = [
  ["sodium", "钠 (Sodium)", "na sodium 渲染优化", "mod", ["optimization"], 256_740_000, 43_107, "2026-11-16", 2785],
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
const projects = previewProjects.map(([slug, title, keywords, project_type, display_categories, downloads, follows, date_modified, mcmodId]) => ({
  slug, project_id: slug, title, keywords, project_type, display_categories, downloads, follows, date_modified,
  versions: ["1.20.1", "1.21.1", "1.21.4"], description: `${title} · 浏览器预览资源`, icon_url: null,
  mcmod_url: mcmodId ? `https://www.mcmod.cn/class/${mcmodId}.html` : null,
}));
function getProject(id: unknown) {
  const item = projects.find((project) => project.slug === id);
  if (!item) throw previewError("NOT_FOUND", "预览资源不存在。");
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
const modFile = (file_name: string, enabled = true) => {
  const base = file_name.replace(/\.disabled$/i, "");
  const meta = previewModMeta[base];
  return {
    file_name, rel_path: `mods/${file_name}`, enabled,
    size_bytes: 2_154_496, sha256: "0".repeat(64), sha1: "0".repeat(40), sha512: "0".repeat(128), modified_at: now(),
    ...meta,
  };
};
const modsByInstance = new Map([["01", [modFile("create.jar"), modFile("sodium.jar.disabled", false)]],
  ["03", [modFile("create.jar")]], ["04", [modFile("preview-local.jar")]]]);
const workspaces = new Map<string, Map<string, string>>();
const saves = new Map<string, string[]>([["01", ["工厂与原野", "零件试验场"]], ["02", ["光影探索"]]]);
const backups = new Set<string>();
const snapshots = new Map<string, ReturnType<typeof captureSnapshot>[]>();
const trash = [{
  id: "trash-preview-local", blob_filename: "preview-local.jar", sha256: "0".repeat(64), original_instance_id: "01",
  original_rel_path: "mods/旧工坊.jar", size_bytes: 12 * 2 ** 20, has_remote_source: false, created_at: now() - 21 * 86400,
}, {
  id: "trash-preview-remote", blob_filename: "preview-remote.jar", sha256: "1".repeat(64), original_instance_id: "01",
  original_rel_path: "mods/旧兼容包.jar", size_bytes: 8 * 2 ** 20, has_remote_source: true, created_at: now() - 21 * 86400,
}];
const maxBytes = 2 ** 31;
const maxAge = 14 * 86400;
export const trashBytes = () => trash.reduce((sum, item) => sum + item.size_bytes, 0);

function captureSnapshot(instance: InstanceRecord, op_kind: string) {
  const mods = structuredClone(modsByInstance.get(instance.id) ?? []);
  return { config: structuredClone(instance), mods, summary: { snapshot_id: `snap_${crypto.randomUUID()}`,
    created_at: now(), base_rev: instance.mutation_rev, op_kind, mods_count: mods.length, config_files_count: 1 } };
}

function saveSnapshot(instance: InstanceRecord, kind: string) {
  const entry = captureSnapshot(instance, kind);
  snapshots.set(instance.id, [entry, ...(snapshots.get(instance.id) ?? [])]);
  return entry.summary;
}
function saveRow(name: string) {
  return { name, rel_path: `saves/${name}`, size_bytes: 15_625_344, modified_at: now(), has_level_dat: true, has_session_lock: false };
}

function workspace(command: string, instance: InstanceRecord, p: Params) {
  const path = String(p.rel_path ?? p.path ?? "").replace(/\/$/, "");
  const allowed = /^(config|defaultconfigs|mods|kubejs|datapacks|resourcepacks|shaderpacks|screenshots)(\/[^\\/:]+)*$/i;
  if ((!allowed.test(path) && !/^(?:options\.txt|\.dmc\/PROJECT\.md)$/i.test(path))
    || path.split("/").some((part) => part === "." || part === "..")) {
    throw previewError("SANDBOX_VIOLATION", "此路径位于版本工作区之外。");
  }
  const files = workspaces.get(instance.id) ?? new Map(Object.entries(instance.id === "01" ? {
    ".dmc/PROJECT.md": "# 工坊记录\n\n首次启动前核对 Fabric API 和 Java 21。", "config/工坊.txt": "Java 21\n",
    "resourcepacks/vanilla-preview.zip": "", "shaderpacks/clear-preview.zip": "",
  } : {}));
  workspaces.set(instance.id, files);
  const startsAt = `${path}/`;
  const current = files.get(path);
  switch (command) {
    case "workspace.list": {
      const entries = new Map<string, boolean>();
      for (const file of files.keys()) {
        if (!file.startsWith(startsAt)) continue;
        const [name, subdir] = file.slice(startsAt.length).split("/");
        entries.set(startsAt + name, subdir !== undefined);
      }
      return [...entries].map(([rel_path, is_dir]) => ({ rel_path, is_dir }));
    }
    case "workspace.search": {
      const query = String(p.query ?? "");
      const match = (line: string) => p.case_insensitive ? line.toLowerCase().includes(query.toLowerCase()) : line.includes(query);
      return [...files].filter(([name]) => name === path || name.startsWith(startsAt))
        .flatMap(([rel_path, text]) => text.split("\n").flatMap((line, index) =>
          match(line) ? [{ rel_path, line_number: index + 1, text: line }] : [])).slice(0, Number(p.max_hits ?? 200));
    }
    case "workspace.read": {
      if (current === undefined) throw previewError("NOT_FOUND", "文件不存在。");
      const start = Number(p.offset_line ?? 0);
      return current.split("\n").slice(start, start + Number(p.limit_lines ?? 200)).join("\n").slice(0, Number(p.max_bytes ?? 32_768));
    }
    case "workspace.write": files.set(path, String(p.text ?? "")); return null;
    case "workspace.delete":
      if (!files.delete(path)) throw previewError("NOT_FOUND", "文件不存在。");
      return null;
    case "workspace.edit": {
      const old = String(p.old ?? "");
      if (!old || current?.split(old).length !== 2) throw previewError("CONFLICT", "需要恰好一处匹配文本。");
      files.set(path, current.replace(old, () => String(p.new ?? "")));
      return null;
    }
    default: throw previewError("NOT_FOUND", "未知工作区命令。");
  }
}
const cloneInstances = new Map<string, { sourceId: string; config: InstanceRecord }>();
interface PreviewActions {
  approve: (command: string, target: string, risk: string) => Promise<void>;
  writable: (id: string) => void;
  progress: (label: string, files: number) => Promise<{ downloaded_files: number; downloaded_bytes: number }>;
}
export async function previewCoreCall(command: string, p: Params, actions: PreviewActions): Promise<unknown> {
  switch (command) {
    case "content.search_zh": return searchZh(p);
    case "content.search": {
      const query = String(p.query ?? "").trim().toLowerCase();
      const category = typeof p.category === "string" && p.category.trim() ? p.category.trim() : undefined;
      const sort = typeof p.sort === "string" ? p.sort : "default";
      const offset = Math.max(0, Number(p.offset ?? 0));
      const limit = Math.max(1, Number(p.limit ?? 20));
      const hideLibrary = p.project_type === "mod" && !query && !category && (sort === "default" || sort === "relevance");
      const filtered = projects.filter((item) => (!p.project_type || item.project_type === p.project_type)
        && (!category || item.display_categories.includes(category))
        && (!hideLibrary || !item.display_categories.includes("library"))
        && (!query || `${item.title} ${item.slug} ${item.keywords}`.toLowerCase().includes(query)));
      if (sort === "downloads") filtered.sort((a, b) => b.downloads - a.downloads);
      else if (sort === "updated" || sort === "newest") filtered.sort((a, b) => b.date_modified.localeCompare(a.date_modified));
      else filtered.sort((a, b) => b.follows - a.follows);
      return {
        hits: filtered.slice(offset, offset + limit),
        local_hits: !p.project_type || p.project_type === "mod" || p.project_type === "datapack" ? searchZh(p) : [],
        offline: false, total_hits: filtered.length, offset, limit,
      };
    }
    case "content.get_project": {
      const item = getProject(p.id_or_slug ?? p.project_id ?? p.slug);
      return { ...item, id: item.project_id, display_title: item.title, title: item.title };
    }
    case "content.list_versions": {
      const item = getProject(p.id_or_slug ?? p.project_id ?? p.slug);
      const loaders = item.project_type === "mod" ? ["fabric", "neoforge", "forge", "quilt"] : ["minecraft"];
      if (Array.isArray(p.loaders) && p.loaders.length && !loaders.some((loader) => (p.loaders as unknown[]).includes(loader))) return [];
      const game_versions = releases.filter((id) => !Array.isArray(p.game_versions) || !p.game_versions.length || p.game_versions.includes(id));
      return game_versions.length ? [{ id: `${item.slug}-preview-v1`, project_id: item.project_id,
        version_number: "1.0.0-preview", date_published: updated_at, loaders, game_versions, files: [] }] : [];
    }
    case "mc.list_versions": return { latest: { release: "26.1", snapshot: "25w09a" },
      versions: versions.filter((item) => p.include_snapshots || item.type === "release") };
    case "mc.list_loader_versions": {
      const set = loaderVersions[p.loader as keyof typeof loaderVersions] ?? [String(p.mc_version)];
      return set.map((version) => ({ version, mc_version: p.mc_version, stable: true, released_at: updated_at }));
    }
    case "trash.list": return { entries: trash, total_bytes: trashBytes(), max_bytes: maxBytes, max_age_secs: maxAge };
    case "trash.evict": {
      const before = trashBytes();
      let evicted_entries = 0;
      let remaining_bytes = before;
      for (const row of [...trash].sort((a, b) => a.created_at - b.created_at)) {
        if (!row.has_remote_source || (remaining_bytes <= Number(p.max_bytes ?? maxBytes) && now() - row.created_at <= Number(p.max_age_secs ?? maxAge))) continue;
        trash.splice(trash.indexOf(row), 1);
        remaining_bytes -= row.size_bytes;
        evicted_entries++;
      }
      return { evicted_entries, evicted_bytes: before - remaining_bytes, remaining_bytes };
    }
    case "instance.create": {
      const seed = structuredClone(mockInstances[0]);
      const candidate = typeof p.config === "object" && p.config !== null ? p.config as Partial<InstanceRecord> : p;
      const id = String(candidate.id ?? "").trim();
      if (!id || mockInstances.some((item) => item.id === id)) throw previewError("CONFLICT", "版本 ID 为空或已存在。");
      const created: InstanceRecord = { ...seed, id, name: String(candidate.name ?? ""), mutation_rev: 0,
        starred: candidate.starred === true, created_at: new Date().toISOString(), stats: { play_time_sec: 0 },
        game: candidate.game as InstanceRecord["game"] | undefined ?? {
          mc_version: String(p.mc_version), loader: (p.loader ?? "vanilla") as LoaderKind, loader_version: String(p.loader_version ?? ""),
        } };
      mockInstances.push(created);
      return created;
    }
    case "instance.import": {
      const archive = String(p.archive_path ?? p.path ?? "").trim();
      if (!archive) throw previewError("INVALID_PARAMS", "archive_path 不能为空。");
      await actions.approve(command, archive, "读取本地整合包文件并创建全新独立版本。");
      const fileName = archive.split(/[\\/]/).pop() ?? "导入整合包.mrpack";
      const isMrpack = /\.mrpack$/i.test(fileName);
      const name = String(p.name ?? "").trim() || fileName.replace(/\.(mrpack|zip)$/i, "");
      const id = `mc_${crypto.randomUUID()}`;
      await actions.progress("instance.import", isMrpack ? 18 : 6);
      const seed = structuredClone(mockInstances[0]);
      const created: InstanceRecord = {
        ...seed, id, name, mutation_rev: 0, starred: false, created_at: new Date().toISOString(),
        stats: { play_time_sec: 0 },
        game: { mc_version: "1.21.8", loader: "fabric", loader_version: "0.16.14" },
      };
      mockInstances.push(created);
      modsByInstance.set(id, [modFile("fabric-api.jar"), modFile("sodium.jar")]);
      return {
        instance_id: id, name, format: isMrpack ? "modrinth" : "curseforge",
        mc_version: "1.21.8", loader: "fabric", loader_version: "0.16.14",
        extracted_files: 12, downloaded_pack_files: isMrpack ? 18 : 0, downloaded_core_files: 24,
        skipped_curseforge_files: 0, required_java_major: 21,
      };
    }
  }
  if (!/^(instance|mc|jar|mod|snapshot|saves|crash|workspace|log)\./.test(command)) {
    throw previewError("NOT_FOUND", "此命令在浏览器预览中不可用。");
  }
  const cloneId = String(p.clone_id ?? "");
  const clone = cloneId ? cloneInstances.get(cloneId) : undefined;
  const source = previewInstance(p.instance_id ?? p.id ?? clone?.sourceId);
  if (cloneId && clone?.sourceId !== source.id) throw previewError("NOT_FOUND", "指定隔离副本不存在。");
  const instance = clone && /^(mod|workspace|jar)\./.test(command) ? clone.config : source;
  const id = instance.id;
  const mods = modsByInstance.get(id) ?? [];
  const worldNames = saves.get(id) ?? [];
  const snap = () => (snapshots.get(id) ?? []).find(({ summary }) => summary.snapshot_id === p.snapshot_id);
  const modify = async (operation: string, fn: () => void) => {
    actions.writable(id);
    const { snapshot_id } = saveSnapshot(instance, operation);
    const base_rev = instance.mutation_rev;
    fn();
    return { snapshot_id, base_rev, mutation_rev: ++instance.mutation_rev };
  };

  if (command.startsWith("workspace.")) return workspace(command, instance, p);
  switch (command) {
    case "instance.update": {
      if (p.mutation_rev !== undefined && p.mutation_rev !== instance.mutation_rev) throw previewError("CLONE_BASE_CONFLICT", "版本修订号已变更。");
      await modify("instance.update", () => {
        for (const field of ["name", "group", "starred", "icon", "game", "runtime", "account", "hooks"] as const) {
          if (p[field] !== undefined) Object.assign(instance, { [field]: structuredClone(p[field]) });
        }
      });
      return instance;
    }
    case "instance.delete":
      await actions.approve(command, instance.name, "永久删除正式版本及其存档。");
      actions.writable(id);
      mockInstances.splice(mockInstances.indexOf(instance), 1); return null;
    case "instance.clone": {
      const clone_id = `clone_${crypto.randomUUID()}`;
      const config = { ...structuredClone(instance), id: clone_id, hooks: { pre_launch: "", post_exit: "" } };
      cloneInstances.set(clone_id, { sourceId: id, config });
      modsByInstance.set(clone_id, structuredClone(mods));
      return { schema_version: 1, clone_id, source_instance_id: id, base_mutation_rev: instance.mutation_rev,
        created_at: now(), copy_strategy: "independent_copy", baseline_fingerprints: {}, trial_verified: false };
    }
    case "instance.diff_clone": return { clone_id: cloneId, source_instance_id: id, entries: [], trial_verified: false,
      base_mutation_rev: instance.mutation_rev, current_formal_rev: instance.mutation_rev, has_conflicts: false,
      verification_status: "not_trial_verified", warning_zh: "副本尚未试启动。" };
    case "instance.apply_clone":
    case "instance.discard_clone":
      cloneInstances.delete(cloneId);
      modsByInstance.delete(cloneId); workspaces.delete(cloneId); snapshots.delete(cloneId);
      return null;
    case "mc.install_instance": return { ...instance.game, instance_id: id, required_java_major: javaMajor(instance.game.mc_version),
      recommended_companion_mods: [], ...await actions.progress(instance.name, 24) };
    case "mc.export_script":
      if (p.output_path) await actions.approve(command, String(p.output_path), "导出启动脚本到宿主机路径。");
      return { instance_id: id, platform: p.platform ?? "posix_sh", script: "#!/bin/sh\n# 浏览器预览\necho DeepMinecraft", output_path: p.output_path ?? null };
    case "mod.list": return mods;
    case "mod.plan_missing_deps": return { ready_to_install: [], ambiguous_or_unverified: mods.some((item) => item.file_name === "create.jar")
      ? [{ mod_id: "fabric-api", reason: "请核对当前加载器的兼容前置。" }] : [], skipped_virtual: [] };
    case "mod.plan_updates": return { updatable: [], up_to_date: mods.map(({ file_name }) => file_name), needs_manual_selection: [], unmatched_local: [] };
    case "mod.batch_update":
    case "mod.install_missing_deps": return { mutation_rev: instance.mutation_rev, installed: [], skipped: [] };
    case "mod.install": return modify(command, () => {
      const name = String(p.file_name ?? `${String(p.project_id_or_slug ?? "preview-mod")}.jar`);
      modsByInstance.set(id, [...mods.filter((item) => item.file_name !== name), modFile(name)]);
    });
    case "mod.remove":
    case "mod.toggle": {
      const item = mods.find(({ file_name }) => file_name === p.file_name);
      if (!item) throw previewError("NOT_FOUND", "模组文件不存在。");
      return modify(command, () => {
        const rest = mods.filter((entry) => entry !== item);
        if (command === "mod.toggle") {
          const name = item.file_name.replace(/\.disabled$/, "") + (p.enable === true ? "" : ".disabled");
          rest.push(modFile(name, p.enable === true));
        } else {
          const entryId = crypto.randomUUID();
          trash.push({ id: entryId, blob_filename: `${entryId}.jar`, sha256: item.sha256, original_instance_id: id,
            original_rel_path: item.rel_path, size_bytes: item.size_bytes, has_remote_source: false, created_at: now() });
        }
        modsByInstance.set(id, rest);
      });
    }
    case "jar.inspect": return { anomalies: [], unknown_jars: [], summary: { outer_jar_count: mods.length,
      active_mod_count: mods.filter(({ enabled }) => enabled).length, error_count: 0, unknown_count: 0 },
      outer_jars: mods.map((item) => ({ source: { file_name: item.file_name, nested_entries: [] },
        mods: [], nested: [], enabled: item.enabled })) };
    case "snapshot.list": return (snapshots.get(id) ?? []).map(({ summary }) => summary);
    case "snapshot.create": return saveSnapshot(instance, "manual_snapshot");
    case "snapshot.delete": {
      actions.writable(id);
      const list = snapshots.get(id) ?? [];
      const index = list.findIndex(({ summary }) => summary.snapshot_id === p.snapshot_id);
      if (index < 0) throw previewError("NOT_FOUND", "指定快照不存在。");
      list.splice(index, 1);
      snapshots.set(id, list);
      return null;
    }
    case "snapshot.preflight":
      if (!snap()) throw previewError("NOT_FOUND", "指定快照不存在。");
      return { snapshot_id: p.snapshot_id, missing_local_files: [], restorable_from_trash: [], downloadable_from_remote: [], config_files_count: 1 };
    case "snapshot.recover_pending_op": return "NoPendingOp";
    case "snapshot.rollback": {
      const saved = snap();
      if (!saved) throw previewError("NOT_FOUND", "指定快照不存在。");
      return modify(command, () => {
        const rev = instance.mutation_rev;
        Object.assign(instance, structuredClone(saved.config), { mutation_rev: rev });
        modsByInstance.set(id, structuredClone(saved.mods));
      });
    }
    case "saves.list": return worldNames.map(saveRow);
    case "saves.backup": {
      const name = String(p.save_name);
      if (!worldNames.includes(name)) throw previewError("NOT_FOUND", "指定存档不存在。");
      const file_name = `preview-${name}-${Date.now()}.zip`;
      backups.add(file_name);
      return { save_name: name, backup_path: `<DataRoot>/backups/${file_name}`, file_name, size_bytes: 1_215_520 };
    }
    case "saves.delete":
    case "saves.restore": {
      const name = String(p.target_save_name ?? p.save_name);
      await actions.approve(command, name, command === "saves.delete" ? "永久删除正式存档。" : "从备份恢复正式存档。");
      actions.writable(id);
      if (command === "saves.restore" && !backups.has(String(p.backup_zip_path).split(/[\\/]/).at(-1) ?? "")) {
        throw previewError("NOT_FOUND", "预览备份文件不存在。");
      }
      saves.set(id, command === "saves.delete" ? worldNames.filter((item) => item !== name) : [...new Set([...worldNames, name])]);
      return null;
    }
    case "crash.analyze": return { exit_code: id === "03" ? 1 : null, suspect_mods: [], ai_handoff_recommended: false,
      summary_zh: id === "03" ? "预览诊断：模组前置缺失。" : "未发现已知崩溃信号。", findings: id === "03" ? [{
        rule_id: "missing_dependency", title: "缺少依赖", summary_zh: "Fabric API 未找到。", detail_zh: "请检查前置版本是否匹配。",
        evidence: ["[ERROR] Fabric API missing"], suggested_actions: [{ label_zh: "体检已安装模组" }],
      }] : [] };
    case "crash.export_bundle":
      await actions.approve(command, String(p.output_zip_path), "将脱敏崩溃包写到指定路径。");
      return { output_zip_path: p.output_zip_path, file_count: 3 };
    case "log.read": return { instance_id: id, run_id: p.run_id ?? null, state: null,
      lines: ["[INFO] DeepMinecraft 浏览器预览", "[INFO] Java 与加载器元数据读取完成。"] };
    default: throw previewError("NOT_FOUND", "此命令在浏览器预览中不可用。");
  }
}
