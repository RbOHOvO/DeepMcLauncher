/** 下载工作区入口，提供七大带图标一级页签（含数据包、整合包紧邻导入整合包）、目标版本切换与下载源胶囊。 */
import { useEffect, useState, type JSX } from "react";
import { useAppStore } from "@/state/store";
import { openSettingsSection } from "@/components/accountHelpers";
import { SwSelect } from "@/components/SwSelect";
import { instanceNumber } from "@/components/HomePoster";
import { DOWNLOAD_TABS, type DownloadTab } from "./dlMeta";
import { consumeRequestedDestination, subscribeDownloadDestination } from "./navigation";
import CoreTab from "./CoreTab";
import ContentTab from "./ContentTab";
import ImportPackTab from "./ImportPackTab";
import "./downloads.css";

export default function DownloadsPage(): JSX.Element {
  const { state, navigate, setSelectedInstanceId } = useAppStore();
  const [tab, setTab] = useState<DownloadTab>(() => consumeRequestedDestination() ?? "core");
  const [prefillEpoch, setPrefillEpoch] = useState(0);
  const target = state.instances.find((entry) => entry.id === state.selectedInstanceId);
  const activeTaskCount = state.tasks.size;
  const mirrors = state.config?.mirrors;
  const bmcl = mirrors?.bmclapi.enabled ?? true;
  const mojang = mirrors?.mojang.enabled ?? true;
  const paused = !bmcl && !mojang;
  const mirrorText = bmcl && mojang ? "BMCLAPI · 官方" : bmcl ? "BMCLAPI" : mojang ? "Mojang 官方" : "已暂停";
  const createsNew = tab === "core" || tab === "modpack" || tab === "import";

  useEffect(() => {
    const sync = () => {
      const requested = consumeRequestedDestination();
      if (requested) {
        setTab(requested);
        setPrefillEpoch((n) => n + 1);
      }
    };
    if (state.page === "downloads") sync();
    return subscribeDownloadDestination(() => {
      if (state.page === "downloads") sync();
    });
  }, [state.page]);

  return <div className="fillcol downloads-work">
    <div className="downloads-top">
      <nav className="tabs" aria-label="下载分区">
        {DOWNLOAD_TABS.map((item) => <button key={item.id} className={`tab ${item.id === tab ? "sel" : ""}`}
          aria-pressed={item.id === tab} onClick={() => setTab(item.id)}>
          <span className="dl-tab-ico" dangerouslySetInnerHTML={{ __html: item.icon }} />
          <span>{item.label}</span>
          {item.id === "import" && activeTaskCount > 0 && <span className="dl-tab-badge">{activeTaskCount}</span>}
        </button>)}
      </nav>
      <div className="tools">
        {createsNew ? <span className="badge">新建独立版本</span> : <>
          <span className="micro">安装到</span>
          <SwSelect label="安装目标版本" variant="target-sel" alignRight
            options={state.instances.map((item, index) => ({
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
    {tab === "core" && <CoreTab />}
    {(tab === "mod" || tab === "shader" || tab === "resourcepack" || tab === "datapack" || tab === "modpack") && (
      <ContentTab key={`${tab}:${prefillEpoch}`} category={tab} target={target} />
    )}
    {tab === "import" && <ImportPackTab />}
  </div>;
}
