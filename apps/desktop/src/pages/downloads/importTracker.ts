/** 跨页持久化的本地整合包拖放与导入状态机（支持全窗口拖放即导入、实时进度跟踪与取消）。 */
import { useSyncExternalStore } from "react";
import {
  cancelDmcCall,
  dmcCall,
  importDroppedModpack,
  inspectDroppedModpack,
  toDmcError,
  type ModpackPreview,
} from "@/api/dmc";
import type { DmcError, LoaderKind } from "@/api/types";

export interface ModpackImportReport {
  instance_id: string;
  name: string;
  format: ModpackPreview["format"];
  mc_version: string;
  loader: LoaderKind;
  loader_version: string;
  extracted_files: number;
  downloaded_pack_files: number;
  downloaded_core_files: number;
  skipped_curseforge_files: number;
  required_java_major?: number;
}

export interface ActivePackImport {
  callId: string;
  packName: string;
  cancelling: boolean;
}

export interface PackImportOutcome {
  status: "done" | "cancelled" | "error";
  message: string;
  report?: ModpackImportReport;
}

interface PackImportSnapshot {
  path: string;
  fromOsDrop: boolean;
  customName: string;
  preview: ModpackPreview | null;
  inspecting: boolean;
  inspectError: string;
  active: ActivePackImport | null;
  outcome: PackImportOutcome | null;
}

export interface ImportHooks {
  onSuccess: (report: ModpackImportReport) => Promise<void> | void;
  onToast: (tone: "info" | "success" | "error", message: string, error?: DmcError) => void;
}

let state: PackImportSnapshot = {
  path: "",
  fromOsDrop: false,
  customName: "",
  preview: null,
  inspecting: false,
  inspectError: "",
  active: null,
  outcome: null,
};

const freshDropMessage = "请重新拖入或选择整合包，重新读取后再导入。";
let cancelRequested = false;
let opGen = 0;
const listeners = new Set<() => void>();

function update(patch: Partial<PackImportSnapshot>) {
  state = { ...state, ...patch };
  for (const listener of listeners) listener();
}

export function useModpackImportState(): PackImportSnapshot {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => { listeners.delete(listener); };
    },
    () => state,
  );
}

export function isSupportedPackFile(filePath: string): boolean {
  return /\.(mrpack|zip)$/i.test(filePath.trim());
}

export function stemFromPath(filePath: string): string {
  const fileName = filePath.trim().split(/[\\/]/).pop() ?? "";
  return fileName.replace(/\.(mrpack|zip)$/i, "").trim();
}

export function setManualPackPath(nextPath: string) {
  if (state.active || state.inspecting) return;
  ++opGen;
  update({
    path: nextPath,
    fromOsDrop: false,
    customName: stemFromPath(nextPath),
    preview: null,
    inspectError: "",
    outcome: null,
  });
}

export function setCustomPackName(name: string) {
  if (state.active || state.inspecting) return;
  update({ customName: name });
}

export function clearPackOutcome() {
  if (state.outcome) update({ outcome: null });
}

export function cancelModpackImport(): Promise<boolean> {
  if (!state.active || state.active.cancelling) return Promise.resolve(false);
  cancelRequested = true;
  const { callId } = state.active;
  update({ active: { ...state.active, cancelling: true } });
  return cancelDmcCall(callId).catch(() => false);
}

interface ExplicitImportTarget {
  archivePath: string;
  packName: string;
  fromOsDrop: boolean;
  expectedGen: number;
}

