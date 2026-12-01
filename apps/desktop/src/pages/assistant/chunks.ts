/** 供导航、悬停与空闲预加载共用的助手面板入口。 */
import { preloadable } from "@/components/preloadable";
import { loadWithStyles } from "@/components/workspaceStyles";

export const ChatStream = preloadable(async () => ({
  default: (await import("./chat/ChatStream")).ChatStream,
}));
export const ToolsDrawer = preloadable(async () => ({
  default: (await loadWithStyles("tools", () => import("./tools/ToolsDrawer"))).ToolsDrawer,
}));
export const McpPluginsTab = preloadable(async () => ({
  default: (await import("./tools/McpPluginsTab")).McpPluginsTab,
}));
export const PresetEditor = preloadable(async () => ({
  default: (await import("./tools/PresetEditor")).PresetEditor,
}));
export const MemoryNotesTab = preloadable(async () => ({
  default: (await import("./tools/MemoryNotesTab")).MemoryNotesTab,
}));
export const SkillsPluginsTab = preloadable(async () => ({
  default: (await import("./tools/SkillsPluginsTab")).SkillsPluginsTab,
}));
