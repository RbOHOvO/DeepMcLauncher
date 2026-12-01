/** 组合会话侧栏、工具抽屉与对话区，切换工具时保留草稿和滚动位置。 */
import { ChatStream, ToolsDrawer } from "./chunks";
import { memo, startTransition, Suspense, useCallback, useEffect, useMemo, useState, useSyncExternalStore, type JSX } from "react";
import { AiModelsSection } from "@/pages/settings/chunks";
import { openSettingsSection } from "@/components/accountHelpers";
import { aiPluginsKey, aiProfilesKey, useCachedQuery } from "@/state/dataCache";
import { useLauncherPrefs } from "@/state/launcherPrefs";
import { shallowEqual, useAppActions, useAppSelector } from "@/state/store";
import { EmptyScopeWorkspace, useInstanceBrief } from "./InstanceBriefCard";
import { SessionSidebar } from "./SessionSidebar";
import { SidebarToggleGlyph } from "./SidebarIcons";
import type { PluginTab } from "./tools/ToolsDrawer";
import { computeTelemetry, EMPTY_TELEMETRY, type SessionTelemetry } from "./chatRecords";
import { fetchPlugins } from "./pluginActions";
import type { PluginsSnapshot } from "./pluginTypes";
import { sessionTitle, summaryKey } from "./sessionActions";
import { sessionKey, type HarnessMode, type ReasoningEffort } from "./sessionTypes";
import { getRunningKeysSnapshot, liveInputFor, subscribeRunningKeys } from "./turnStream";
import { useAssistantNavigation } from "./useAssistantNavigation";
import { loadProfiles, useAssistantSessions } from "./useAssistantSessions";

const SIDEBAR_KEY = "dmc.assistant.sidebar-collapsed.v1";

function readSidebarCollapsed(): boolean {
  try {
    return localStorage.getItem(SIDEBAR_KEY) === "1";
  } catch {
    return false;
  }
}

function AssistantWorkspace(): JSX.Element {
  const enabled = useAppSelector((s) => s.capabilities.features.ai_workbench);
  if (enabled) return <OnlineWorkspace />;
  return <section className="settings-workspace fillcol scroll" aria-label="离线助手工作台">
    <div className="st-lead"><h2>离线助手工作台</h2></div>
    <Suspense fallback={null}><AiModelsSection.Component offline /></Suspense>
  </section>;
}

const NO_PROFILES: Awaited<ReturnType<typeof loadProfiles>>["profiles"] = [];

