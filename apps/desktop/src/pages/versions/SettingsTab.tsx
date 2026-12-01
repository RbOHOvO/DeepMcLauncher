//! 持有版本配置草稿与修订号，协调保存、钩子确认以及加载器和导出面板。
import { preloadOnIntent } from "@/components/preloadable";
import { ExportPackPanel, LoaderChangeCard, PreflightPanel } from "./chunks";
import { startTransition, Suspense, useCallback, useLayoutEffect, useState } from "react";
import { dmcCall, toDmcError } from "@/api/dmc";
import type { InstanceRecord } from "@/api/types";
import { useAppActions } from "@/state/store";
import { AdvancedVersionSettings } from "./AdvancedVersionSettings";
import { BasicVersionSettings } from "./BasicVersionSettings";
import { useOperation } from "./operations";
import { rebaseSettingsDraft, sameSetting, settingsDrafts } from "./settingsDraft";
import SettingRuntime from "./SettingRuntime";
import { VersionMaintenance } from "./VersionMaintenance";

function patchFor(draft: InstanceRecord, saved: InstanceRecord) {
  const changed = <K extends keyof InstanceRecord>(key: K) =>
    !sameSetting(draft[key], saved[key]);
  return {
    instance_id: draft.id,
    mutation_rev: draft.mutation_rev,
    ...(changed("name") && { name: draft.name.trim() }),
    ...(changed("icon") && { icon: draft.icon }),
    ...(changed("group") && { group: draft.group }),
    ...(changed("starred") && { starred: draft.starred }),
    ...(changed("runtime") && { runtime: writableRuntime(draft.runtime) }),
    ...(changed("account") && { account: draft.account }),
    ...(changed("hooks") && { hooks: draft.hooks }),
  };
}

function writableRuntime(runtime: InstanceRecord["runtime"]) {
  const { after_launch, ...config } = runtime;
  return { ...config, launcher_behavior: config.launcher_behavior ?? after_launch };
}

function validWindowSize(value: number): boolean {
  return Number.isInteger(value) && value > 0 && value <= 4294967295;
}

export type SettingsActionPanel = "loader" | "export" | null;

