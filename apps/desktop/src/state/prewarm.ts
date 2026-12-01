/** 在空闲时分批预热工作区首屏数据，与悬停导航共享缓存和在途请求。 */
import { dmcCall, listScreenshots, readScreenshotDataUrl, toDmcError, type ScreenshotEntry } from "@/api/dmc";
import { scheduleIdle } from "./idle";
import type { LoaderKind } from "@/api/types";
import type { SessionScope } from "@/pages/assistant/sessionTypes";
import type { InstalledMod } from "@/pages/versions/modFiles";
import { recentRunIds } from "@/pages/versions/runHistory";
import { MAX_LOG_LINES } from "@/state/types";
import {
  aiSessionOpenKey, aiSessionsKey,
  aiWorkspaceFilesKey, logReadKey, modListKey,
  prefetchCached, prefetchCommand, shotDataUrlKey, shotsListKey,
  STATIC_TTL_MS, workspaceListKey, workspaceReadKey,
} from "./dataCache";

const ALL_LOADERS: readonly Exclude<LoaderKind, "vanilla">[] = ["fabric", "neoforge", "forge", "quilt"];
const MARKET_CATEGORIES = ["mod", "shader", "resourcepack", "datapack", "modpack"] as const;
const EXTRA_MARKET_CATEGORIES = ["shader", "resourcepack", "datapack", "modpack"] as const;
const PROJECT_NOTE_PATH = ".dmc/PROJECT.md";
const NOTE_READ_LIMIT = 2 * 1024 * 1024;
const PREWARM_SHOT_THUMBS = 4;
const PREWARM_SHOT_MAX_BYTES = 4 * 1024 * 1024;

interface ManifestHead {
  latest?: { release?: string; snapshot?: string };
}

async function safeWorkspaceList(instanceId: string, relPath: string) {
  try {
    return await dmcCall<{ rel_path: string; is_dir: boolean }[]>("workspace.list", {
      instance_id: instanceId, rel_path: relPath,
    });
  } catch (failure) {
    if (toDmcError(failure).code === "NOT_FOUND") return [];
    throw failure;
  }
}

async function safeReadProjectNote(instanceId: string): Promise<string | null> {
  try {
    return await dmcCall<string>("workspace.read", {
      instance_id: instanceId,
      rel_path: PROJECT_NOTE_PATH,
      offset_line: 0,
      limit_lines: NOTE_READ_LIMIT,
      max_bytes: NOTE_READ_LIMIT,
    });
  } catch (failure) {
    if (toDmcError(failure).code === "NOT_FOUND") return null;
    throw failure;
  }
}

function prefetchMarketFirstPage(category: typeof MARKET_CATEGORIES[number]): void {
  void prefetchCommand("content.search", {
    project_type: category,
    query: "",
    mc_version: undefined,
    loader: undefined,
    category: undefined,
    extra_categories: [],
    sort: "default",
    offset: 0,
    limit: 20,
  });
}

/** 预热指定游戏版本的全部四个模组加载器（NeoForge/Forge 后端全量表一次拉取即可覆盖全部 MC 版本）。 */
export function prewarmLoadersForGame(mcVersion: string): void {
  if (!mcVersion) return;
  for (const loader of ALL_LOADERS) {
    void prefetchCommand("mc.list_loader_versions", { mc_version: mcVersion, loader });
  }
}

/** 预热设置与账号弹层所需的本机只读数据（零网络阻塞，自动经 dataCache 去重）。 */
export function prewarmSettingsData(): void {
  void prefetchCommand("system.disk_space");
  void prefetchCommand("trash.list");
  void prefetchCommand("content.curseforge_key_status");
  void prefetchCommand("auth.yggdrasil_presets", undefined, STATIC_TTL_MS);
}

/** 预热助手页只读元数据（不含远端 /models 请求，避免无谓外网延迟）。 */
function prewarmAssistantMeta(): void {
  void prefetchCommand("ai.presets_list");
  void prefetchCommand("ai.plugins_get");
  void prefetchCommand("ai.profile_list");
}

/** 预热指定版本七页签本地只读数据（截图仅预拉清单）。 */
export function prewarmInstanceWorkspace(instanceId: string): void {
  if (!instanceId) return;
  void prefetchCached<InstalledMod[]>(modListKey(instanceId), () =>
    dmcCall<InstalledMod[]>("mod.list", { instance_id: instanceId }))
    .then((mods) => {
      if (mods?.some((m) => !m.icon_data_url && !m.icon_url)) {
        void import("@/pages/versions/modIcons").then(({ resolveMissingModIcons }) =>
          resolveMissingModIcons(instanceId, mods)).catch(() => {});
      }
    });
  void prefetchCommand("mc.preflight", { instance_id: instanceId });
  void prefetchCommand("jar.inspect", { instance_id: instanceId });
  void prefetchCommand("snapshot.list", { instance_id: instanceId });
  void prefetchCommand("saves.list", { instance_id: instanceId });
  void prefetchCached(workspaceListKey(instanceId, "shaderpacks"), () => safeWorkspaceList(instanceId, "shaderpacks"));
  void prefetchCached(workspaceListKey(instanceId, "resourcepacks"), () => safeWorkspaceList(instanceId, "resourcepacks"));
  void prefetchCached(workspaceListKey(instanceId, "config"), () => safeWorkspaceList(instanceId, "config"));
  void prefetchCached(workspaceReadKey(instanceId, PROJECT_NOTE_PATH), () => safeReadProjectNote(instanceId));

  const latestRun = recentRunIds(instanceId)[0];
  if (latestRun) {
    void prefetchCached(
      logReadKey(instanceId, latestRun),
      () => dmcCall<{ lines: string[] }>("log.read", {
        instance_id: instanceId, run_id: latestRun, tail_lines: MAX_LOG_LINES,
      }),
    );
  }

  prewarmScreenshots(instanceId, false);
}

