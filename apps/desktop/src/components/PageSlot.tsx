/** 静态直载并常驻保活四大工作区，消除切页时的 Suspense 等待闪烁。 */
import AssistantPage from "@/pages/assistant/AssistantPage";
import DownloadsPage from "@/pages/downloads/DownloadsPage";
import SettingsPage from "@/pages/settings/SettingsPage";
import VersionsPage from "@/pages/versions/VersionsPage";
import { useAppStore } from "@/state/store";
import type { NavPage } from "@/state/types";
import { NAV_ITEMS } from "./BrandRail";

interface PageSlotProps {
  page: Exclude<NavPage, "home">;
  active: boolean;
  tick: boolean;
}

function fromHomeVersions(): boolean {
  try { return sessionStorage.getItem("dmc.versions.fromHome") === "1"; }
  catch { return false; }
}

export function PageSlot({ page, active, tick }: PageSlotProps) {
  const { state, navigate } = useAppStore();
  const label = NAV_ITEMS.find((entry) => entry.page === page)?.label;
  const suffix = tick ? " tick" : "";
  const showBackHome = page === "versions" && fromHomeVersions();
  const telemetry = page === "versions"
    ? `${state.instances.length} 个版本${state.runningInstances.length ? ` · ${state.runningInstances.length} 个运行中` : ""}`
    : page === "downloads" && state.tasks.size > 0 ? `${state.tasks.size} 个任务进行中`
      : "";

  function backHome() {
    try { sessionStorage.removeItem("dmc.versions.fromHome"); } catch { /* 仍可返回首页。 */ }
    navigate("home");
  }

  return (
    <section
      className={`page subpage ${active ? "page-active" : "page-hidden"}`}
      id={page}
      aria-labelledby={`${page}-title`}
      aria-hidden={!active}
      inert={!active}
    >
      <i className={`cross cross-l${suffix}`} aria-hidden="true" />
      <header className="sub-head">
        <h1 id={`${page}-title`}>{label}</h1>
        {telemetry && <span className="telemetry">{telemetry}</span>}
        {showBackHome && <button type="button" className="btn back-home" onClick={backHome}>← 返回首页</button>}
        <strong lang="en">{page.toUpperCase()}</strong>
      </header>
      <div className="work">
        {page === "versions" && <VersionsPage />}
        {page === "downloads" && <DownloadsPage />}
        {page === "assistant" && <AssistantPage />}
        {page === "settings" && <SettingsPage />}
      </div>
    </section>
  );
}