export default function SettingsTab({
  instance,
  requestedPanel,
  requestedNonce,
}: {
  instance: InstanceRecord;
  requestedPanel?: SettingsActionPanel;
  requestedNonce?: number;
}) {
  const { refreshAll, pushToast } = useAppActions();
  const op = useOperation();
  const [edited, setEdited] = useState(() => settingsDrafts.get(instance.id));
  const [confirmedConfig, setConfirmedConfig] = useState<InstanceRecord | null>(null);
  const [confirmation, setConfirmation] = useState<{ token: string; params: ReturnType<typeof patchFor> } | null>(null);
  const [preflight, setPreflight] = useState(false);
  const [script, setScript] = useState("");
  const [activePanel, setActivePanel] = useState<SettingsActionPanel>(requestedPanel ?? null);
  useLayoutEffect(() => {
    if (requestedPanel && requestedNonce) { setPreflight(false); setActivePanel(requestedPanel); }
  }, [requestedPanel, requestedNonce]);

  const saved = confirmedConfig && confirmedConfig.mutation_rev > instance.mutation_rev ? confirmedConfig : instance;
  const draft = rebaseSettingsDraft(saved, edited);
  const { runtime } = draft;

  const changes = patchFor(draft, saved);
  const masked = /<USER_HOME>|<REDACTED:/.test(JSON.stringify(changes));
  const valid = !masked && !!draft.name.trim() && (runtime.java_mode === "auto" || !!runtime.java_path.trim())
    && validWindowSize(runtime.window_width) && validWindowSize(runtime.window_height);
  const locked = !!op.busy || !!confirmation;
  const dirty = Object.keys(changes).length > 2;
  const outdatedConfirmation = Boolean(confirmation && confirmation.params.mutation_rev !== saved.mutation_rev);
  // 读图标是异步操作。合并到最新草稿，保留读文件期间对其他字段的输入。
  const patch = useCallback((change: Partial<InstanceRecord>) => {
    const current = settingsDrafts.get(saved.id);
    const next = { base: saved, edited: { ...rebaseSettingsDraft(saved, current), ...change } };
    settingsDrafts.set(saved.id, next);
    setEdited(next);
    setScript("");
  }, [saved]);

  function discardDraft() {
    settingsDrafts.delete(saved.id);
    setEdited(undefined);
  }

  function save() {
    if (outdatedConfirmation) return;
    const savingDraft = settingsDrafts.get(saved.id);
    const params = confirmation?.params ?? changes;
    const token = confirmation?.token;
    setConfirmation(null);
    void op.run("正在保存版本设置…", async () => {
      try {
        const updated = await dmcCall<InstanceRecord>("instance.update", params, token);
        setConfirmedConfig(updated);
        if (settingsDrafts.get(saved.id) === savingDraft) discardDraft();
        setScript("");
        pushToast({ message: "版本设置已保存", tone: "success" });
        await refreshAll();
      } catch (failure) {
        const error = toDmcError(failure);
        const challenge = error.code === "CONFIRMATION_REQUIRED" && error.hint?.match(/confirm_token=([0-9a-f]{32})\b/i);
        if (challenge) {
          setConfirmation({ token: challenge[1], params });
          return;
        }
        if (error.code === "CLONE_BASE_CONFLICT") await refreshAll();
        throw failure;
      }
    });
  }

  if (preflight) return <PreflightPanel.Component key={saved.id} instanceId={saved.id} onClose={() => setPreflight(false)} />;

  return <>
    <div className="section-bar">
      <div>
        <h3>版本设置</h3>
        <span className="micro">修改后点击右侧「保存设置」生效</span>
      </div>
      <div className="tools">
        <button type="button" className="btn" disabled={locked} {...preloadOnIntent(PreflightPanel.preload)}
          onClick={() => startTransition(() => setPreflight(true))}>运行前体检</button>
        {dirty && (
          <button type="button" className="btn" disabled={locked} onClick={discardDraft}>
            舍弃修改
          </button>
        )}
        <button
          type="button"
          className={`btn${dirty && valid ? " pri" : ""}`}
          disabled={!dirty || !valid || locked}
          onClick={save}
        >
          保存设置
        </button>
      </div>
    </div>
    {op.busy && <div className="notice" role="status">{op.busy}</div>}
    {op.error && <div className="notice bad" role="alert">{op.error}</div>}
    {masked && (
      <p className="notice amber">当前修改的配置段含脱敏占位符，请重新填写完整路径或参数后保存。</p>
    )}
    {outdatedConfirmation && <div className="notice amber">版本配置已更新。请返回编辑，再确认保存。</div>}
    {confirmation && (
      <section className="notice amber" aria-label="启动钩子确认">
        <div>
          <b>确认修改启动钩子</b>
          <p>这些命令会在本机运行。</p>
          <p className="mono">启动前 · {confirmation.params.hooks?.pre_launch || "无"}</p>
          <p className="mono">退出后 · {confirmation.params.hooks?.post_exit || "无"}</p>
        </div>
        <div className="tools">
          <button type="button" className="btn" onClick={() => setConfirmation(null)}>返回编辑</button>
          <button type="button" className="btn danger" disabled={!!op.busy || outdatedConfirmation} onClick={save}>
            确认并保存
          </button>
        </div>
      </section>
    )}
    <div className="scroll">
      <div className="v-params-grid">
        <BasicVersionSettings draft={draft} locked={locked} patch={patch} />
        <VersionMaintenance
          instance={saved}
          locked={locked}
          dirty={dirty}
          activePanel={activePanel}
          setActivePanel={setActivePanel}
          setScript={setScript}
          run={op.run}
        />
      </div>
      <Suspense fallback={null}>
        {activePanel === "loader" && (
          <LoaderChangeCard.Component
            instance={saved}
            disabled={locked}
            onClose={() => setActivePanel(null)}
            onChanged={setConfirmedConfig}
          />
        )}
        {activePanel === "export" && (
          <ExportPackPanel.Component
            key={saved.id}
            instance={saved}
            disabled={locked}
            onClose={() => setActivePanel(null)}
          />
        )}
      </Suspense>
      {script && (
        <section>
          <div className="section-bar">
            <h3>启动脚本预览</h3>
            <button type="button" className="btn" onClick={() => setScript("")}>收起</button>
          </div>
          <pre className="codebox">{script}</pre>
        </section>
      )}
      <div className="v-fold-wrap">
        <SettingRuntime
          runtime={runtime}
          mcVersion={instance.game.mc_version}
          disabled={locked}
          patch={(change) => patch({ runtime: { ...runtime, ...change } })}
        />
        <AdvancedVersionSettings draft={draft} locked={locked} patch={patch} />
      </div>
    </div>
  </>;
}
