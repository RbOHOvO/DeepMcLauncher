//! 管理版本库与按需加载、保留编辑状态的七个工作区。
import { preloadOnIntent } from "@/components/preloadable";
import { ModsDepsPanel, PackFiles, SettingsTab, SavesTab, ShotsTab, SnapshotsTab, LogsTab, NotesTab } from "./chunks";
import { memo, startTransition, Suspense, useCallback, useEffect, useLayoutEffect, useState, type JSX } from "react";
import { openInstanceSubdir } from "@/api/dmc";
import type { InstanceRecord, InstanceSubdirKind } from "@/api/types";
import { instanceNumber } from "@/components/HomePoster";
import { useInstallingInstanceIds } from "@/pages/downloads/installTracker";
import { prewarmInstanceWorkspace } from "@/state/prewarm";
import { useAppActions, useAppSelector } from "@/state/store";
import { useLauncherPrefs } from "@/state/launcherPrefs";
import { formatMemory } from "@/utils/format";
import { useOperation } from "./operations";
import { launchGame, launchStatus } from "./runHistory";
import { VersionLibrary } from "./VersionLibrary";
import ResourcesTab from "./ResourcesTab";
import type { SettingsActionPanel } from "./SettingsTab";

const tabs = [
  { name: "资源", subdir: "mods" as InstanceSubdirKind, preload: () => { void ModsDepsPanel.preload(); void PackFiles.preload(); } },
  { name: "版本设置", subdir: "root" as InstanceSubdirKind, preload: SettingsTab.preload },
  { name: "世界存档", subdir: "saves" as InstanceSubdirKind, preload: SavesTab.preload },
  { name: "截图", subdir: "screenshots" as InstanceSubdirKind, preload: ShotsTab.preload },
  { name: "配置快照", subdir: "root" as InstanceSubdirKind, preload: SnapshotsTab.preload },
  { name: "运行日志", subdir: "logs" as InstanceSubdirKind, preload: LogsTab.preload },
  { name: "版本笔记", subdir: "config" as InstanceSubdirKind, preload: NotesTab.preload },
] as const;

interface PendingSettingsIntent {
  instanceId: string;
  panel: Exclude<SettingsActionPanel, null>;
  nonce: number;
}

