/** 全窗口文件拖放监听与覆层：支持将 .jar 模组 / .zip 资源包与光影包直拖至当前版本，或拖入整合包一键建版。 */
import { memo, useEffect, useRef, useState } from "react";
import { importDroppedFiles, isTauriRuntime, toDmcError } from "@/api/dmc";
import type { LocalResourceKind } from "@/api/types";
import { ICONS } from "@/assets/icons";
import { handleDroppedModpack, isSupportedPackFile } from "@/pages/downloads/importTracker";
import { openImportPack } from "@/pages/downloads/navigation";
import { getActiveResourceDropTarget, useActiveResourceDropTarget } from "@/pages/versions/resourceDropTarget";
import { syncAfterInstanceMutation } from "@/state/dataCache";
import { useAppActions, useAppSelector } from "@/state/store";

const KIND_LABELS: Record<LocalResourceKind, string> = {
  mods: "模组",
  resource_packs: "资源包",
  shader_packs: "光影包",
};

export const GlobalPackDrop = memo(function GlobalPackDrop() {
  const inVersions = useAppSelector((s) => s.page === "versions");
  const selectedInstanceId = useAppSelector((s) => s.selectedInstanceId);
  const instances = useAppSelector((s) => s.instances);
  const { navigate, pushToast, refreshAll, setSelectedInstanceId } = useAppActions();
  const activeDropTarget = useActiveResourceDropTarget();
  const [dragging, setDragging] = useState(false);
  const dragDepth = useRef(0);
  const ctx = { inVersions, selectedInstanceId, instances, navigate, pushToast, refreshAll, setSelectedInstanceId };
  const ctxRef = useRef(ctx);
  ctxRef.current = ctx;

  useEffect(() => {
    async function importIntoVersion(instanceId: string, instName: string, kind: LocalResourceKind, paths: string[]) {
      const { pushToast: toast, refreshAll: refresh } = ctxRef.current;
      const label = KIND_LABELS[kind];
      try {
        const res = await importDroppedFiles(instanceId, kind, paths);
        const total = res.imported.length + res.replaced.length;
        syncAfterInstanceMutation(instanceId, kind === "mods"
          ? { mods: true, snapshots: true }
          : { packs: true, snapshots: true });
        void refresh();
        if (total > 0) {
          const extras = [
            res.replaced.length ? `替换 ${res.replaced.length} 个` : "",
            res.skipped.length ? `跳过 ${res.skipped.length} 个` : "",
          ].filter(Boolean);
          const suffix = extras.length ? `（${extras.join(" · ")}）` : "";
          toast({ tone: "success", message: `已导入 ${total} 个${label}至「${instName}」${suffix}` });
        } else {
          toast({ tone: "info", message: `未发现可导入的${label}文件。` });
        }
      } catch (failure) {
        const err = toDmcError(failure);
        if (err.code === "APPROVAL_DENIED" || err.code === "APPROVAL_TIMEOUT") {
          toast({ tone: "info", message: `已取消导入本地${label}。` });
        } else {
          toast({ tone: "error", message: `导入本地${label}失败`, error: err });
        }
      }
    }

    function processPaths(paths: string[]) {
      const {
        inVersions,
        selectedInstanceId,
        instances,
        navigate: nav,
        pushToast: toast,
        refreshAll: refresh,
        setSelectedInstanceId: selectId,
      } = ctxRef.current;
      const clean = paths.map((p) => p.trim()).filter(Boolean);
      if (!clean.length) return;

      const hasJar = clean.some((p) => /\.jar$/i.test(p));
      const hasZip = clean.some((p) => /\.zip$/i.test(p));
      const hasMrpack = clean.some((p) => /\.mrpack$/i.test(p));
      const allJar = clean.every((p) => /\.jar$/i.test(p));
      const allZip = clean.every((p) => /\.zip$/i.test(p));
      const allSupported = clean.every((p) => /\.(jar|zip|mrpack)$/i.test(p));
      const selectedInst = selectedInstanceId ? instances.find((item) => item.id === selectedInstanceId) : undefined;
      const dropTarget = getActiveResourceDropTarget();

      if (allJar) {
        if (!selectedInst) {
          toast({
            tone: "error",
            message: instances.length === 0
              ? "当前还没有已安装的版本，请先安装游戏核心后再拖入 .jar 模组。"
              : "请先选择一个目标版本，再拖入 .jar 模组文件。",
          });
          return;
        }
        void importIntoVersion(selectedInst.id, selectedInst.name, "mods", clean);
        return;
      }

      if (allZip && inVersions && (dropTarget === "resource_packs" || dropTarget === "shader_packs")) {
        if (!selectedInst) {
          toast({
            tone: "error",
            message: instances.length === 0
              ? "当前还没有已安装的版本，请先安装游戏核心后再拖入资源包或光影包。"
              : "请先选择一个目标版本，再拖入资源包或光影包。",
          });
          return;
        }
        void importIntoVersion(selectedInst.id, selectedInst.name, dropTarget, clean);
        return;
      }

      if (clean.length !== 1) {
        if (!allSupported) {
          toast({ tone: "error", message: "包含不支持的文件类型；仅支持 .jar 模组，或 .mrpack / .zip 整合包与资源包。" });
        } else if (hasJar && (hasZip || hasMrpack)) {
          toast({ tone: "info", message: "请勿混合拖入 .jar 模组与 .zip / .mrpack 压缩包，请按类型分批拖入。" });
        } else if (allZip) {
          toast({ tone: "info", message: "批量导入资源包或光影包请先进入「版本 → 资源」对应分类；整合包请一次拖入单个 .zip。" });
        } else {
          toast({ tone: "info", message: "整合包请一次拖入单个 .mrpack / .zip 文件；批量添加模组请拖入 .jar 文件。" });
        }
        return;
      }
      const target = clean[0];
      if (!isSupportedPackFile(target)) {
        toast({ tone: "error", message: "仅支持拖入 .jar 模组，或 .mrpack / .zip 整合包与资源包。" });
        return;
      }
      openImportPack();
      nav("downloads");
      void handleDroppedModpack(target, {
        onSuccess: async (report) => {
          await refresh();
          selectId(report.instance_id);
        },
        onToast: (tone, message, error) => toast({ tone, message, error }),
      });
    }

    let alive = true;
    let unlistenNative: (() => void) | null = null;

    if (isTauriRuntime()) {
      void import("@tauri-apps/api/webview")
        .then(({ getCurrentWebview }) =>
          getCurrentWebview().onDragDropEvent(({ payload }) => {
            if (!alive) return;
            if (payload.type === "enter" || payload.type === "over") {
              setDragging(true);
            } else if (payload.type === "leave") {
              setDragging(false);
            } else if (payload.type === "drop") {
              setDragging(false);
              processPaths(payload.paths);
            }
          }),
        )
        .then((unlisten) => {
          if (alive) unlistenNative = unlisten;
          else unlisten();
        })
        .catch(() => {});
    }

    const hasFiles = (ev: DragEvent) => Array.from(ev.dataTransfer?.types ?? []).includes("Files");
    const onDragEnter = (ev: DragEvent) => {
      if (!hasFiles(ev)) return;
      ev.preventDefault();
      dragDepth.current += 1;
      setDragging(true);
    };
    const onDragOver = (ev: DragEvent) => {
      if (!hasFiles(ev)) return;
      ev.preventDefault();
      if (ev.dataTransfer) ev.dataTransfer.dropEffect = "copy";
    };
    const onDragLeave = (ev: DragEvent) => {
      if (!hasFiles(ev)) return;
      dragDepth.current = Math.max(0, dragDepth.current - 1);
      if (dragDepth.current === 0) setDragging(false);
    };
    const onDrop = (ev: DragEvent) => {
      if (!hasFiles(ev)) return;
      ev.preventDefault();
      dragDepth.current = 0;
      setDragging(false);
      // 桌面端由原生 Tauri DragDrop 事件携带完整绝对路径，避免与 HTML5 drop 重复触发。
      if (isTauriRuntime()) return;
      const files = Array.from(ev.dataTransfer?.files ?? []).map((f) => f.name);
      if (files.length) processPaths(files);
    };

    const resetDrag = () => {
      dragDepth.current = 0;
      setDragging(false);
    };

    window.addEventListener("dragenter", onDragEnter);
    window.addEventListener("dragover", onDragOver);
    window.addEventListener("dragleave", onDragLeave);
    window.addEventListener("drop", onDrop);
    window.addEventListener("blur", resetDrag);
    return () => {
      alive = false;
      unlistenNative?.();
      window.removeEventListener("dragenter", onDragEnter);
      window.removeEventListener("dragover", onDragOver);
      window.removeEventListener("dragleave", onDragLeave);
      window.removeEventListener("drop", onDrop);
      window.removeEventListener("blur", resetDrag);
    };
  }, []);

  if (!dragging) return null;
  const packZone = inVersions
    && (activeDropTarget === "resource_packs" || activeDropTarget === "shader_packs")
    ? KIND_LABELS[activeDropTarget]
    : null;

  return (
    <div className="pack-drop-overlay" role="status" aria-live="polite">
      <div className="pack-drop-frame">
        <span className="pack-drop-ico" aria-hidden="true" dangerouslySetInnerHTML={{ __html: ICONS.downloads }} />
        <strong>{packZone ? `松开鼠标，添加到当前版本${packZone}或导入模组` : "松开鼠标，立即导入模组或整合包"}</strong>
        <p className="mono">
          {packZone
            ? `.JAR → 模组 · .ZIP → 当前版本${packZone} · .MRPACK → 整合包`
            : "MODS (.JAR → 当前版本) · MODRINTH (.MRPACK) · CURSEFORGE / MCBBS / MULTIMC (.ZIP)"}
        </p>
      </div>
    </div>
  );
});
