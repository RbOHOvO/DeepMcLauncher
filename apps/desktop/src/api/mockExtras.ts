/** 浏览器预览的截图样本、皮肤站解析、Java 匹配、世界元数据、外部目录扫描与更新检查辅助。 */
import { javaMajor, previewError as error, previewInstance as instanceById } from "./mockData";
import type { AppUpdateCheckResult, ExternalMcScanResult, JavaRuntime, SaveSummary } from "./types";

type Params = Record<string, unknown>;

export const mockJava: JavaRuntime[] = [{
  path: "<DataRoot>/shared/java/temurin-21/bin/java", major_version: 21, full_version: "21.0.8",
  arch: "arm64", vendor: "Eclipse Adoptium", managed_by_dmc: true,
}];

export const skinPresets = [
  { name: "LittleSkin", api_url: "https://littleskin.cn/api/yggdrasil" },
  { name: "Blessing Skin", api_url: "https://skin.example.invalid/api/yggdrasil" },
  { name: "Ely.by", api_url: "https://authserver.ely.by" },
];

export function parseSkin(params: Params) {
  try {
    const raw = String(params.shortcut_url ?? params.url ?? "").trim();
    const prefix = "authlib-injector:yggdrasil-server:";
    const url = new URL(raw.startsWith(prefix) ? decodeURIComponent(raw.slice(prefix.length)) : raw);
    if (url.protocol !== "https:" || url.username || url.password) throw Error();
    return {
      api_url: url.href, parsed_url: url.href, discovered: params.discover === true,
      resolved_origin: url.origin, cross_origin_redirect: false, skin_domains: [],
    };
  } catch { throw error("INVALID_PARAMS", "请输入有效的 HTTPS 皮肤站地址。"); }
}

export function javaPlan(mc_version: unknown) {
  const required_major = javaMajor(mc_version);
  const target_arch = required_major === 8 ? "x86_64" : "arm64";
  const existing_match = mockJava.find((row) => row.major_version === required_major && row.arch === target_arch);
  return {
    mc_version,
    plan: {
      required_major, target_arch, requires_rosetta: target_arch === "x86_64", existing_match,
      download_source: existing_match ? undefined : "adoptium_temurin",
    },
    rosetta: { state: "installed", install_command: null },
    installed_count: mockJava.length,
  };
}

export function installJava(params: Params) {
  const major_version = Number(params.major_version ?? params.major);
  const arch = params.arch === "x86_64" || (params.arch === undefined && major_version === 8) ? "x86_64" : "arm64";
  const install_dir = `<DataRoot>/shared/java/temurin-${major_version}-${arch}`;
  const path = `${install_dir}/bin/java`;
  const runtime: JavaRuntime = {
    major_version, arch, path, full_version: `${major_version}.0.1`,
    vendor: "Eclipse Adoptium", managed_by_dmc: true,
  };
  if (!mockJava.some((entry) => entry.path === path)) mockJava.push(runtime);
  return { java_path: path, install_dir, major_version, arch, source: "adoptium_temurin", runtime };
}

