/** 从共享缓存读取版本概况，展示当前状态与会话起始操作。 */
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { dmcCall, toDmcError } from "@/api/dmc";
import type { AiProfileSafeView, InspectionAnomaly, InstanceRecord, LoaderKind } from "@/api/types";
import {
  jarInspectKey, modListKey, savesListKey, snapshotListKey, useCachedQuery,
} from "@/state/dataCache";
import { countActiveAnomalies, useIgnoredDeps } from "@/state/ignoredDeps";
import { useAppActions, useAppSelector } from "@/state/store";
import { recentRuns } from "@/pages/versions/runHistory";
import { composerDraftKey, moveComposerSubmission, useComposerDraft, type ComposerSubmission } from "./composerDrafts";
import { ComposerInput } from "./ComposerInput";
import { SidebarToggleGlyph } from "./SidebarIcons";
import type { HarnessMode, PendingImage, ReasoningEffort, SessionScope } from "./sessionTypes";

interface InspectionLite {
  summary?: {
    outer_jar_count?: number;
    active_mod_count?: number;
    error_count?: number;
    disabled_count?: number;
  };
  anomalies?: InspectionAnomaly[];
}

interface ModLite {
  file_name: string;
  enabled: boolean;
}

export interface InstanceBriefData {
  enabledModCount: number;
  errorCount: number;
  saveCount: number;
  snapshotCount: number;
}

export interface InstanceBriefState {
  loading: boolean;
  data: InstanceBriefData | null;
}

interface Starter { label: string; description: string; prompt: string; repair?: true }

const INSTANCE_PROMPTS: readonly Starter[] = [
  { label: "模组体检", description: "检查前置缺失与冲突", prompt: "检查当前版本的模组依赖、前置缺失和冲突，直接给结论。" },
  { label: "排查崩溃", description: "分析日志，在副本中验证修复", prompt: "读取游戏日志并排查崩溃原因，在隔离副本中尝试并验证修复。", repair: true },
  { label: "优化配置", description: "检查性能与渲染参数", prompt: "检查当前版本的模组与核心配置，给出最关键的性能优化建议。" },
  { label: "副本试改", description: "在安全副本中测试改动", prompt: "先只读评估当前版本值得升级或调整的模组，再决定是否建隔离副本测试。" },
];

const GLOBAL_PROMPTS: readonly Starter[] = [
  { label: "版本总览", description: "查看全部已装版本状态", prompt: "列出当前所有已安装版本和核心状态，简洁汇总。" },
  { label: "推荐模组", description: "检索兼容优化模组组合", prompt: "帮我检索适用于 Fabric 1.21.4 的核心性能优化模组组合。" },
];

const LOADER_LABELS: Record<LoaderKind, string> = {
  vanilla: "原版",
  fabric: "Fabric",
  neoforge: "NeoForge",
  forge: "Forge",
  quilt: "Quilt",
};

function formatLoader(instance: InstanceRecord): string {
  const base = LOADER_LABELS[instance.game.loader] ?? instance.game.loader;
  return instance.game.loader === "vanilla" || !instance.game.loader_version
    ? base
    : `${base} ${instance.game.loader_version}`;
}

