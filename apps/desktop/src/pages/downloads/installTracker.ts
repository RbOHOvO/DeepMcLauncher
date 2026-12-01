//! 跨页跟踪安装与取消，按原版本 ID 续装核心、补装 Java 和失败的伴生模组。
import { useMemo, useSyncExternalStore } from "react";
import { cancelDmcCall, dmcCall, toDmcError } from "@/api/dmc";
import type { InstanceRecord } from "@/api/types";
import { syncAfterInstanceMutation } from "@/state/dataCache";
import { getLauncherPrefs } from "@/state/launcherPrefs";
import { useInstallingTaskInstanceIds } from "@/state/store";
import {
  completion, matchJava, outcomeSummary, setMatchedJava,
  type Companion, type InstallPlan, type InstallPlanOutcome, type JavaMatch,
} from "./installPlan";

export type { InstallPlan, InstallPlanOutcome } from "./installPlan";

type Target = Pick<InstallPlan, "versionName" | "mcVersion" | "loader" | "loaderVersion">;
interface Actions {
  refreshAll: () => Promise<void>;
  onToast: (tone: "info" | "success" | "error", message: string) => void;
}
interface StartOptions extends Target, Actions {
  companions: Pick<Companion, "slug" | "name">[];
}
interface RecoverOptions extends Actions {
  instanceId: string;
}
interface ActiveInstall extends Target {
  callId: string;
  instanceId?: string;
  cancelling: boolean;
}
interface Snapshot {
  active: ActiveInstall | null;
  outcome: InstallPlanOutcome | null;
  outcomes: ReadonlyMap<string, InstallPlanOutcome>;
}

let state: Snapshot = { active: null, outcome: null, outcomes: new Map() };
const listeners = new Set<() => void>();

function update(patch: Partial<Snapshot>) {
  state = { ...state, ...patch };
  for (const listener of listeners) listener();
}

export function useCoreInstallState(): Snapshot {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => { listeners.delete(listener); };
    },
    () => state,
  );
}

export function useInstallingInstanceIds(): ReadonlySet<string> {
  const { active } = useCoreInstallState();
  const taskIds = useInstallingTaskInstanceIds();
  const activeId = active?.instanceId;
  return useMemo(() => {
    if (!activeId || taskIds.has(activeId)) return taskIds;
    return new Set([...taskIds, activeId]);
  }, [activeId, taskIds]);
}

function saveOutcome(outcome: InstallPlanOutcome) {
  update({ outcome, outcomes: new Map(state.outcomes).set(outcome.instanceId, outcome) });
}

export function updateOutcomeJava(instanceId: string, match: JavaMatch | null, error?: string) {
  const previous = state.outcomes.get(instanceId);
  if (!previous || state.active || (match && previous.mcVersion !== match.mc_version)) return;
  const outcome = { ...previous };
  setMatchedJava(outcome, match, error);
  if (outcome.status === "partial" || outcome.status === "ready") outcome.status = completion(outcome);
  saveOutcome(outcome);
}

export function cancelCoreInstall(): Promise<boolean> {
  const active = state.active;
  if (!active || active.cancelling) return Promise.resolve(false);
  update({ active: { ...active, cancelling: true } });
  return cancelDmcCall(active.callId).catch(() => false);
}

function cancellationRequested() {
  return state.active?.cancelling === true;
}

function checkCancelled() {
  if (cancellationRequested()) {
    throw { code: "CANCELLED", message: "已取消安装", retryable: true };
  }
}

async function createVersion(plan: InstallPlan) {
  const target = await dmcCall<InstanceRecord>("instance.create", {
    id: plan.instanceId, name: plan.versionName, mc_version: plan.mcVersion,
    loader: plan.loader, loader_version: plan.loaderVersion,
  });
  plan.instanceId = target.id;
  return target;
}

async function applyMemoryPreference(target: InstanceRecord) {
  const memory = getLauncherPrefs().defaultMemoryMb;
  try {
    await dmcCall("instance.update", {
      instance_id: target.id, mutation_rev: target.mutation_rev,
      runtime: { ...target.runtime, memory_mode: "global", ...(memory >= 512 ? { max_memory_mb: memory } : {}) },
    });
  } catch (failure) {
    if (toDmcError(failure).code === "CANCELLED") throw failure;
    // 全局偏好写入失败时保留创建时的自动内存设置。
  }
}

async function installCompanions(plan: InstallPlan, callId: string, retryOnly: boolean) {
  const candidates = plan.companions.filter((item) =>
    item.status !== "installed" && (!retryOnly || item.status !== "pending"));
  for (const item of candidates) {
    item.status = "pending";
    delete item.errorMessage;
  }
  for (const item of candidates) {
    checkCancelled();
    let stage = "查询兼容版本失败";
    try {
      const versions = await dmcCall<{ id: string }[]>("content.list_versions", {
        id_or_slug: item.slug, loaders: [plan.loader], game_versions: [plan.mcVersion],
      }, undefined, callId);
      checkCancelled();
      if (!versions.length) {
        item.status = "unavailable";
        item.errorMessage = `暂无兼容 Minecraft ${plan.mcVersion} / ${plan.loader} 的版本`;
        continue;
      }
      stage = "安装失败";
      const result = await dmcCall<{ requires_manual_download?: boolean }>("mod.install", {
        instance_id: plan.instanceId, project_id_or_slug: item.slug, version_id: versions[0].id,
      }, undefined, callId);
      if (result.requires_manual_download) {
        item.status = "unavailable";
        item.errorMessage = "此发布文件需要从项目页手动下载";
        continue;
      }
      item.status = "installed";
      syncAfterInstanceMutation(plan.instanceId, { mods: true, snapshots: true });
    } catch (failure) {
      const error = toDmcError(failure);
      if (error.code === "CANCELLED" || state.active?.cancelling) throw failure;
      item.status = "error";
      item.errorMessage = `${stage} · ${error.message.replaceAll("实例", "版本")}`;
    }
  }
}