/** 处理系统拖放到启动器任意界面的整合包：预检与导入全程互斥并绑定代次，防止连续拖放串包。 */
export async function handleDroppedModpack(filePath: string, hooks: ImportHooks): Promise<void> {
  const trimmed = filePath.trim();
  if (!trimmed || !isSupportedPackFile(trimmed)) {
    hooks.onToast("error", "仅支持拖入 .mrpack 或 .zip 格式的整合包文件。");
    return;
  }
  if (state.active || state.inspecting) {
    const busyName = state.active?.packName || state.customName || stemFromPath(state.path) || "当前整合包";
    hooks.onToast("info", `正在处理「${busyName}」，请稍候完成后再拖入新的整合包。`);
    return;
  }
  const gen = ++opGen;
  const fallbackName = stemFromPath(trimmed) || "导入整合包";
  update({
    path: trimmed,
    fromOsDrop: true,
    customName: fallbackName,
    preview: null,
    inspecting: true,
    inspectError: "",
    outcome: null,
  });

  let resolvedName = fallbackName;
  try {
    const preview = await inspectDroppedModpack(trimmed);
    if (gen !== opGen) return;
    resolvedName = preview.name || fallbackName;
    update({
      preview,
      customName: resolvedName,
      inspecting: false,
      inspectError: "",
    });
  } catch (failure) {
    if (gen !== opGen) return;
    const msg = failure instanceof Error ? failure.message : toDmcError(failure).message;
    update({ inspecting: false, inspectError: msg });
    hooks.onToast("error", `无法识别整合包：${msg}`);
    return;
  }

  await startModpackImport(hooks, {
    archivePath: trimmed,
    packName: resolvedName,
    fromOsDrop: true,
    expectedGen: gen,
  });
}

/** 启动或重试整合包完整导入（L3 审批 → 解包覆盖 → 并发下载校验 → 安装核心）。 */
export async function startModpackImport(hooks: ImportHooks, explicit?: ExplicitImportTarget): Promise<void> {
  if (state.active || state.inspecting) return;
  if (explicit && explicit.expectedGen !== opGen) return;
  const archivePath = (explicit?.archivePath ?? state.path).trim();
  if (!archivePath || !isSupportedPackFile(archivePath)) return;
  const fromOsDrop = explicit?.fromOsDrop ?? state.fromOsDrop;
  if (fromOsDrop && !state.preview) {
    update({ inspectError: freshDropMessage });
    return;
  }
  const packName = (explicit?.packName ?? state.customName).trim()
    || state.preview?.name
    || stemFromPath(archivePath)
    || "导入整合包";
  const callId = `modpack_import_${crypto.randomUUID()}`;
  cancelRequested = false;
  update({
    active: { callId, packName, cancelling: false },
    outcome: null,
    inspectError: "",
  });

  try {
    const report = fromOsDrop
      ? await importDroppedModpack<ModpackImportReport>(archivePath, packName, callId)
      : await dmcCall<ModpackImportReport>(
        "instance.import",
        { archive_path: archivePath, name: packName, install_core: true },
        undefined,
        callId,
      );
    await hooks.onSuccess(report);
    const cfNote = report.skipped_curseforge_files > 0
      ? `（已解包 ${report.extracted_files} 个文件；另有 ${report.skipped_curseforge_files} 个 CurseForge 远端模组需手动补齐）`
      : `（解包 ${report.extracted_files} 项 · 下载 ${report.downloaded_pack_files + report.downloaded_core_files} 项）`;
    const message = `已成功导入「${report.name}」${cfNote}`;
    update({ outcome: { status: "done", message, report } });
    hooks.onToast("success", message);
  } catch (failure) {
    const err = toDmcError(failure);
    if (cancelRequested || err.code === "CANCELLED") {
      const message = `已取消导入「${packName}」。`;
      update({ outcome: { status: "cancelled", message } });
      hooks.onToast("info", message);
    } else if (err.code === "APPROVAL_DENIED" || err.code === "APPROVAL_TIMEOUT") {
      hooks.onToast("info", fromOsDrop
        ? `已暂缓导入。${freshDropMessage}`
        : "已暂缓导入，可在页面修改版本名后重新点击「开始导入整合包」。");
    } else {
      const message = err.message || "整合包导入失败。";
      update({ outcome: { status: "error", message } });
      hooks.onToast("error", `导入「${packName}」失败`, err);
    }
  } finally {
    cancelRequested = false;
    update({
      active: null,
      ...(fromOsDrop && { preview: null, inspectError: state.outcome?.status === "done" ? "" : freshDropMessage }),
    });
  }
}