/** 绑定或切换版本时直接读取全局预热缓存（体检、模组、存档与快照），已预热版本 0ms 就绪。 */
export function useInstanceBrief(instance?: InstanceRecord): InstanceBriefState {
  const id = instance?.id ?? null;
  const loadInspect = useCallback(() => dmcCall<InspectionLite>("jar.inspect", { instance_id: id! }), [id]);
  const loadMods = useCallback(() => dmcCall<ModLite[]>("mod.list", { instance_id: id! }), [id]);
  const loadSaves = useCallback(() => dmcCall<unknown[]>("saves.list", { instance_id: id! }), [id]);
  const loadSnaps = useCallback(() => dmcCall<unknown[]>("snapshot.list", { instance_id: id! }), [id]);

  const inspectQ = useCachedQuery<InspectionLite>(id ? jarInspectKey(id) : null, loadInspect, { keepPrevious: true });
  const modsQ = useCachedQuery<ModLite[]>(id ? modListKey(id) : null, loadMods, { keepPrevious: true });
  const savesQ = useCachedQuery<unknown[]>(id ? savesListKey(id) : null, loadSaves, { keepPrevious: true });
  const snapsQ = useCachedQuery<unknown[]>(id ? snapshotListKey(id) : null, loadSnaps, { keepPrevious: true });
  const ignoredDeps = useIgnoredDeps(id ?? undefined);

  return useMemo<InstanceBriefState>(() => {
    if (!id) return { loading: false, data: null };
    const hasAny = modsQ.data !== undefined || inspectQ.data !== undefined
      || savesQ.data !== undefined || snapsQ.data !== undefined;
    if (!hasAny) return { loading: modsQ.loading || inspectQ.loading, data: null };
    const inspect = inspectQ.data;
    const mods = Array.isArray(modsQ.data) ? modsQ.data : [];
    const saves = Array.isArray(savesQ.data) ? savesQ.data : [];
    const snaps = Array.isArray(snapsQ.data) ? snapsQ.data : [];
    const enabledMods = mods.filter((m) => m.enabled);
    return {
      loading: false,
      data: {
        enabledModCount: enabledMods.length || (inspect?.summary?.active_mod_count ?? 0),
        errorCount: countActiveAnomalies(inspect?.anomalies, ignoredDeps, inspect?.summary?.error_count),
        saveCount: saves.length,
        snapshotCount: snaps.length,
      },
    };
  }, [id, ignoredDeps, inspectQ.data, inspectQ.loading, modsQ.data, modsQ.loading, savesQ.data, snapsQ.data]);
}

/** 顶栏下方紧凑单行状态条，仅展示核心版本与模组健康事实。 */
export function InstanceContextStrip({
  instance, brief, onOpenVersion,
}: {
  instance: InstanceRecord;
  brief: InstanceBriefState;
  onOpenVersion: (instanceId: string) => void;
}) {
  const { data } = brief;
  const hasErr = (data?.errorCount ?? 0) > 0;
  return <div className="a-ctx-strip" aria-label="当前版本状态">
    <span className="a-ctx-chips mono">
      <span className={`a-ctx-dot ${hasErr ? "warn" : "ok"}`} aria-hidden="true" />
      <span className="a-ctx-chip">MC {instance.game.mc_version}</span>
      <span className="a-ctx-chip">{formatLoader(instance)}</span>
      {data && (
        <span className={`a-ctx-chip${hasErr ? " warn" : " ok"}`}>
          {hasErr ? `${data.enabledModCount} 模组 · ${data.errorCount} 异常` : `${data.enabledModCount} 模组正常`}
        </span>
      )}
    </span>
    <button type="button" className="a-ctx-link" onClick={() => onOpenVersion(instance.id)}>打开版本 →</button>
  </div>;
}

