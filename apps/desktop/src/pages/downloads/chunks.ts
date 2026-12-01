//! Share dynamic downloads imports between navigation intent and idle warming.
import { preloadable } from "@/components/preloadable";

export const ContentTab = preloadable(() => import("./ContentTab"));
export const ImportPackTab = preloadable(() => import("./ImportPackTab"));
export const ProjectDrawer = preloadable(() => import("./ProjectDrawer"));
