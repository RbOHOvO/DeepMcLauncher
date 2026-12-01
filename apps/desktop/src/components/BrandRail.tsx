//! 渲染品牌印章与自动等距排布的主导航导轨，支持显隐切换与动态扩展左栏图标。
import { memo, useMemo, useSyncExternalStore } from "react";
import { ICONS } from "@/assets/icons";
import { LOGO_C2 } from "@/assets/logo";
import { withPrewarmData } from "@/state/idle";
import { shallowEqual, useAppActions, useAppSelector } from "@/state/store";
import type { CoreAppState, NavPage } from "@/state/types";
import { warmPage } from "./workspaceRoutes";
import { startWindowDrag } from "./WindowChrome";

export interface RailNavItem {
  id: string;
  page?: NavPage;
  label: string;
  icon: string;
  order: number;
  visible?: (state: CoreAppState) => boolean;
  onSelect?: () => void;
}

export const NAV_ITEMS: readonly RailNavItem[] = [
  { id: "home", page: "home", label: "首页", icon: ICONS.home, order: 100 },
  { id: "versions", page: "versions", label: "版本", icon: ICONS.versions, order: 200 },
  { id: "downloads", page: "downloads", label: "下载", icon: ICONS.downloads, order: 300 },
  {
    id: "assistant", page: "assistant", label: "助手", icon: ICONS.assistant, order: 400,
  },
  { id: "settings", page: "settings", label: "设置", icon: ICONS.settings, order: 900 },
];

const RAIL_CENTER = 432;
const RAIL_BASE_SPAN = 470.8;
const RAIL_MAX_SPAN = 550;
const RAIL_MAX_PITCH = 132;
const RAIL_MIN_PITCH = 76;

export interface RailLayout {
  scrollable: boolean;
  itemHeight: number;
  positions: number[];
}

export function computeRailLayout(count: number): RailLayout {
  if (count <= 0) return { scrollable: false, itemHeight: 68, positions: [] };
  if (count === 1) return { scrollable: false, itemHeight: 68, positions: [RAIL_CENTER] };
  if (count <= 5) {
    const pitch = Math.min(RAIL_MAX_PITCH, RAIL_BASE_SPAN / (count - 1));
    const start = RAIL_CENTER - (pitch * (count - 1)) / 2;
    return {
      scrollable: false,
      itemHeight: 68,
      positions: Array.from({ length: count }, (_, i) => Number((start + i * pitch).toFixed(2))),
    };
  }
  const expandedPitch = RAIL_MAX_SPAN / (count - 1);
  if (expandedPitch >= RAIL_MIN_PITCH) {
    const pitch = Math.min(104, expandedPitch);
    const start = RAIL_CENTER - (pitch * (count - 1)) / 2;
    const itemHeight = pitch < 84 ? 58 : pitch < 96 ? 62 : 66;
    return {
      scrollable: false,
      itemHeight,
      positions: Array.from({ length: count }, (_, i) => Number((start + i * pitch).toFixed(2))),
    };
  }
  return { scrollable: true, itemHeight: 58, positions: [] };
}

let customItems: RailNavItem[] = [];
const railListeners = new Set<() => void>();

/** 动态注册新的左栏导航图标（默认排在「设置」上方），返回注销函数。 */
export function registerRailItem(item: Omit<RailNavItem, "order"> & { order?: number }): () => void {
  const entry: RailNavItem = { ...item, order: item.order ?? 500 };
  customItems = [...customItems.filter((existing) => existing.id !== entry.id), entry];
  for (const listener of railListeners) listener();
  return () => {
    customItems = customItems.filter((existing) => existing.id !== entry.id);
    for (const listener of railListeners) listener();
  };
}

function subscribeRail(listener: () => void) {
  railListeners.add(listener);
  return () => { railListeners.delete(listener); };
}