function prewarmScreenshots(instanceId: string, includeThumbnails: boolean): void {
  void prefetchCached<ScreenshotEntry[]>(shotsListKey(instanceId), () => listScreenshots(instanceId))
    .then((shots) => {
      if (!includeThumbnails || !shots?.length) return;
      for (const shot of shots.slice(0, PREWARM_SHOT_THUMBS)) {
        if (shot.size_bytes > PREWARM_SHOT_MAX_BYTES) continue;
        void prefetchCached(
          shotDataUrlKey(instanceId, shot.file_name),
          () => readScreenshotDataUrl(instanceId, shot.file_name),
          STATIC_TTL_MS,
        );
      }
    });
}

/** 按需预热下载页其余分类首屏与核心版本清单（进下载页或悬停导航时触发）。 */
export function prewarmDownloadsMarket(options: { mcVersion?: string; hasAnyMirror: boolean }): void {
  const { mcVersion, hasAnyMirror } = options;
  if (hasAnyMirror) {
    void prefetchCommand<ManifestHead>("mc.list_versions", { include_snapshots: true })
      .then((manifest) => {
        const toWarm = new Set<string>();
        if (manifest?.latest?.release) toWarm.add(manifest.latest.release);
        if (mcVersion) toWarm.add(mcVersion);
        for (const ver of toWarm) prewarmLoadersForGame(ver);
      });
  }
  for (const category of MARKET_CATEGORIES) {
    prefetchMarketFirstPage(category);
  }
}

/** 预热助手指定作用域的会话列表、首条活跃会话与工作区文件索引。 */
async function prewarmAssistantScope(scope: SessionScope): Promise<void> {
  const { listSessions, listWorkspaceFiles, openSession, readLabels, summaryKey } =
    await import("@/pages/assistant/sessionActions");
  if (scope.kind === "instance") {
    void prefetchCached(aiWorkspaceFilesKey(scope, ""), () => listWorkspaceFiles(scope, ""));
  }
  void prefetchCached(aiSessionsKey(scope), () => listSessions(scope)).then((sessions) => {
    if (!sessions?.length) return;
    const labels = readLabels();
    const firstActive = sessions.find((item) => !labels[summaryKey(item)]?.archived) ?? sessions[0];
    if (!firstActive) return;
    // openSession 只读取已有日记。列表已过期时，预热静默忽略 NOT_FOUND。
    void prefetchCached(
      aiSessionOpenKey(firstActive.scope, firstActive.session_id),
      () => openSession(firstActive.scope, firstActive.session_id),
    );
  });
}

/** 按需预热助手页所需的只读元数据及当前首选作用域会话。 */
export function prewarmAssistantPage(selectedInstanceId?: string | null): void {
  prewarmAssistantMeta();
  void prewarmAssistantScope(
    selectedInstanceId ? { kind: "instance", instance_id: selectedInstanceId } : { kind: "global" },
  ).catch(() => {});
}

/** 启动水合完成后三波错峰空闲预热：零首页首帧阻塞，且四大工作区与各子页签均已提前就绪。 */
export function prewarmLauncherData(options: {
  selectedInstance?: { id: string; game: { mc_version: string } };
  aiEnabled: boolean;
  hasAnyMirror: boolean;
}) {
  const { selectedInstance, aiEnabled, hasAnyMirror } = options;
  const instanceId = selectedInstance?.id;
  const mcVersion = selectedInstance?.game.mc_version;

  // App 已随选中版本预热工作区，此处只补设置本机数据。
  const settings = scheduleIdle(prewarmSettingsData, 40);

  // 第二波（~150ms 空闲）：助手工作区会话 + 核心版本清单 + 默认模组市场首屏
  const catalog = scheduleIdle(() => {
    if (aiEnabled) {
      prewarmAssistantMeta();
      if (instanceId) {
        void prewarmAssistantScope({ kind: "instance", instance_id: instanceId }).catch(() => {});
      }
      void prewarmAssistantScope({ kind: "global" }).catch(() => {});
    }
    if (hasAnyMirror) {
      void prefetchCommand<ManifestHead>("mc.list_versions", { include_snapshots: true })
        .then((manifest) => {
          const toWarm = new Set<string>();
          if (manifest?.latest?.release) toWarm.add(manifest.latest.release);
          if (mcVersion) toWarm.add(mcVersion);
          for (const ver of toWarm) prewarmLoadersForGame(ver);
        });
    }
    prefetchMarketFirstPage("mod");
  }, 150);

  // 第三波（~360ms 空闲）：其余四个资源市场首屏 + 当前版本前 4 张小图缩略图
  const extras = scheduleIdle(() => {
    for (const category of EXTRA_MARKET_CATEGORIES) {
      prefetchMarketFirstPage(category);
    }
    if (instanceId) prewarmScreenshots(instanceId, true);
  }, 360);
  return () => { settings(); catalog(); extras(); };
}
