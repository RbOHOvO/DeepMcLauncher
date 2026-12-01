//! Share dynamic versions imports between navigation intent and idle warming.
import { preloadable } from "@/components/preloadable";
import { loadWithStyles } from "@/components/workspaceStyles";

export const SettingsTab = preloadable(() => import("./SettingsTab"));
export const SavesTab = preloadable(() => import("./SavesTab"));
export const ShotsTab = preloadable(() => import("./ShotsTab"));
export const SnapshotsTab = preloadable(() => import("./SnapshotsTab"));
export const LogsTab = preloadable(() => import("./LogsTab"));
export const NotesTab = preloadable(() => import("./NotesTab"));
export const ExportPackPanel = preloadable(() => import("./ExportPackPanel"));
export const LoaderChangeCard = preloadable(() => import("./LoaderChangeCard"));
export const PreflightPanel = preloadable(async () => ({
  default: (await loadWithStyles("preflight", () => import("./PreflightPanel"))).PreflightPanel,
}));
export const ModsDepsPanel = preloadable(() => import("./ModsDepsPanel"));
export const PackFiles = preloadable(() => import("./PackFiles"));