/** 空会话极简快速开始视图。 */
export function WelcomeStarters({
  scope, instance, brief, disabled, onPick, onOpenVersion,
}: {
  scope: SessionScope;
  instance?: InstanceRecord;
  brief?: InstanceBriefState;
  disabled: boolean;
  onPick: (prompt: string) => void;
  onOpenVersion: (instanceId: string) => void;
}) {
  const runningInstances = useAppSelector((s) => s.runningInstances);
  const { openCrashRepairInAssistant } = useAppActions();
  const starters = scope.kind === "instance" ? INSTANCE_PROMPTS : GLOBAL_PROMPTS;
  const data = brief?.data;
  const hasErr = (data?.errorCount ?? 0) > 0;

  function pick({ label, prompt, repair }: Starter) {
    if (!repair || scope.kind !== "instance") {
      onPick(prompt);
      return;
    }
    const instanceId = scope.instance_id;
    const runId = recentRuns(instanceId)[0]?.runId
      ?? runningInstances.filter(({ instance_id }) => instance_id === instanceId).at(-1)?.run_id ?? "";
    openCrashRepairInAssistant({ instanceId, runId, summaryZh: label, prompt });
  }

  return <section className="a-welcome" aria-label="快速开始">
    {instance && <div className="a-welcome-head">
      <div className="a-ctx-chips mono">
        <span className={`a-ctx-dot ${hasErr ? "warn" : "ok"}`} aria-hidden="true" />
        <span className="a-ctx-chip">MC {instance.game.mc_version}</span>
        <span className="a-ctx-chip">{formatLoader(instance)}</span>
        {data && <span className={`a-ctx-chip${hasErr ? " warn" : " ok"}`}>
          {hasErr ? `${data.enabledModCount} 模组 · ${data.errorCount} 异常` : `${data.enabledModCount} 模组`}
        </span>}
        {data && <span className="a-ctx-chip">{data.saveCount} 存档</span>}
        <button type="button" className="a-ctx-link" onClick={() => onOpenVersion(instance.id)}>打开版本 →</button>
      </div>
    </div>}
    <div className="a-starter-grid">
      {starters.map((starter) => (
        <button key={starter.label} type="button" className="a-starter-card" disabled={disabled}
          onClick={() => pick(starter)}>
          <strong>{starter.label}</strong>
          <span>{starter.description}</span>
        </button>
      ))}
    </div>
  </section>;
}