const previewShotSvg = (title: string, accent: string, bg: string) =>
  `data:image/svg+xml;utf8,${encodeURIComponent(
    `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 640 360"><rect width="640" height="360" fill="${bg}"/>`
    + `<polygon points="0,280 210,130 390,250 520,165 640,240 640,360 0,360" fill="${accent}" opacity="0.28"/>`
    + `<rect x="44" y="44" width="76" height="76" fill="${accent}"/><rect x="136" y="44" width="22" height="76" fill="#EFECE6" opacity="0.7"/>`
    + `<text x="44" y="318" fill="#EFECE6" font-family="monospace" font-size="22" font-weight="700">${title}</text></svg>`,
  )}`;

const worldThumbSvg = (sky: string, land: string, accent: string) =>
  `data:image/svg+xml;utf8,${encodeURIComponent(
    `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 48 48" shape-rendering="crispEdges">`
    + `<rect width="48" height="48" fill="${sky}"/>`
    + `<rect y="28" width="48" height="20" fill="${land}"/>`
    + `<rect x="6" y="18" width="12" height="12" fill="${accent}"/>`
    + `<rect x="18" y="22" width="10" height="8" fill="#151413" opacity="0.32"/>`
    + `<rect x="32" y="8" width="8" height="8" fill="#F0EAE5"/>`
    + `<rect y="28" width="48" height="3" fill="#4B8E31"/></svg>`,
  )}`;

const PREVIEW_SAVE_META: Record<string, Partial<SaveSummary>> = {
  "工厂与原野": {
    level_name: "机械工坊主世界",
    game_type: 0,
    hardcore: false,
    allow_commands: false,
    seed: "-4182739104829173",
    version_name: "1.21.4",
    icon_data_url: worldThumbSvg("#1E3A5F", "#6B4F35", "#E5931A"),
  },
  "零件试验场": {
    level_name: "红石与齿轮实验室",
    game_type: 1,
    hardcore: false,
    allow_commands: true,
    seed: "884210945172",
    version_name: "1.21.4",
    icon_data_url: worldThumbSvg("#283149", "#4A5568", "#2E5BFF"),
  },
  "光影探索": {
    level_name: "极限孤岛光影之旅",
    game_type: 0,
    hardcore: true,
    allow_commands: false,
    seed: "20261127001948",
    version_name: "1.21.4",
    icon_data_url: worldThumbSvg("#2C1A1D", "#5C4033", "#CC331A"),
  },
};

export function buildPreviewSave(name: string, modified_at: number): SaveSummary {
  const meta = PREVIEW_SAVE_META[name];
  return {
    name,
    rel_path: `saves/${name}`,
    size_bytes: meta ? 15_625_344 : 8_412_672,
    modified_at,
    has_level_dat: true,
    has_session_lock: false,
    level_name: meta?.level_name ?? name,
    game_type: meta?.game_type ?? 0,
    hardcore: meta?.hardcore ?? false,
    allow_commands: meta?.allow_commands ?? false,
    seed: meta?.seed ?? "19482736105",
    version_name: meta?.version_name ?? "1.21.4",
    icon_data_url: meta?.icon_data_url ?? null,
  };
}

export function previewExternalMcVersions(mc_dir: string): ExternalMcScanResult {
  const trimmed = mc_dir.trim();
  if (!trimmed) throw error("INVALID_PARAMS", "请输入外部 .minecraft 目录路径。");
  if (trimmed.includes("<USER_HOME>")) {
    throw error("INVALID_PARAMS", "mc_dir 必须是未脱敏的宿主机路径或 __default__。");
  }
  const displayDir = trimmed === "__default__"
    ? "<USER_HOME>/Library/Application Support/minecraft"
    : trimmed.replace(/^~(?=[\\/]|$)/, "<USER_HOME>");
  return {
    mc_dir: displayDir,
    versions: [
      {
        version_id: "1.21.4-Fabric-0.16.14",
        mc_version: "1.21.4",
        loader: "fabric",
        loader_version: "0.16.14",
        isolated: true,
        mods_count: 18,
        saves_count: 3,
        has_config: true,
        has_resourcepacks: true,
        has_shaderpacks: true,
      },
      {
        version_id: "1.20.1-Forge-47.4.0",
        mc_version: "1.20.1",
        loader: "forge",
        loader_version: "47.4.0",
        isolated: true,
        mods_count: 42,
        saves_count: 2,
        has_config: true,
        has_resourcepacks: false,
        has_shaderpacks: true,
      },
      {
        version_id: "1.21.4",
        mc_version: "1.21.4",
        loader: "vanilla",
        loader_version: "",
        isolated: false,
        mods_count: 0,
        saves_count: 1,
        has_config: false,
        has_resourcepacks: true,
        has_shaderpacks: false,
      },
    ],
  };
}

export function previewCheckUpdate(feedUrl: string | undefined, deferredByRunningGame: boolean): AppUpdateCheckResult {
  const custom = feedUrl?.trim();
  const releaseUrl = custom
    ? `${new URL(custom).origin}/releases/v0.2.0`
    : "https://github.com/DeepMinecraft/DeepMinecraft/releases/tag/v0.2.0";
  return {
    current_version: "0.1.0",
    latest_version: "0.2.0",
    update_available: true,
    published_at: "2026-11-27T12:00:00Z",
    changelog: [
      "- 世界存档支持图标缩略图、游戏模式/极限标签与一键复制种子",
      "- 支持全窗口拖入 .jar / .zip 到当前版本并一键导出 Markdown 模组清单",
      "- 新增外部 .minecraft 迁移、核心核验修复、桌面快捷方式与离线本地皮肤",
    ].join("\n"),
    download_url: releaseUrl,
    sha256: "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
    release_page_url: releaseUrl,
    deferred_by_running_game: deferredByRunningGame,
    source: custom ? "custom_feed" : "github_releases",
  };
}

const mockShots = new Map([
  ["01", [
    {
      file_name: "2026-11-26_14.22.10.png", size_bytes: 1_842_000, modified_at: 1795674130,
      data: previewShotSvg("CREATE WORKSHOP · 1920x1080", "#2E5BFF", "#12151E"),
    },
    {
      file_name: "2026-11-25_21.08.44.png", size_bytes: 2_190_500, modified_at: 1795612124,
      data: previewShotSvg("BRASS FOUNDRY · 1920x1080", "#E5931A", "#171411"),
    },
  ]],
]);

export function mockListScreenshots(instanceId: string) {
  instanceById(instanceId);
  return (mockShots.get(instanceId) ?? []).map(({ file_name, size_bytes, modified_at }) => ({
    file_name, rel_path: `screenshots/${file_name}`, size_bytes, modified_at,
  }));
}

export function mockReadScreenshot(instanceId: string, fileName: string): string {
  const item = (mockShots.get(instanceId) ?? []).find((shot) => shot.file_name === fileName);
  if (!item) throw error("NOT_FOUND", "预览截图不存在。");
  return item.data;
}

export async function mockInspectDroppedModpack(path: string) {
  const fileName = path.trim().split(/[\\/]/).pop() ?? "preview-pack.mrpack";
  const isMrpack = /\.mrpack$/i.test(fileName);
  const name = fileName.replace(/\.(mrpack|zip)$/i, "") || "预览整合包";
  return {
    format: isMrpack ? "modrinth" as const : "curseforge" as const,
    name,
    version: "1.0.0",
    summary: "浏览器预览整合包清单元数据",
    mc_version: "1.21.8",
    loader: "fabric" as const,
    loader_version: "0.16.14",
    remote_file_count: isMrpack ? 18 : 0,
    override_file_count: 12,
    skipped_curseforge_files: 0,
  };
}

export function previewMissingDepsPlan(mods: readonly { file_name: string; enabled: boolean }[]) {
  const needsFabricApi = mods.some((m) => m.enabled && m.file_name === "create.jar")
    && !mods.some((m) => m.enabled && m.file_name.startsWith("fabric-api"));
  const needsRenderChoice = mods.some((m) => m.enabled && m.file_name === "preview-local.jar")
    && !mods.some((m) => m.enabled && /^(embeddium|rubidium|sodium)/i.test(m.file_name));
  return {
    ready_to_install: needsFabricApi ? [{
      mod_id: "fabric-api",
      required_range: ">=0.100.0",
      candidate: { slug: "fabric-api", mod_ids: ["fabric-api"], version: { id: "ver_fapi", project_id: "P7dR8mSH", version_number: "0.115.0+1.21.1" } },
      file: { filename: "fabric-api.jar", url: "https://cdn.modrinth.com/data/P7dR8mSH/fabric-api.jar", primary: true, size: 2_097_152, hashes: { sha1: "0".repeat(40) } },
    }] : [],
    ambiguous_or_unverified: needsRenderChoice ? [{
      mod_id: "rubidium",
      reason: "存在多种可选前置，请按需任选其一安装",
      alternatives: ["embeddium", "sodium"],
      candidates: [
        { slug: "embeddium", mod_ids: ["embeddium"], version: { id: "ver_emb", project_id: "sk9rgfiA", version_number: "0.3.31+mc1.20.1" } },
        { slug: "sodium", mod_ids: ["sodium"], version: { id: "ver_sod", project_id: "AANobbMI", version_number: "0.5.11+mc1.20.1" } },
      ],
    }] : [],
    skipped_virtual: [],
  };
}

export function previewInspectMods(mods: readonly { file_name: string; enabled: boolean }[]) {
  const missingFabricApi = mods.some((m) => m.enabled && m.file_name === "create.jar")
    && !mods.some((m) => m.enabled && m.file_name.startsWith("fabric-api"));
  const missingRenderChoice = mods.some((m) => m.enabled && m.file_name === "preview-local.jar")
    && !mods.some((m) => m.enabled && /^(embeddium|rubidium|sodium)/i.test(m.file_name));
  const anomalies = [
    ...(missingFabricApi ? [{
      kind: "MISSING_DEPENDENCY" as const,
      target_mod_id: "fabric-api",
      is_virtual_env: false,
      required_by: [{ mod_id: "create", version: "6.0.0", source: { file_name: "create.jar", nested_entries: [] }, is_virtual: false }],
      required_ranges: [">=0.100.0"],
      intersected_range: ">=0.100.0",
    }] : []),
    ...(missingRenderChoice ? [{
      kind: "MISSING_DEPENDENCY" as const,
      target_mod_id: "rubidium",
      is_virtual_env: false,
      required_by: [{ mod_id: "oculus_addon", version: "1.4.2", source: { file_name: "preview-local.jar", nested_entries: [] }, is_virtual: false }],
      required_ranges: ["[0.7,)"],
      intersected_range: "[0.7,)",
      alternatives: ["embeddium", "sodium"],
    }] : []),
  ];
  return {
    anomalies,
    unknown_jars: [],
    summary: { outer_jar_count: mods.length, active_mod_count: mods.filter(({ enabled }) => enabled).length, error_count: anomalies.length, unknown_count: 0 },
    outer_jars: mods.map((item) => ({ source: { file_name: item.file_name, nested_entries: [] }, mods: [], nested: [], enabled: item.enabled })),
  };
}
