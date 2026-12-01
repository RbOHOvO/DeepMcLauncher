//! 保存跨页跳转时要打开的下载分区，支持从任意页面（含下载页内）实时直达导入整合包等子页签。

export type Category = "mod" | "shader" | "resourcepack" | "datapack" | "modpack";

type Destination = { tab: Category; prefillTarget: boolean; query: string } | { tab: "import" };
let pendingDestination: Destination | null = null;
const listeners = new Set<() => void>();

function notify() {
  for (const listener of listeners) listener();
}

export function subscribeDownloadDestination(listener: () => void): () => void {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}

export function openContentMarket(category: Category = "mod", prefillTarget = false, query = ""): void {
  pendingDestination = { tab: category, prefillTarget, query: query.trim() };
  notify();
}

export function openImportPack(): void {
  pendingDestination = { tab: "import" };
  notify();
}

export function consumeRequestedDestination(): Destination | null {
  const next = pendingDestination;
  pendingDestination = null;
  return next;
}
