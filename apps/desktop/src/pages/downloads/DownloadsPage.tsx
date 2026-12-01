//! 下载工作区入口，提供七大带图标一级页签（含数据包、整合包紧邻导入整合包）、目标版本切换与下载源胶囊。
import { preloadOnIntent } from "@/components/preloadable";
import { ContentTab, ProjectDrawer, ImportPackTab } from "./chunks";
import { memo, startTransition, Suspense, useEffect, useLayoutEffect, useState, type JSX } from "react";
import { prewarmDownloadsMarket } from "@/state/prewarm";
import { useActiveTaskCount, shallowEqual, useAppActions, useAppSelector } from "@/state/store";
import { openSettingsSection } from "@/components/accountHelpers";
import { SwSelect } from "@/components/SwSelect";
import { instanceNumber } from "@/components/HomePoster";
import { DOWNLOAD_TABS, type DownloadTab } from "./dlMeta";
import { consumeRequestedDestination, subscribeDownloadDestination, type Category } from "./navigation";
import CoreTab from "./CoreTab";

function warmTab(tab: DownloadTab) {
  if (tab === "import") void ImportPackTab.preload();
  else if (tab !== "core") {
    void ContentTab.preload();
    void ProjectDrawer.preload();
  }
}

function ActiveTaskBadge() {
  const count = useActiveTaskCount();
  return count > 0 ? <span className="dl-tab-badge">{count}</span> : null;
}

interface Prefill { epoch: number; target: boolean; query: string }
const CONTENT_TABS: readonly Category[] = ["mod", "shader", "resourcepack", "datapack", "modpack"];

function DownloadsPage(): JSX.Element {
  const { active, mirrors, instances, selectedInstanceId } = useAppSelector((s) => ({
    active: s.page === "downloads",
    mirrors: s.config?.mirrors,
    instances: s.instances,
    selectedInstanceId: s.selectedInstanceId,
  }), shallowEqual);
  const { navigate, setSelectedInstanceId } = useAppActions();
  const [tab, setTab] = useState<DownloadTab>("core");
  const [visitedTabs, setVisitedTabs] = useState<DownloadTab[]>(() => [tab]);
  const [prefills, setPrefills] = useState<Partial<Record<Category, Prefill>>>({});
  const target = instances.find((entry) => entry.id === selectedInstanceId);
  const bmcl = mirrors?.bmclapi.enabled ?? true;
  const mojang = mirrors?.mojang.enabled ?? true;
  const paused = !bmcl && !mojang;
  const mirrorText = bmcl && mojang ? "BMCLAPI · 官方" : bmcl ? "BMCLAPI" : mojang ? "Mojang 官方" : "已暂停";
  const createsNew = tab === "core" || tab === "modpack" || tab === "import";
  const targetMcVersion = target?.game.mc_version;

  useEffect(() => {
    prewarmDownloadsMarket({ mcVersion: targetMcVersion, hasAnyMirror: !paused });
  }, [paused, targetMcVersion]);

  function openTab(next: DownloadTab) {
    setTab(next);
    setVisitedTabs((prev) => prev.includes(next) ? prev : [...prev, next]);
  }

  useLayoutEffect(() => {
    const sync = () => {
      const requested = consumeRequestedDestination();
      if (requested) {
        startTransition(() => {
          openTab(requested.tab);
          if (requested.tab !== "import") {
            const { tab, prefillTarget, query } = requested;
            setPrefills((prev) => ({ ...prev, [tab]: {
              epoch: (prev[tab]?.epoch ?? 0) + 1, target: prefillTarget, query,
            } }));
          }
        });
      }
    };
    if (active) sync();
    return subscribeDownloadDestination(() => {
      if (active) sync();
    });
  }, [active]);

  return <div className="fillcol downloads-work">
    <div className="downloads-top">
      <nav className="tabs" aria-label="下载分区">
        {DOWNLOAD_TABS.map((item) => <button key={item.id} className={`tab ${item.id === tab ? "sel" : ""}`}
          aria-pressed={item.id === tab} {...preloadOnIntent(() => warmTab(item.id))}
          onClick={() => startTransition(() => openTab(item.id))}>
          <span className="dl-tab-ico" dangerouslySetInnerHTML={{ __html: item.icon }} />
          <span>{item.label}</span>
          {item.id === "import" && <ActiveTaskBadge />}
        </button>)}
      </nav>
      <div className="tools">
        {createsNew ? <span className="badge">新建独立版本</span> : <>
          <span className="micro">安装到</span>
          <SwSelect label="安装目标版本" variant="target-sel" alignRight
            options={instances.map((item, index) => ({
              value: item.id,
              label: `${instanceNumber(item, index)}　${item.name}`,
            }))}
            value={target?.id ?? ""} onChange={setSelectedInstanceId} />
        </>}
        <button type="button" className={`mono mirror-pill ${paused ? "bad" : "good"}`}
          title="前往设置调整下载通道" onClick={() => { openSettingsSection("network"); navigate("settings"); }}>
          <i className="dot" aria-hidden="true" />{mirrorText}
        </button>
      </div>
    </div>
    {paused && tab !== "import" && <div className="notice bad dl-top-alert">
      <span>下载源已全部暂停，点击右上角状态标签可前往「设置 → 下载网络」重新启用。</span>
    </div>}
    <Suspense fallback={null}>
      {visitedTabs.includes("core") && (
        <div className="fillcol dl-tab-panel tab-fade" hidden={tab !== "core"} aria-hidden={tab !== "core"} inert={tab !== "core"}>
          <CoreTab />
        </div>
      )}
      {CONTENT_TABS.filter((cat) => visitedTabs.includes(cat)).map((cat) => (
        <div key={cat} className="fillcol dl-tab-panel tab-fade" hidden={tab !== cat} aria-hidden={tab !== cat} inert={tab !== cat}>
          <ContentTab.Component key={`${cat}:${prefills[cat]?.epoch ?? 0}`} category={cat} target={target}
            prefill={prefills[cat]?.target} initialQuery={prefills[cat]?.query} />
        </div>
      ))}
      {visitedTabs.includes("import") && (
        <div className="fillcol dl-tab-panel tab-fade" hidden={tab !== "import"} aria-hidden={tab !== "import"} inert={tab !== "import"}>
          <ImportPackTab.Component />
        </div>
      )}
    </Suspense>
  </div>;
}

export default memo(DownloadsPage);
