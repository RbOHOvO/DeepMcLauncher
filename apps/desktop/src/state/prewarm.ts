/** 启动即刻并行预热引擎：零人为延迟，将核心清单、四大加载器、五大资源市场、当前版本工作区与设置数据提前铺进共享缓存。 */
import { dmcCall, listScreenshots } from "@/api/dmc";
import type { InstanceRecord, LoaderKind } from "@/api/types";
import {
  aiProfilesKey, diskSpaceKey, modListKey, prefetchCached, prefetchCommand,
  savesListKey, shotsListKey, snapshotListKey, STATIC_TTL_MS, trashListKey, yggPresetsKey,
} from "./dataCache";

const ALL_LOADERS: readonly Exclude<LoaderKind, "vanilla">[] = ["fabric", "neoforge", "forge", "quilt"];
const MARKET_CATEGORIES = ["mod", "shader", "resourcepack", "datapack", "modpack"] as const;

interface ManifestHead {
  latest?: { release?: string };
}
interface SearchHead {
  hits?: { project_id: string }[];
}

/** 预热指定游戏版本的全部四个模组加载器（NeoForge/Forge 后端全量表一次拉取即可覆盖全部 MC 版本）。 */
export function prewarmLoadersForGame(mcVersion: string): void {
  if (!mcVersion) return;
  for (const loader of ALL_LOADERS) {
    void prefetchCommand("mc.list_loader_versions", { mc_version: mcVersion, loader });
  }
}

/** 预热当前激活版本的模组、存档、截图与快照数据，首页与版本七页签零重复加载。 */
export function prewarmInstanceWorkspace(instanceId: string): void {
  if (!instanceId) return;
  void prefetchCached(modListKey(instanceId), () => dmcCall("mod.list", { instance_id: instanceId }));
  void prefetchCached(savesListKey(instanceId), () => dmcCall("saves.list", { instance_id: instanceId }));
  void prefetchCached(shotsListKey(instanceId), () => listScreenshots(instanceId));
  void prefetchCached(snapshotListKey(instanceId), () => dmcCall("snapshot.list", { instance_id: instanceId }));
}

/** 启动水合完成后 0ms 立即启动全量后台预热（全部经 dataCache 自动在途去重）。 */
export function prewarmLauncherData(options: {
  selectedInstance?: InstanceRecord;
  aiEnabled: boolean;
  hasAnyMirror: boolean;
}): void {
  const { selectedInstance, aiEnabled, hasAnyMirror } = options;

  // 1. 当前版本本地工作区数据（首页模组数 + 版本管理全页签共用）
  if (selectedInstance) {
    prewarmInstanceWorkspace(selectedInstance.id);
  }

  // 2. 设置与账号弹层所需的本机只读数据（零网络阻塞）
  void prefetchCached(diskSpaceKey(), () => dmcCall("system.disk_space"));
  void prefetchCached(trashListKey(), () => dmcCall("trash.list"));
  void prefetchCached(yggPresetsKey(), () => dmcCall("auth.yggdrasil_presets"), STATIC_TTL_MS);
  if (aiEnabled) {
    void prefetchCached(aiProfilesKey(), () => dmcCall("ai.profile_list"));
  }

  // 3. 远端游戏核心清单 + 四大加载器（仅在存在启用镜像时发起，遵守 PAUSED_NO_MIRROR）
  if (hasAnyMirror) {
    void prefetchCommand<ManifestHead>("mc.list_versions", { include_snapshots: true })
      .then((manifest) => {
        const release = manifest?.latest?.release;
        if (release) prewarmLoadersForGame(release);
      });
  }

  // 4. 五大资源市场默认第一页并行预热；模组页首批命中后同步预热首项版本列表
  const targetGame = selectedInstance?.game.mc_version;
  const targetLoader = selectedInstance?.game.loader && selectedInstance.game.loader !== "vanilla"
    ? [selectedInstance.game.loader] : [];

  for (const category of MARKET_CATEGORIES) {
    const req = prefetchCommand<SearchHead>("content.search", {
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
    if (category === "mod") {
      void req.then((outcome) => {
        const firstId = outcome?.hits?.[0]?.project_id;
        if (!firstId) return;
        void prefetchCommand("content.list_versions", {
          id_or_slug: firstId,
          loaders: targetLoader,
          game_versions: targetGame ? [targetGame] : [],
        });
      });
    }
  }
}