async function installJavaForPlan(match: JavaMatch, callId: string) {
  const { required_major, target_arch, component_name, download_source } = match.plan;
  const target = { major_version: required_major, arch: target_arch };
  try {
    await dmcCall("java.install", { ...target, component: component_name }, undefined, callId);
  } catch (failure) {
    // 没有清单组件时 matcher 会生成 temurin-N；当前安装端会把显式组件当作 Mojang 目录键。
    if (download_source !== "adoptium_temurin" || component_name !== `temurin-${required_major}`
      || toDmcError(failure).code !== "INVALID_PARAMS") throw failure;
    checkCancelled();
    await dmcCall("java.install", target, undefined, callId);
  }
}

type Operation = "create" | "resume" | "companions" | "java";

async function run(plan: InstallPlan, operation: Operation, actions: Actions) {
  if (state.active) return;
  const callId = `core_install_${crypto.randomUUID()}`;
  let created = operation !== "create";
  const active = {
    callId, versionName: plan.versionName, mcVersion: plan.mcVersion, loader: plan.loader,
    loaderVersion: plan.loaderVersion, instanceId: created ? plan.instanceId : undefined, cancelling: false,
  };
  update({ active });
  try {
    if (!created) {
      const target = await createVersion(plan);
      created = true;
      update({ active: { ...active, instanceId: target.id, cancelling: cancellationRequested() } });
      try {
        if (!cancellationRequested()) await applyMemoryPreference(target);
      } finally {
        await actions.refreshAll();
      }
    }
    checkCancelled();
    if (operation === "java") {
      const match = await matchJava(plan.mcVersion, callId);
      setMatchedJava(plan, match);
      checkCancelled();
      if (plan.javaStatus === "missing_java") {
        await installJavaForPlan(match, callId);
        await actions.refreshAll();
      }
    } else {
      if (plan.coreStatus !== "done") {
        const result = await dmcCall<{ downloaded_files: number }>("mc.install_instance", {
          instance_id: plan.instanceId, download_assets: true,
        }, undefined, callId);
        plan.coreDownloadedFiles = result.downloaded_files;
        plan.coreStatus = "done";
      }
      await installCompanions(plan, callId, operation === "companions");
    }
    checkCancelled();
    try {
      setMatchedJava(plan, await matchJava(plan.mcVersion, callId));
    } catch (failure) {
      const error = toDmcError(failure);
      if (error.code === "CANCELLED") throw failure;
      setMatchedJava(plan, null, `Java 检测失败 · ${error.message}`);
    }
    checkCancelled();
    const outcome = { ...plan, status: completion(plan) };
    saveOutcome(outcome);
    actions.onToast(outcome.status === "ready" ? "success" : "info", `${plan.versionName} · ${outcomeSummary(outcome)}`);
  } catch (failure) {
    const error = toDmcError(failure);
    const cancelled = cancellationRequested() || error.code === "CANCELLED";
    if (plan.coreStatus !== "done") plan.coreStatus = cancelled ? "cancelled" : "error";
    if (cancelled) {
      for (const item of plan.companions) {
        if (item.status === "pending") item.status = "cancelled";
      }
    }
    const message = error.message.replaceAll("实例", "版本");
    if (created) saveOutcome({
      ...plan, status: cancelled ? "cancelled" : plan.coreStatus === "done" ? "partial" : "error",
      errorMessage: cancelled ? undefined : message,
    });
    actions.onToast(cancelled ? "info" : "error",
      cancelled ? `已取消「${plan.versionName}」安装` : `${operation === "java" ? "Java 补装失败" : "安装失败"} · ${message}`);
  } finally {
    update({ active: null });
  }
}

export function startCoreInstall(options: StartOptions) {
  return run({
    instanceId: `mc_${crypto.randomUUID()}`, versionName: options.versionName, mcVersion: options.mcVersion,
    loader: options.loader, loaderVersion: options.loaderVersion, coreStatus: "pending", coreDownloadedFiles: 0,
    javaPlan: null, javaStatus: null, companions: options.companions.map(({ slug, name }) => ({ slug, name, status: "pending" })),
  }, "create", options);
}

function recover(options: RecoverOptions, operation: Exclude<Operation, "create">) {
  const saved = state.outcomes.get(options.instanceId);
  if (state.active || !saved || (operation !== "resume" && saved.coreStatus !== "done")) return;
  const plan = structuredClone(saved);
  delete plan.errorMessage;
  return run(plan, operation, options);
}

export const resumeCoreInstall = (options: RecoverOptions) => recover(options, "resume");
export const retryFailedCompanions = (options: RecoverOptions) => recover(options, "companions");
export const installMatchedJava = (options: RecoverOptions) => recover(options, "java");