/** 新会话草稿工作区（对齐 AGY / DSH：点击新建即时进入空态草稿，首条消息发送时才创建并落盘真实会话）。 */
export function EmptyScopeWorkspace({
  scope, scopeLabel, instance, brief, profiles, chosenProfile, mode, effort, busy, sidebarCollapsed, focusSignal,
  onToggleSidebar, onToggleTools, onOpenMemory, onCreate, onSelectProfile, onMode, onEffort, onQuickSend, onConfigure, onOpenVersion, onToast,
}: {
  scope: SessionScope;
  scopeLabel: string;
  instance?: InstanceRecord;
  brief: InstanceBriefState;
  profiles: AiProfileSafeView[];
  chosenProfile: string;
  mode: HarnessMode;
  effort: ReasoningEffort;
  busy: boolean;
  sidebarCollapsed: boolean;
  focusSignal?: number;
  onToggleSidebar: () => void;
  onToggleTools: () => void;
  onOpenMemory: () => void;
  onCreate: () => void;
  onSelectProfile: (profileId: string) => void;
  onMode: (mode: HarnessMode) => void;
  onEffort: (effort: ReasoningEffort) => void;
  onQuickSend: (text: string, profileId: string, images: PendingImage[] | undefined,
    onCreated: (sessionId: string) => ComposerSubmission) => Promise<boolean> | boolean;
  onConfigure: () => void;
  onOpenVersion: (instanceId: string) => void;
  onToast: (msg: string) => void;
}) {
  const key = composerDraftKey(scope);
  const { current: { text: draft, images }, get: getDraft, setDraft, setImages } = useComposerDraft(key);
  const [notice, setNotice] = useState("");
  const [sending, setSending] = useState(false);
  const aliveRef = useRef(true);
  useEffect(() => {
    aliveRef.current = true;
    return () => { aliveRef.current = false; };
  }, []);
  const activeProfile = profiles.find(({ id }) => id === chosenProfile)
    ?? profiles.find((p) => p.is_active && p.role === "primary")
    ?? profiles[0];

  function submit(text: string) {
    const clean = text.trim();
    const outgoing = getDraft();
    const attached = outgoing.images;
    if (!clean && attached.length === 0) return;
    setNotice("");
    if (clean.startsWith("/") && attached.length === 0) {
      const [head, ...rest] = clean.split(/\s+/);
      const cmd = head.toLowerCase();
      const arg = rest.join(" ").trim().toLowerCase();
      if (cmd === "/new") { setDraft(""); onCreate(); return; }
      if (cmd === "/memory") { setDraft(""); onOpenMemory(); return; }
      if (cmd === "/tools" || cmd === "/plugins") { setDraft(""); onToggleTools(); return; }
      if (cmd === "/mode") {
        const next: HarnessMode | undefined = arg === "plan" ? "plan"
          : arg === "auto" || arg === "auto_edit" ? "auto_edit"
            : arg === "default" ? "default" : undefined;
        setDraft("");
        if (next) { onMode(next); setNotice(`权限已切换：${next === "plan" ? "规划只读" : next === "auto_edit" ? "自动写入" : "标准审批"}`); }
        else setNotice("用法：/mode default | plan | auto");
        return;
      }
      if (cmd === "/effort") {
        const next: ReasoningEffort | undefined = arg === "auto" || arg === "default" ? "auto"
          : arg === "off" || arg === "none" ? "off"
            : arg === "low" || arg === "high" || arg === "max" ? arg : undefined;
        setDraft("");
        if (next) { onEffort(next); setNotice(`思考深度已切换：${next}`); }
        else setNotice("用法：/effort auto | off | low | high | max");
        return;
      }
      if (cmd === "/model") {
        setDraft("");
        if (!arg) { setNotice(`当前：${activeProfile?.name ?? "未配置"}`); return; }
        const matched = profiles.find((p) =>
          p.name.toLowerCase().includes(arg) || p.model_id.toLowerCase().includes(arg));
        if (matched) { onSelectProfile(matched.id); setNotice(`已切换：${matched.name}`); }
        else setNotice(`未找到模型「${rest.join(" ").trim()}」。`);
        return;
      }
      if (cmd === "/compact" || cmd === "/fork" || cmd === "/undo") {
        setDraft("");
        setNotice("新会话尚未产生历史轮次。");
        return;
      }
    }
    if (busy || sending || !activeProfile) return;
    setSending(true);
    void Promise.resolve(onQuickSend(clean, activeProfile.id, attached.length ? attached : undefined,
      (sessionId) => moveComposerSubmission(key, composerDraftKey(scope, sessionId), outgoing, text),
    )).catch((failure: unknown) => {
      if (aliveRef.current) setNotice(toDmcError(failure).message);
    }).finally(() => {
      if (aliveRef.current) setSending(false);
    });
  }

  return <div className="a-main">
    <header className="bindbar bar">
      <div className="tools">
        {sidebarCollapsed && <div className="a-collapsed-acts">
          <button type="button" className="btn a-side-toggle sm" aria-label="展开侧栏"
            title="展开左侧栏（⌘B / Ctrl+B）" onClick={onToggleSidebar}><SidebarToggleGlyph /></button>
          <button type="button" className="btn a-side-toggle sm" aria-label="新建会话"
            title="新建会话" onClick={onCreate}>＋</button>
        </div>}
        <div className="a-binding">
          <div className="a-binding-top">
            {scope.kind === "instance" && <span className="a-scope-pill">版本</span>}
            <strong>{scope.kind === "instance" ? scopeLabel : "全局助手"}</strong>
          </div>
        </div>
      </div>
    </header>
    <div className="chatflow scroll">
      <div className="a-stream-inner">
        <WelcomeStarters scope={scope} instance={instance} brief={brief}
          disabled={!activeProfile || busy || sending} onPick={submit} onOpenVersion={onOpenVersion} />
      </div>
    </div>
    <div className="a-composer-dock">
      <div className="a-dock-inner">
        {notice && <p className="a-notice" role="status">{notice}</p>}
        <ComposerInput scope={scope} profiles={profiles} modelId={activeProfile?.id}
          draft={draft} images={images} mode={mode} effort={effort} running={false} cancelling={false}
          canSend={Boolean(activeProfile) && !busy && !sending} canCompact={false} focusSignal={focusSignal}
          onSelectModel={onSelectProfile} onConfigure={onConfigure} onMode={onMode} onEffort={onEffort}
          onCompact={() => {}} onCancel={() => {}} onDraft={setDraft} onImagesChange={setImages} onToast={onToast}
          onSubmit={submit} />
      </div>
    </div>
  </div>;
}