function OnlineWorkspace(): JSX.Element {
  const { selectedInstanceId, active, instances, assistantTarget, pendingAiFeedback, pendingL3 } = useAppSelector((s) => ({
    selectedInstanceId: s.selectedInstanceId,
    active: s.page === "assistant",
    instances: s.instances,
    assistantTarget: s.assistantTarget,
    pendingAiFeedback: s.pendingAiFeedback,
    pendingL3: s.pendingL3,
  }), shallowEqual);
  const { navigate, setSelectedInstanceId, pushToast, consumeAssistantTarget } = useAppActions();
  const prefs = useLauncherPrefs();
  const pendingSessionIds = useMemo(() => {
    const ids = new Set([...pendingAiFeedback.values()].map(({ session_id }) => session_id));
    for (const { origin_session_id } of pendingL3) if (origin_session_id) ids.add(origin_session_id);
    return ids;
  }, [pendingAiFeedback, pendingL3]);
  const navigation = useAssistantNavigation({
    selectedInstanceId, active, instances, assistantTarget, consumeAssistantTarget, pendingSessionIds,
  });
  const {
    scope, scopes, selectedScope, sessions, labels, scopedSession, drafting, draftFocus,
    working, error, listError, changeScope, refreshSessions,
  } = navigation;
  const profileQuery = useCachedQuery(aiProfilesKey(), loadProfiles);
  const profiles = profileQuery.data?.profiles;
  const profileError = profileQuery.error ?? "";
  const [mode, setMode] = useState<HarnessMode>(() => prefs.defaultMode);
  const [effort, setEffort] = useState<ReasoningEffort>("auto");
  const [chosenProfile, setChosenProfile] = useState("");
  const runningKeys = useSyncExternalStore(subscribeRunningKeys, getRunningKeysSnapshot);
  const [telemetry, setTelemetry] = useState<SessionTelemetry>(EMPTY_TELEMETRY);
  const [sidebarCollapsed, setSidebarCollapsed] = useState(readSidebarCollapsed);
  const [toolsOpen, setToolsOpen] = useState(false);
  const [toolsTab, setToolsTab] = useState<PluginTab>("builtin");
  const [searchFocus, setSearchFocus] = useState(0);

  const pluginsQuery = useCachedQuery<PluginsSnapshot>(aiPluginsKey(), fetchPlugins);
  const builtinCount = pluginsQuery.data?.builtin_tools.length ?? 35;
  const activeExtCount = (pluginsQuery.data?.mcp_servers.filter((s) => s.enabled).length ?? 0)
    + (pluginsQuery.data?.skills.filter((s) => s.enabled).length ?? 0);
  const pluginBadge = activeExtCount > 0 ? `${builtinCount}+${activeExtCount}` : String(builtinCount);
  const toggleTools = useCallback(() => {
    startTransition(() => {
      setToolsTab("builtin");
      setToolsOpen((open) => !open);
    });
  }, []);
  const openMemory = useCallback(() => {
    startTransition(() => {
      setToolsTab("memory");
      setToolsOpen(true);
    });
  }, []);
  const closeTools = useCallback(() => setToolsOpen(false), []);

  const toggleSidebar = useCallback(() => {
    setSidebarCollapsed((prev) => {
      const next = !prev;
      try { localStorage.setItem(SIDEBAR_KEY, next ? "1" : "0"); } catch { /* 保持内存态 */ }
      return next;
    });
  }, []);

  useEffect(() => {
    if (!active) return;
    const onKey = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && !e.shiftKey && !e.altKey && e.key.toLowerCase() === "b") {
        e.preventDefault();
        toggleSidebar();
      } else if ((e.metaKey || e.ctrlKey) && !e.shiftKey && !e.altKey && e.key.toLowerCase() === "k") {
        e.preventDefault();
        setSidebarCollapsed(false);
        try { localStorage.setItem(SIDEBAR_KEY, "0"); } catch { /* 保持内存态 */ }
        setSearchFocus((n) => n + 1);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [active, toggleSidebar]);

  const updateTelemetry = useCallback((next: SessionTelemetry) => {
    setTelemetry((previous) => shallowEqual(previous, next) ? previous : next);
  }, []);

  useEffect(() => {
    if (scopedSession) return;
    const active = profiles?.find((p) => p.is_active) ?? profiles?.[0];
    setTelemetry(computeTelemetry([], active));
  }, [profiles, scopedSession]);

  const {
    quickSend, openSearchHit, branchAndSend, open, fork, forkSummary, exportSummary, updateLabel, remove,
  } = useAssistantSessions(navigation, closeTools, chosenProfile, mode, effort);

  function create() {
    closeTools();
    setMode(prefs.defaultMode);
    navigation.beginDraft();
  }

  function configure() {
    openSettingsSection("ai");
    navigate("settings");
  }

  function openVersionPage(instanceId: string) {
    setSelectedInstanceId(instanceId);
    navigate("versions");
  }

  const notify = useCallback((message: string) => pushToast({ tone: "info", message }), [pushToast]);

  const activeKey = scopedSession && sessionKey(scopedSession.scope, scopedSession.session_id);
  const activeSummary = sessions.find((item) => summaryKey(item) === activeKey);
  const activeLabel = activeKey ? labels[activeKey] : undefined;
  const activeArchived = Boolean(activeLabel?.archived);
  const liveTitle = activeKey ? liveInputFor(activeKey) : undefined;
  const title = activeSummary ? sessionTitle(activeSummary, activeLabel, liveTitle) : liveTitle ?? "新会话";
  // scopedSession 已通过导航层的作用域校验，可以直接使用选择器的当前标签。
  const scopeLabel = selectedScope.label;
  const effectiveScope = scopedSession?.scope ?? scope;
  const boundInstance = effectiveScope.kind === "instance"
    ? instances.find((item) => item.id === effectiveScope.instance_id)
    : undefined;
  const instanceBrief = useInstanceBrief(boundInstance);

  const availableProfiles = profiles?.length ? profiles : undefined;
  function toggleArchive() {
    if (!activeKey) return;
    updateLabel(activeKey, activeArchived ? { archived: false } : { archived: true, pinned: false });
  }
  const onboarding = <section className="a-onboard">
    <h2>尚未配置模型</h2>
    <p>填写接口地址与 API Key 即可启用助手。</p>
    <button type="button" className="btn" onClick={configure}>配置模型</button>
  </section>;

  return <div className={`split a-layout assistant-workspace${sidebarCollapsed ? " collapsed" : ""}`}
    data-dev-telemetry={prefs.devTelemetry}>
    <div className="a-side-shell" aria-hidden={sidebarCollapsed || undefined}
      {...(sidebarCollapsed ? { inert: true } : {})}>
      <SessionSidebar
        scopeValue={selectedScope.value}
        scopes={scopes}
        sessions={sessions}
        labels={labels}
        activeKey={activeKey}
        drafting={drafting || !scopedSession}
        runningKeys={runningKeys}
        pendingSessionIds={pendingSessionIds}
        busy={working}
        toolsOpen={toolsOpen}
        pluginBadge={pluginBadge}
        telemetry={telemetry}
        searchFocusSignal={searchFocus}
        onScope={changeScope}
        onOpen={open}
        onOpenSearchHit={openSearchHit}
        onCreate={create}
        onToggleSidebar={toggleSidebar}
        onToggleTools={toggleTools}
        onLabel={updateLabel}
        onForkSummary={forkSummary}
        onExportSummary={exportSummary}
        onDelete={remove}
        onConfigure={configure}
      />
    </div>
    <div className="a-workspace-main">
      <Suspense fallback={null}>
        {toolsOpen && (
          <ToolsDrawer.Component
            sidebarCollapsed={sidebarCollapsed}
            instances={instances}
            initialTab={toolsTab}
            boundInstanceId={boundInstance?.id}
            onToggleSidebar={toggleSidebar}
            onClose={closeTools}
            onToast={notify}
          />
        )}
        <div className="a-chat-host" hidden={toolsOpen}>
          {(error || listError) && <p className="notice bad a-page-status" role="status">{error || listError}</p>}
          {scopedSession && (availableProfiles || pendingSessionIds.has(scopedSession.session_id) || scopedSession.recovering) && <ChatStream.Component
            key={activeKey}
            initial={scopedSession}
            expectedScope={scope}
            isCurrentSession={navigation.isCurrentSession}
            title={title}
            scopeLabel={scopeLabel}
            instance={boundInstance}
            brief={instanceBrief}
            archived={activeArchived}
            sidebarCollapsed={sidebarCollapsed}
            profiles={availableProfiles ?? NO_PROFILES}
            chosenProfile={chosenProfile}
            mode={mode}
            effort={effort}
            onSelectProfile={setChosenProfile}
            onMode={setMode}
            onEffort={setEffort}
            onToggleSidebar={toggleSidebar}
            onToggleTools={toggleTools}
            onOpenMemory={openMemory}
            onSettled={refreshSessions}
            onCreate={create}
            onToggleArchive={toggleArchive}
            onFork={fork}
            onBranchSend={branchAndSend}
            onConfigure={configure}
            onOpenVersion={openVersionPage}
            onToast={notify}
            onTelemetry={updateTelemetry}
          />}
          {!scopedSession && availableProfiles && (
            <EmptyScopeWorkspace
              key={selectedScope.value}
              scope={scope}
              scopeLabel={selectedScope.label}
              instance={boundInstance}
              brief={instanceBrief}
              profiles={availableProfiles}
              chosenProfile={chosenProfile}
              mode={mode}
              effort={effort}
              busy={working}
              sidebarCollapsed={sidebarCollapsed}
              focusSignal={draftFocus}
              onToggleSidebar={toggleSidebar}
              onToggleTools={toggleTools}
              onOpenMemory={openMemory}
              onCreate={create}
              onSelectProfile={setChosenProfile}
              onMode={setMode}
              onEffort={setEffort}
              onQuickSend={quickSend}
              onConfigure={configure}
              onOpenVersion={openVersionPage}
              onToast={notify}
            />
          )}
          {!availableProfiles && !scopedSession?.recovering && !pendingSessionIds.has(scopedSession?.session_id ?? "") && <div className="a-main">
            <div className="bindbar bar">
              <div className="tools">
                {sidebarCollapsed && <button type="button" className="btn a-side-toggle sm" aria-label="展开侧栏"
                  title="展开左侧栏（⌘B / Ctrl+B）" onClick={toggleSidebar}><SidebarToggleGlyph /></button>}
                <strong>{selectedScope.label}</strong>
              </div>
            </div>
            <div className="chatflow">
              {profileError ? <p className="notice bad" role="status">{profileError}</p>
                : !profiles ? null : onboarding}
            </div>
          </div>}
        </div>
      </Suspense>
    </div>
  </div>;
}

export default memo(AssistantWorkspace);
