/** 保存跨页跳转时要打开的下载分区，支持从任意页面（含下载页内）实时直达导入整合包等子页签。 */
import type { DownloadTab } from "./dlMeta";

export type Category = "mod" | "shader" | "resourcepack" | "datapack" | "modpack";

let pendingDestination: DownloadTab | null = null;
let prefillInstance = false;
const listeners = new Set<() => void>();

function notify() {
  for (const listener of listeners) listener();
}

export function subscribeDownloadDestination(listener: () => void): () => void {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}

export function openContentMarket(category: Category = "mod", prefillTarget = false): void {
  pendingDestination = category;
  prefillInstance = prefillTarget;
  notify();
}

export function openTaskQueue(): void {
  pendingDestination = "import";
  prefillInstance = false;
  notify();
}

export function openImportPack(): void {
  pendingDestination = "import";
  prefillInstance = false;
  notify();
}

export function consumeRequestedDestination(): DownloadTab | null {
  const next = pendingDestination;
  pendingDestination = null;
  return next;
}

export function consumePrefillTarget(): boolean {
  const next = prefillInstance;
  prefillInstance = false;
  return next;
}