export const BrandRail = memo(function BrandRail({ inert }: { inert: boolean }) {
  const extras = useSyncExternalStore(subscribeRail, () => customItems);
  const { navigate } = useAppActions();
  const candidates = useMemo(() => [...NAV_ITEMS, ...extras].sort((a, b) => a.order - b.order), [extras]);
  // Visibility predicates may read any field. A stable bit mask isolates unrelated updates.
  const visibility = useAppSelector((state) => candidates.map((item) =>
    !item.visible || item.visible(state) ? "1" : "0").join(""));
  const visibleItems = useMemo(() => candidates.filter((_, i) => visibility[i] === "1"), [candidates, visibility]);
  const layout = useMemo(() => computeRailLayout(visibleItems.length), [visibleItems.length]);
  const { page, selectedInstanceId, mirrors, instances, aiEnabled } = useAppSelector((s) => ({
    page: s.page, selectedInstanceId: s.selectedInstanceId, mirrors: s.config?.mirrors,
    instances: s.instances, aiEnabled: s.capabilities.features.ai_workbench,
  }), shallowEqual);
  const activeIndex = visibleItems.findIndex((item) => item.page === page);
  const activeTop = activeIndex >= 0 ? layout.positions[activeIndex] : undefined;

  function warmNav(item: RailNavItem) {
    if (!item.page || item.page === "home" || (item.page === "assistant" && !aiEnabled)) return;
    warmPage(item.page);
    withPrewarmData((data) => {
      if (item.page === "versions") {
        if (selectedInstanceId) data.prewarmInstanceWorkspace(selectedInstanceId);
      } else if (item.page === "downloads") {
        const hasAnyMirror = Boolean((mirrors?.bmclapi.enabled ?? true) || (mirrors?.mojang.enabled ?? true));
        const selected = instances.find((entry) => entry.id === selectedInstanceId);
        data.prewarmDownloadsMarket({ mcVersion: selected?.game.mc_version, hasAnyMirror });
      } else if (item.page === "assistant") {
        data.prewarmAssistantPage(selectedInstanceId);
      } else if (item.page === "settings") {
        data.prewarmSettingsData();
      }
    });
  }

  function activate(item: RailNavItem) {
    try { sessionStorage.removeItem("dmc.versions.fromHome"); } catch { /* 导航不受存储影响。 */ }
    if (item.onSelect) item.onSelect();
    else if (item.page) navigate(item.page);
  }

  const buttons = visibleItems.map((item, idx) => (
    <button type="button" key={item.id} className={layout.scrollable ? "rail-item is-flow" : "rail-item"}
      data-tab={item.id} style={{ top: layout.positions[idx], height: layout.itemHeight }}
      aria-label={`${String(idx + 1).padStart(2, "0")} ${item.label}`}
      aria-current={item.page === page ? "page" : undefined}
      onPointerEnter={() => warmNav(item)} onFocus={() => warmNav(item)} onClick={() => activate(item)}>
      <span className="icon" dangerouslySetInnerHTML={{ __html: item.icon }} />
      <span>{item.label}</span>
    </button>
  ));
  return (
    <nav className="rail" aria-label="主导航" inert={inert}
      onMouseDown={(event) => { if (event.target === event.currentTarget) startWindowDrag(event); }}>
      <svg className="definitions" xmlns="http://www.w3.org/2000/svg" aria-hidden="true">
        <defs dangerouslySetInnerHTML={{ __html: LOGO_C2 }} />
      </svg>
      <button type="button" className="brand seal" aria-label="DeepMinecraft 首页" data-tab="home" onClick={() => navigate("home")}>
        <svg aria-hidden="true"><use id="brand-mark" href="#logo-S" /></svg>
      </button>
      {!layout.scrollable && activeTop !== undefined && (
        <span className="rail-indicator" aria-hidden="true" style={{ top: activeTop - 18 }} />
      )}
      {layout.scrollable ? <div className="rail-scroll">{buttons}</div> : buttons}
    </nav>
  );
});
