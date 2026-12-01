//! Share dynamic settings imports between navigation intent and idle warming.
import { loadWithStyles } from "@/components/workspaceStyles";
import { preloadable } from "@/components/preloadable";

export const AccountSection = preloadable(() => import("./AccountSection"));
export const AiModelsSection = preloadable(() => loadWithStyles("settings", () => import("./AiModelsSection")));
export const JavaSection = preloadable(() => import("./JavaSection"));
export const NetworkSection = preloadable(() => import("./NetworkSection"));
export const PluginsSection = preloadable(() => import("./PluginsSection"));
export const StorageSection = preloadable(() => import("./StorageSection"));