function Workspace({
  instance,
  number,
  installing,
  pendingIntent,
}: {
  instance: InstanceRecord;
  number: string;
  installing: boolean;
  pendingIntent: PendingSettingsIntent | null;
}) {
  const versionsActive = useAppSelector((s) => s.page === "versions");
  const defaultMemory = useAppSelector((s) => s.config?.default_memory_mb);
  const tabIntent = useAppSelector((s) => s.versionTabIntent);
  const prefs = useLauncherPrefs();
  const globalMemMb = defaultMemory ?? prefs.defaultMemoryMb;
  const matchedIntent = pendingIntent?.instanceId === instance.id ? pendingIntent : null;
  const requestedTab = tabIntent?.instanceId === instance.id && tabs[tabIntent.tabIndex]
    ? tabIntent.tabIndex : undefined;
  const initialTab = requestedTab ?? (matchedIntent ? 1 : 0);
  const [tab, setTab] = useState(initialTab);
  const [visitedTabs, setVisitedTabs] = useState<number[]>(() => [initialTab]);
  const [resourceDir, setResourceDir] = useState<InstanceSubdirKind>("mods");
  const { busy, error, run } = useOperation();
  const openTab = (index: number) => startTransition(() => {
    setTab(index);
    setVisitedTabs((prev) => prev.includes(index) ? prev : [...prev, index]);
  });
  useLayoutEffect(() => {
    if (matchedIntent) openTab(1);
  }, [matchedIntent]);
  useLayoutEffect(() => {
    if (requestedTab !== undefined) openTab(requestedTab);
  }, [requestedTab, tabIntent?.nonce]);
  const active = tabs[tab];
  const folderKind = tab === 0 ? resourceDir : active.subdir;
  return <div className="editor">
    <div className="version-head">
      <svg className="outnum" width={number.length * 62} viewBox={`0 0 ${number.length * 62} 98`}
        aria-label={`版本 ${number}`}><text x="2" y="83">{number}</text></svg>
      <div className="version-head-meta"><h2>{instance.name}</h2>
        <span className="mono muted">{instance.game.mc_version}{"\u2009/\u2009"}{instance.game.loader.toUpperCase()} {instance.game.loader_version}
          {"\u2009/\u2009"}{instance.runtime.memory_mode === "global"
            ? (globalMemMb >= 512 ? `跟随全局 (${formatMemory(globalMemMb)})` : "跟随全局 (自动)")
            : instance.runtime.memory_mode === "auto" ? "自动内存" : formatMemory(instance.runtime.max_memory_mb)}</span>
        {instance.group && <span className="badge">{instance.group}</span>}
      </div>
      <div className="main-actions">
        <button type="button" className="btn" onClick={() => {
          void openInstanceSubdir(instance.id, folderKind).catch(() => undefined);
        }}>打开文件夹</button>
        <button type="button" className="cta" disabled={!!busy || installing}
          title={installing ? "该版本正在安装中，完成后即可启动" : undefined}
          onClick={() => void run(launchStatus(instance), () => launchGame(instance))}>
          {installing ? "正在安装…" : "启动游戏"}
        </button>
      </div>
    </div>
    {busy && <p className="notice" role="status">{busy}</p>}
    {error && <p className="notice bad" role="alert">{error}</p>}
    <nav className="tabs" aria-label="版本工作区">
      {tabs.map(({ name, preload }, index) => <button type="button" key={name} className={`tab${index === tab ? " sel" : ""}`}
        aria-pressed={index === tab} {...preloadOnIntent(preload)} onClick={() => openTab(index)}>{name}</button>)}
    </nav>
    <Suspense fallback={null}>
      {visitedTabs.map((idx) => (
        <section key={idx} className="fillcol version-tab tab-fade" aria-label={tabs[idx].name}
          hidden={tab !== idx} aria-hidden={tab !== idx} inert={tab !== idx}>
          {idx === 0 && (
            <ResourcesTab
              instance={instance}
              active={versionsActive && tab === 0}
              installingCore={installing}
              onFolderKind={setResourceDir}
            />
          )}
          {idx === 1 && (
            <SettingsTab.Component
              instance={instance}
              requestedPanel={matchedIntent?.panel ?? null}
              requestedNonce={matchedIntent?.nonce}
            />
          )}
          {idx === 2 && <SavesTab.Component instance={instance} />}
          {idx === 3 && <ShotsTab.Component instance={instance} />}
          {idx === 4 && <SnapshotsTab.Component instance={instance} />}
          {idx === 5 && <LogsTab.Component instance={instance} active={versionsActive && tab === 5} />}
          {idx === 6 && <NotesTab.Component instance={instance} />}
        </section>
      ))}
    </Suspense>
  </div>;
}

function VersionsPage(): JSX.Element {
  const instances = useAppSelector((s) => s.instances);
  const selectedInstanceId = useAppSelector((s) => s.selectedInstanceId);
  const initialized = useAppSelector((s) => s.initialized);
  const { setSelectedInstanceId } = useAppActions();
  const installingIds = useInstallingInstanceIds();
  const [pendingIntent, setPendingIntent] = useState<PendingSettingsIntent | null>(null);
  const position = instances.findIndex((item) => item.id === selectedInstanceId);
  const instance = instances[position];
  const instanceId = instance?.id;
  useEffect(() => {
    if (instanceId) prewarmInstanceWorkspace(instanceId);
  }, [instanceId]);
  const openSettingsPanel = useCallback((instanceId: string, panel: PendingSettingsIntent["panel"]) => {
    setSelectedInstanceId(instanceId);
    setPendingIntent({ instanceId, panel, nonce: Date.now() });
  }, [setSelectedInstanceId]);
  return <div className="split v-layout">
    <VersionLibrary onOpenSettingsPanel={openSettingsPanel} />
    {instance ? <Workspace key={instance.id} instance={instance} number={instanceNumber(instance, position)}
      installing={installingIds.has(instance.id)} pendingIntent={pendingIntent} />
      : <div className="editor"><h2>{initialized ? "还没有已安装的版本" : "正在读取版本库…"}</h2>
        {initialized && <p className="blank">点击左侧「+ 安装新版本」挑选并安装游戏核心。</p>}</div>}
  </div>;
}

export default memo(VersionsPage);
