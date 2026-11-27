/** 版本库与七页工作区（资源/设置/存档/截图/快照/日志/笔记），严格对齐锁定稿。 */
import { useState, type JSX } from "react";
import { openInstanceSubdir } from "@/api/dmc";
import type { InstanceRecord, InstanceSubdirKind } from "@/api/types";
import { instanceNumber } from "@/components/HomePoster";
import { useAppStore } from "@/state/store";
import { launchStatus, useOperation } from "./operations";
import { launchGame } from "./runHistory";
import { VersionLibrary } from "./VersionLibrary";
import ResourcesTab from "./ResourcesTab";
import SettingsTab from "./SettingsTab";
import SavesTab from "./SavesTab";
import ShotsTab from "./ShotsTab";
import SnapshotsTab from "./SnapshotsTab";
import LogsTab from "./LogsTab";
import NotesTab from "./NotesTab";
import "./versions.css";

const tabs = [
  { name: "资源", subdir: "mods" as InstanceSubdirKind },
  { name: "版本设置", subdir: "root" as InstanceSubdirKind },
  { name: "世界存档", subdir: "saves" as InstanceSubdirKind },
  { name: "截图", subdir: "screenshots" as InstanceSubdirKind },
  { name: "配置快照", subdir: "root" as InstanceSubdirKind },
  { name: "运行日志", subdir: "logs" as InstanceSubdirKind },
  { name: "版本笔记", subdir: "config" as InstanceSubdirKind },
] as const;

function Workspace({ instance, number }: { instance: InstanceRecord; number: string }) {
  const [tab, setTab] = useState(0);
  const [resourceDir, setResourceDir] = useState<InstanceSubdirKind>("mods");
  const { busy, error, run } = useOperation();
  const active = tabs[tab];
  const folderKind = tab === 0 ? resourceDir : active.subdir;
  return <div className="editor">
    <div className="version-head">
      <svg className="outnum" width={number.length * 62} viewBox={`0 0 ${number.length * 62} 98`}
        aria-label={`版本 ${number}`}><text x="2" y="83">{number}</text></svg>
      <div className="version-head-meta"><h2>{instance.name}</h2>
        <span className="mono muted">{instance.game.mc_version} / {instance.game.loader.toUpperCase()} {instance.game.loader_version}
          {" / "}{instance.runtime.memory_mode === "auto" ? "自动内存" : `${instance.runtime.max_memory_mb} MiB`}</span>
        {instance.group && <span className="badge">{instance.group}</span>}
      </div>
      <div className="main-actions">
        <button type="button" className="btn" onClick={() => {
          void openInstanceSubdir(instance.id, folderKind).catch(() => undefined);
        }}>打开文件夹</button>
        <button type="button" className="cta" disabled={!!busy} onClick={() => void run(launchStatus(instance),
          () => launchGame(instance.id))}>启动游戏</button>
      </div>
    </div>
    {busy && <p className="notice" role="status">{busy}</p>}
    {error && <p className="notice bad" role="alert">{error}</p>}
    <nav className="tabs" aria-label="版本工作区">
      {tabs.map(({ name }, index) => <button type="button" key={name} className={`tab${index === tab ? " sel" : ""}`}
        aria-pressed={index === tab} onClick={() => setTab(index)}>{name}</button>)}
    </nav>
    <section className="fillcol version-tab tab-fade" key={tab} aria-label={active.name}>
      {tab === 0 && <ResourcesTab instance={instance} onFolderKind={setResourceDir} />}
      {tab === 1 && <SettingsTab instance={instance} />}
      {tab === 2 && <SavesTab instance={instance} />}
      {tab === 3 && <ShotsTab instance={instance} />}
      {tab === 4 && <SnapshotsTab instance={instance} />}
      {tab === 5 && <LogsTab instance={instance} />}
      {tab === 6 && <NotesTab instance={instance} />}
    </section>
  </div>;
}

export default function VersionsPage(): JSX.Element {
  const { state } = useAppStore();
  const position = state.instances.findIndex((item) => item.id === state.selectedInstanceId);
  const instance = state.instances[position];
  return <div className="split v-layout">
    <VersionLibrary />
    {instance ? <Workspace key={instance.id} instance={instance} number={instanceNumber(instance, position)} />
      : <div className="editor"><h2>{state.initialized ? "还没有已安装的版本" : "正在读取版本库…"}</h2>
        {state.initialized && <p className="blank">点击左侧「+ 安装新版本」挑选并安装游戏核心。</p>}</div>}
  </div>;
}
