/** 离线崩溃动作、诊断按钮与助手接力的模型档案门禁。 */
import { dmcCall, openInstanceSubdir, toDmcError } from "@/api/dmc";
import type { AiProfileSafeView, InstanceRecord, MissingDepResolutionPlan, SuggestedAction, SuggestedActionKind } from "@/api/types";
import { aiProfilesKey, getCached, syncAfterInstanceMutation, useCachedQuery } from "@/state/dataCache";
import type { AppActions } from "@/state/types";
import { useAppSelector } from "@/state/store";
import type { PendingRepairRequest } from "@/state/types";

const guidedActions = {
  increase_heap: [1, "在「版本设置」提高分配内存，再重新启动游戏。"],
  tune_jvm_arguments: [1, "在「版本设置」的高级选项检查额外 JVM 参数，移除不兼容的参数。"],
  upgrade_loader: [1, "在「版本设置」打开「更换加载器」，选择兼容当前游戏和模组的版本。"],
  use_rosetta_java: [1, "在 Apple Silicon 上确认系统已安装 Rosetta 2，再到「版本设置」选择匹配的 x86_64 Java。"],
  disable_older_mod: [0, "在「资源」中核对诊断提及的模组版本，停用冲突的旧版。"],
  trash_and_redownload: [0, "在「资源」中核对损坏的模组文件，移入回收区后重新下载匹配的版本。"],
  check_mod_compatibility: [0, "在「资源」中对照诊断检查模组与游戏版本、加载器是否兼容。"],
  restore_save_backup: [2, "在「世界存档」选择对应世界，从可用的备份还原。"],
  close_duplicate_game: [2, "请先关闭占用该世界的游戏。可在首页的运行列表中结束对应进程。"],
  restore_snapshot: [4, "在「配置快照」核对变更，选择异常发生前的快照恢复。"],
  update_gpu_driver: [5, "根据日志确认显卡型号和报错，安装显卡厂商提供的驱动。双显卡设备可将 Java 指定为高性能显卡。"],
  check_native_driver: [5, "在日志中查找异常帧的原生库名称，核对对应驱动或运行库与 Java 的架构是否一致。"],
} as const;
type GuidedAction = keyof typeof guidedActions;
type DirectAction = Exclude<SuggestedActionKind, GuidedAction>;

interface CrashActionContext {
  instanceId: string;
  runId?: string;
  openVersionTab: (instanceId: string, tabIndex: number, runId?: string) => void;
  refreshAll: () => Promise<void>;
  pushToast: AppActions["pushToast"];
}

const directActions = {
  async auto_select_java({ instanceId, refreshAll, pushToast }) {
    await dmcCall("instance.update", { instance_id: instanceId, runtime: { java_mode: "auto" } });
    syncAfterInstanceMutation(instanceId, { snapshots: true });
    await refreshAll();
    pushToast({ tone: "success", message: "已切换为自动选择 Java。" });
  },
  async add_first_thread_argument({ instanceId, refreshAll, pushToast }) {
    const params = { instance_id: instanceId };
    const current = await dmcCall<InstanceRecord>("instance.get", params);
    const arg = "-XstartOnFirstThread";
    const args = current.runtime.extra_jvm_args;
    if (args.includes(arg)) {
      pushToast({ tone: "info", message: `JVM 参数中已存在 ${arg}。` });
      return;
    }
    await dmcCall("instance.update", {
      ...params,
      mutation_rev: current.mutation_rev,
      runtime: { extra_jvm_args: [...args, arg] },
    });
    syncAfterInstanceMutation(instanceId, { snapshots: true });
    await refreshAll();
    pushToast({ tone: "success", message: `已添加 JVM 参数 ${arg}。` });
  },
  async install_missing_dependency({ instanceId, openVersionTab, refreshAll, pushToast }) {
    const params = { instance_id: instanceId };
    const plan = await dmcCall<MissingDepResolutionPlan>("mod.plan_missing_deps", params);
    if (!plan.ready_to_install.length) {
      openVersionTab(instanceId, 0);
      pushToast({ tone: "info", message: "没有可自动安装的唯一匹配项。请在「资源 → 模组」打开「前置」核对体检结果。" });
      return;
    }
    await dmcCall("mod.install_missing_deps", {
      ...params,
      plan: { ready_to_install: plan.ready_to_install, ambiguous_or_unverified: [], skipped_virtual: [] },
    });
    syncAfterInstanceMutation(instanceId, { mods: true, snapshots: true, trash: true });
    await refreshAll();
    pushToast({ tone: "success", message: `已安装前置（${plan.ready_to_install.map(({ mod_id }) => mod_id).join("、")}）。` });
  },
  async open_config({ instanceId }) {
    await openInstanceSubdir(instanceId, "config");
  },
} satisfies Record<DirectAction, (context: CrashActionContext) => Promise<void>>;

function isGuidedAction(kind: SuggestedActionKind): kind is GuidedAction {
  return Object.hasOwn(guidedActions, kind);
}

export function crashActionButtons(actions: readonly SuggestedAction[], limit = Infinity): SuggestedAction[] {
  const unique = new Map<SuggestedActionKind, SuggestedAction>();
  for (const action of actions) {
    if ((isGuidedAction(action.kind) || Object.hasOwn(directActions, action.kind)) && !unique.has(action.kind)) {
      unique.set(action.kind, action);
    }
  }
  return [...unique.values()].slice(0, limit);
}

export async function executeCrashAction(kind: SuggestedActionKind, context: CrashActionContext): Promise<void> {
  try {
    if (isGuidedAction(kind)) {
      const [tab, message] = guidedActions[kind];
      context.openVersionTab(context.instanceId, tab, tab === 5 ? context.runId : undefined);
      context.pushToast({ tone: "info", message });
    } else {
      await directActions[kind](context);
    }
  } catch (failure) {
    const error = toDmcError(failure);
    context.pushToast({
      tone: "error", message: "未能完成诊断操作",
      error: { ...error, message: error.message.replaceAll("实例", "版本"), hint: error.hint?.replaceAll("实例", "版本") },
    });
  }
}

interface ProfileList { ai_enabled: boolean; profiles: AiProfileSafeView[] }
const loadRepairProfiles = () => dmcCall<ProfileList>("ai.profile_list");

export function isCrashRepairProfileUsable(profile: AiProfileSafeView): boolean {
  if (!profile.model_id.trim()) return false;
  try {
    const url = new URL(profile.base_url);
    if (!["http:", "https:"].includes(url.protocol) || url.username || url.password || url.search || url.hash) return false;
    return profile.has_api_key || ["localhost", "127.0.0.1", "[::1]", "0.0.0.0"].includes(url.hostname);
  } catch {
    return false;
  }
}

export function useCrashRepairAvailable(needed: boolean): boolean {
  const aiEnabled = useAppSelector((s) => s.capabilities.features.ai_workbench);
  const key = needed && aiEnabled ? aiProfilesKey() : null;
  const { error } = useCachedQuery(key, loadRepairProfiles);
  const profiles = key && !error ? getCached<ProfileList>(key) : undefined;
  return Boolean(profiles?.ai_enabled && profiles.profiles.some(isCrashRepairProfileUsable));
}

export function crashRepairRequest(instanceId: string, runId: string, summaryZh: string): Omit<PendingRepairRequest, "nonce"> {
  return {
    instanceId, runId, summaryZh,
    prompt: `请根据本次运行日志核实崩溃原因，并在隔离副本中尝试和验证修复。离线诊断结论：${summaryZh}`,
  };
}
