//! Keep page chrome synchronous and retain each workspace after its first visit.
import { memo, Suspense } from "react";
import { useActiveTaskCount, useAppActions, useAppSelector } from "@/state/store";
import { RegistrationCross } from "./RegistrationCross";
import { routes, type SubPage } from "./workspaceRoutes";

const PAGE_LABELS: Record<SubPage, string> = {
  versions: "版本",
  downloads: "下载",
  assistant: "助手",
  settings: "设置",
};

interface PageSlotProps {
  page: SubPage;
  active: boolean;
}

function fromHomeVersions(): boolean {
  try { return sessionStorage.getItem("dmc.versions.fromHome") === "1"; }
  catch { return false; }
}

function DownloadsTelemetry() {
  const count = useActiveTaskCount();
  return count > 0 ? <span className="telemetry">{count} 个任务进行中</span> : null;
}

function VersionsTelemetry() {
  const count = useAppSelector((s) => s.instances.length);
  const running = useAppSelector((s) => s.runningInstances.length);
  return <span className="telemetry">{count} 个版本{running ? ` · ${running} 个运行中` : ""}</span>;
}

export const PageSlot = memo(function PageSlot({ page, active }: PageSlotProps) {
  const { navigate } = useAppActions();
  const Page = routes[page].Component;
  const label = PAGE_LABELS[page];
  const showBackHome = page === "versions" && fromHomeVersions();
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
      <RegistrationCross className="cross cross-l" />
      <header className="sub-head">
        <h1 id={`${page}-title`}>{label}</h1>
        {page === "versions" && <VersionsTelemetry />}
        {page === "downloads" && <DownloadsTelemetry />}
        {showBackHome && <button type="button" className="btn back-home" onClick={backHome}>← 返回首页</button>}
        <strong lang="en">{page.toUpperCase()}</strong>
      </header>
      <div className="work">
        <Suspense fallback={null}><Page /></Suspense>
      </div>
    </section>
  );
});
