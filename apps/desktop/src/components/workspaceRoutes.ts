/** 注册工作区路由，在悬停或空闲时预加载页面和面板。 */
import type { NavPage } from "@/state/types";
import { preloadable } from "./preloadable";
import { loadWithStyles } from "./workspaceStyles";

export type SubPage = Exclude<NavPage, "home">;

export const routes = {
  versions: preloadable(() => loadWithStyles("versions", () => import("@/pages/versions/VersionsPage"))),
  downloads: preloadable(() => loadWithStyles("downloads", () => import("@/pages/downloads/DownloadsPage"))),
  settings: preloadable(() => loadWithStyles("settings", () => import("@/pages/settings/SettingsPage"))),
  assistant: preloadable(() => loadWithStyles("assistant", () => import("@/pages/assistant/AssistantWorkspace"))),
};

const panels = {
  versions: () => import("@/pages/versions/chunks"),
  downloads: () => import("@/pages/downloads/chunks"),
  settings: () => import("@/pages/settings/chunks"),
  assistant: () => import("@/pages/assistant/chunks"),
};

export function warmPanels(page: SubPage) {
  void panels[page]().then((chunks) => {
    for (const chunk of Object.values(chunks)) void chunk.preload();
  }).catch(() => { /* Navigation retries a failed speculative registry import. */ });
}

export function warmPage(page: SubPage) {
  void routes[page].preload();
  warmPanels(page);
}
