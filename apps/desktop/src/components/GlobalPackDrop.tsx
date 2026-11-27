/** 全窗口整合包拖放监听与覆层：拖入启动器任意界面即可自动跳转导入页、预检清单并立即启动导入。 */
import { useEffect, useRef, useState } from "react";
import { isTauriRuntime } from "@/api/dmc";
import { ICONS } from "@/assets/icons";
import { handleDroppedModpack, isSupportedPackFile } from "@/pages/downloads/importTracker";
import { openImportPack } from "@/pages/downloads/navigation";
import { useAppStore } from "@/state/store";

export function GlobalPackDrop() {
  const { navigate, pushToast, refreshAll, setSelectedInstanceId } = useAppStore();
  const [dragging, setDragging] = useState(false);
  const dragDepth = useRef(0);
  const actionsRef = useRef({ navigate, pushToast, refreshAll, setSelectedInstanceId });
  actionsRef.current = { navigate, pushToast, refreshAll, setSelectedInstanceId };

  useEffect(() => {
    function processPaths(paths: string[]) {
      const { navigate: nav, pushToast: toast, refreshAll: refresh, setSelectedInstanceId: selectId } = actionsRef.current;
      if (paths.length !== 1) {
        toast({ tone: "info", message: "请一次拖入一个整合包文件（.mrpack 或 .zip）。" });
        return;
      }
      const target = paths[0];
      if (!isSupportedPackFile(target)) {
        toast({ tone: "error", message: "仅支持拖入 .mrpack 或 .zip 格式的整合包文件。" });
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

    const hasFiles = (ev: DragEvent) =>
      Array.from(ev.dataTransfer?.types ?? []).includes("Files");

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

    window.addEventListener("dragenter", onDragEnter);
    window.addEventListener("dragover", onDragOver);
    window.addEventListener("dragleave", onDragLeave);
    window.addEventListener("drop", onDrop);
    return () => {
      alive = false;
      unlistenNative?.();
      window.removeEventListener("dragenter", onDragEnter);
      window.removeEventListener("dragover", onDragOver);
      window.removeEventListener("dragleave", onDragLeave);
      window.removeEventListener("drop", onDrop);
    };
  }, []);

  if (!dragging) return null;
  return (
    <div className="pack-drop-overlay" role="status" aria-live="polite">
      <div className="pack-drop-frame">
        <span className="pack-drop-ico" aria-hidden="true" dangerouslySetInnerHTML={{ __html: ICONS.downloads }} />
        <strong>松开鼠标，立即导入整合包</strong>
        <p className="mono">MODRINTH (.MRPACK) · CURSEFORGE (.ZIP) · MCBBS / PCL · MULTIMC</p>
      </div>
    </div>
  );
}
