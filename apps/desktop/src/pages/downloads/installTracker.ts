/** 跨标签持久跟踪在途核心安装，切页不丢状态并支持随时取消或续下。 */
import { useSyncExternalStore } from "react";
import { cancelDmcCall, dmcCall, toDmcError } from "@/api/dmc";
import type { DmcError, InstanceRecord, LoaderKind } from "@/api/types";
import { cmdKey, fetchCached, syncAfterInstanceMutation } from "@/state/dataCache";

interface InstallResult {
  downloaded_files: number;
  downloaded_bytes: number;
  required_java_major: number;
}

export interface ActiveInstall {
  callId: string;
  versionName: string;
  instanceId?: string;
  cancelling: boolean;
}

export interface InstallOutcome {
  instanceId: string;
  versionName: string;
  message: string;
  status: "done" | "cancelled" | "error";
}

interface Snapshot {
  active: ActiveInstall | null;
  outcome: InstallOutcome | null;
}

interface StartOptions {
  name: string;
  mcVersion: string;
  loader: LoaderKind;
  loaderVersion: string;
  companionSlugs?: string[];
  onCreated: (instance: InstanceRecord) => void;
  onToast: (tone: "info" | "success" | "error", message: string, error?: DmcError) => void;
}

let state: Snapshot = { active: null, outcome: null };
let cancelRequested = false;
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

export function clearInstallOutcome() {
  if (state.outcome) update({ outcome: null });
}

export function cancelCoreInstall() {
  if (!state.active || state.active.cancelling) return;
  cancelRequested = true;
  const { callId } = state.active;
  update({ active: { ...state.active, cancelling: true } });
  void cancelDmcCall(callId).catch(() => false);
}

export async function startCoreInstall(options: StartOptions): Promise<void> {
  if (state.active) return;
  const callId = `core_install_${crypto.randomUUID()}`;
  cancelRequested = false;
  const initialActive: ActiveInstall = {
    callId, versionName: options.name, cancelling: false,
  };
  update({ active: initialActive, outcome: null });
  let target: InstanceRecord | undefined;
  try {
    target = await dmcCall<InstanceRecord>("instance.create", {
      id: `mc_${crypto.randomUUID()}`, name: options.name,
      mc_version: options.mcVersion, loader: options.loader, loader_version: options.loaderVersion,
    });
    update({ active: { ...initialActive, instanceId: target.id, cancelling: cancelRequested } });
    options.onCreated(target);
    if (cancelRequested) {
      const message = `已取消「${target.name}」安装。`;
      update({ outcome: { instanceId: target.id, versionName: target.name, message, status: "cancelled" } });
      options.onToast("info", message);
      return;
    }
    const result = await dmcCall<InstallResult>(
      "mc.install_instance", { instance_id: target.id, download_assets: true }, undefined, callId,
    );
    let extrasInstalled = 0;
    for (const slug of options.companionSlugs ?? []) {
      if (cancelRequested) break;
      try {
        const verParams = { id_or_slug: slug, loaders: [options.loader], game_versions: [options.mcVersion] };
        const versions = await fetchCached(
          cmdKey("content.list_versions", verParams),
          () => dmcCall<{ id: string }[]>("content.list_versions", verParams),
        );
        if (versions[0] && !cancelRequested) {
          await dmcCall("mod.install", {
            instance_id: target.id, project_id_or_slug: slug, version_id: versions[0].id,
          }, undefined, callId);
          extrasInstalled++;
        }
      } catch {
        /* 伴生模组不可用或联网失败时不影响核心安装结果。 */
      }
    }
    if (extrasInstalled > 0) {
      syncAfterInstanceMutation(target.id, { mods: true, snapshots: true });
    }
    const extraText = extrasInstalled > 0 ? ` · 顺带装 ${extrasInstalled} 个模组` : "";
    const message = `已就绪 · 下载 ${result.downloaded_files} 个文件 · Java ${result.required_java_major}${extraText}`;
    update({ outcome: { instanceId: target.id, versionName: target.name, message, status: "done" } });
    options.onToast("success", `${target.name} ${message}`);
  } catch (failure) {
    const error = toDmcError(failure);
    if (error.code === "CANCELLED" || cancelRequested) {
      const message = target ? `已取消「${target.name}」安装。` : "已取消核心安装。";
      update({ outcome: target ? { instanceId: target.id, versionName: target.name, message, status: "cancelled" } : null });
      options.onToast("info", message);
    } else {
      const message = error.message || "版本安装失败。";
      update({ outcome: target ? { instanceId: target.id, versionName: target.name, message, status: "error" } : null });
      options.onToast("error", "版本安装失败", error);
    }
  } finally {
    cancelRequested = false;
    update({ active: null });
  }
}
