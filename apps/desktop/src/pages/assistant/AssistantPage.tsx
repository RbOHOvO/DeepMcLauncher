/** 组织版本项目、会话导航、侧栏仪表盘联动与未配置模型时的平静引导。 */
import { useCallback, useEffect, useMemo, useRef, useState, type JSX } from "react";
import { dmcCall, toDmcError } from "@/api/dmc";
import type { AiProfileSafeView } from "@/api/types";
import { openSettingsSection } from "@/components/accountHelpers";
import { instanceNumber } from "@/components/HomePoster";
import { aiProfilesKey, useCachedQuery } from "@/state/dataCache";
import { useAppStore } from "@/state/store";
import { ChatStream } from "./ChatStream";
import { SessionSidebar, type AssistantMetrics } from "./SessionSidebar";
import { exportMarkdown, launcherSessionPrefix, listSessions, openSession, readLabels, sessionTitle, summaryKey, writeLabels } from "./sessionActions";
import { sessionKey, type SessionFork, type SessionLabel, type SessionOpen, type SessionScope, type SessionSummary } from "./sessionTypes";
import { streamFor } from "./turnStream";
import "./assistant.css";

const all = "all";
const launcher = "launcher";
const globalScope: SessionScope = { kind: "global" };
const versionProject = (id: string) => `version:${id}`;

export default function AssistantPage(): JSX.Element {
  const { state, navigate } = useAppStore();
  const [project, setProject] = useState(() => state.selectedInstanceId ? versionProject(state.selectedInstanceId) : all);
  const loadProfiles = useCallback(() => dmcCall<{ profiles: AiProfileSafeView[] }>("ai.profile_list"), []);
  const profileQuery = useCachedQuery<{ profiles: AiProfileSafeView[] }>(aiProfilesKey(), loadProfiles);
  const profiles = profileQuery.data?.profiles;
  const profileError = profileQuery.error ?? "";
  const [sessions, setSessions] = useState<SessionSummary[]>([]);
  const [labels, setLabels] = useState(readLabels);
  const [session, setSession] = useState<SessionOpen>();
  const [running, setRunning] = useState(false);
  const [working, setWorking] = useState(false);
  const [error, setError] = useState("");
  const [listError, setListError] = useState("");
  const [reload, setReload] = useState(0);
  const [metrics, setMetrics] = useState<AssistantMetrics>({ cachePct: null, memPct: 0, steps: 0, modelLabel: "未配置" });
  const opening = useRef(false);

  const projects = useMemo(() => [
    { value: all, label: "管理所有（全部版本）" },
    { value: launcher, label: "启动器本体（全局）" },
    ...state.instances.map((item, idx) => ({ value: versionProject(item.id), label: `${instanceNumber(item, idx)} ${item.name} · ${item.game.mc_version}` })),
  ], [state.instances]);
  const selectedProject = projects.find(({ value }) => value === project) ?? projects[0];
  const scope = useMemo<SessionScope>(() => selectedProject.value.startsWith("version:")
    ? { kind: "instance", instance_id: selectedProject.value.slice("version:".length) }
    : globalScope, [selectedProject.value]);
  const scopes = useMemo(() => selectedProject.value === all ? [
    globalScope, ...state.instances.map(({ id }): SessionScope => ({ kind: "instance", instance_id: id })),
  ] : [scope], [scope, selectedProject.value, state.instances]);
  const refreshSessions = useCallback(() => setReload((value) => value + 1), []);

  useEffect(() => {
    if (!profiles) return;
    const active = profiles.find((p) => p.is_active) ?? profiles[0];
    setMetrics((prev) => ({ ...prev, modelLabel: active ? (active.model_id || active.name) : "未配置" }));
  }, [profiles]);

  useEffect(() => {
    let alive = true;
    void listSessions(scopes).then((result) => {
      if (!alive) return;
      const entries = selectedProject.value === launcher
        ? result.sessions.filter(({ session_id }) => session_id.startsWith(launcherSessionPrefix)) : result.sessions;
      setSessions(entries);
      setListError(result.error ? toDmcError(result.error).message : "");
      if (opening.current) return;
      const active = entries.map((item) => streamFor(summaryKey(item))).find((job) => job?.running);
      if (active) {
        setSession((previous) => previous ?? active.base);
      } else if (entries.length > 0 && !session) {
        void openSession(entries[0].scope, entries[0].session_id).then((opened) => {
          if (alive) setSession((prev) => prev ?? opened);
        }).catch(() => {});
      }
    });
    return () => { alive = false; };
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [reload, scopes, selectedProject.value]);

  async function operation(task: () => Promise<void>) {
    if (opening.current || running) return;
    opening.current = true;
    setError("");
    const timer = window.setTimeout(() => { if (opening.current) setWorking(true); }, 180);
    try { await task(); }
    catch (failure) { setError(toDmcError(failure).message); }
    finally { window.clearTimeout(timer); setWorking(false); opening.current = false; }
  }

  function configure() {
    openSettingsSection("ai");
    navigate("settings");
  }

  function changeProject(value: string) {
    setProject(value);
    setSessions([]);
    setSession(undefined);
    setError("");
    setListError("");
  }

  function applyLabel(key: string, patch: SessionLabel) {
    const next = { ...labels, [key]: { ...labels[key], ...patch } };
    setLabels(next);
    writeLabels(next);
  }

  function create() {
    void operation(async () => {
      const id = selectedProject.value === launcher ? `${launcherSessionPrefix}${crypto.randomUUID()}` : undefined;
      setSession(await openSession(scope, id));
      refreshSessions();
    });
  }

  function open(summary: SessionSummary) {
    void operation(async () => {
      if (session && sessionKey(session.scope, session.session_id) === summaryKey(summary)) return;
      const job = streamFor(summaryKey(summary));
      setSession(job?.running ? job.base : await openSession(summary.scope, summary.session_id));
    });
  }

  function fork(source: SessionOpen, from_seq: number) {
    void operation(async () => {
      const new_session_id = source.session_id.startsWith(launcherSessionPrefix)
        ? `${launcherSessionPrefix}${crypto.randomUUID()}` : undefined;
      const result = await dmcCall<SessionFork>("ai.session_fork", {
        scope: source.scope, source_session_id: source.session_id, from_seq, new_session_id,
      });
      setSession(await openSession(result.scope, result.session_id));
      refreshSessions();
    });
  }

  function download(summary: SessionSummary) {
    void operation(async () => exportMarkdown(
      await openSession(summary.scope, summary.session_id), sessionTitle(summary, labels[summaryKey(summary)]),
    ));
  }

  const activeKey = session && sessionKey(session.scope, session.session_id);
  const activeSummary = sessions.find((item) => summaryKey(item) === activeKey);
  const title = activeSummary ? sessionTitle(activeSummary, labels[summaryKey(activeSummary)]) : "新会话";
  const boundProject = session?.scope.kind === "instance" ? versionProject(session.scope.instance_id)
    : session?.session_id.startsWith(launcherSessionPrefix) ? launcher : all;
  const projectLabel = projects.find(({ value }) => value === boundProject)?.label ?? selectedProject.label;
  const projectBadge = boundProject === all ? `ALL · ${state.instances.length} 版本`
    : boundProject === launcher ? "LAUNCHER · 全局"
      : `PROJECT ${instanceNumber(state.instances.find((i) => versionProject(i.id) === boundProject), 0)}`;

  const showOnboarding = profiles?.length === 0;
  const onboarding = <section className="a-onboard">
    <h2>尚未配置模型</h2><p>可以随时添加 OpenAI / DeepSeek / Ollama 兼容模型开始使用助手。</p>
    <button type="button" className="btn" onClick={configure}>前往助手模型设置</button>
  </section>;

  return <div className="split a-layout assistant-workspace">
    <SessionSidebar project={selectedProject.value} projects={projects} sessions={sessions} labels={labels}
      activeKey={activeKey} busy={running || working} metrics={metrics} hideConfigure={showOnboarding}
      onProject={changeProject} onOpen={open}
      onCreate={create} onLabel={applyLabel} onExport={download} onConfigure={configure} />
    <div className="a-workspace-main">
      {(error || listError) && <p className="notice bad a-page-status" role="status">{error || listError}</p>}
      {session && profiles && <ChatStream key={activeKey} initial={session} title={title} projectLabel={projectLabel}
        projectBadge={projectBadge} profiles={profiles} onRunning={setRunning} onSettled={refreshSessions}
        onFork={fork} onMetrics={setMetrics} />}
      {(!session || !profiles) && <div className="a-main">
        <div className="bindbar bar">
          <div className="tools"><strong>{selectedProject.label}</strong><span className="badge">{projectBadge}</span></div>
        </div>
        <div className="chatflow">
          {profileError ? <p className="notice bad" role="status">{profileError}</p>
            : !profiles ? null
              : profiles.length > 0 ? <p className="blank">选择左侧已有会话，或点击左上角「＋ 新建会话」开启一段新的诊断。</p>
                : onboarding}
        </div>
      </div>}
      {session && showOnboarding && onboarding}
    </div>
  </div>;
}
