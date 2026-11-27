/** 助手模型设置：顶部内置 AI 开关、左栏三大供应商卡片与右栏精简连接参数（对齐锁定稿 stProfile）。 */
import { useCallback, useEffect, useRef, useState, type FormEvent } from "react";
import { dmcCall } from "@/api/dmc";
import type { AiProfileSafeView, ReasoningReplayPolicy } from "@/api/types";
import { SwSelect } from "@/components/SwSelect";
import { aiProfilesKey, invalidatePrefix, prefetchCached, useCachedQuery } from "@/state/dataCache";
import { useAppStore } from "@/state/store";
import { useSettingsAction } from "./settingsActions";

const policies: Record<ReasoningReplayPolicy, string> = {
  auto: "自动",
  preserve_across_turns_with_tools: "preserve（跨轮保留）",
  current_user_turn_only: "仅当前轮次",
  omit: "省略",
};
const providers = [
  { key: "OpenAI", desc: "OpenAI 兼容接口", base_url: "https://api.openai.com/v1", model_id: "gpt-4o-mini",
    context_window: 128000, reasoning_replay_policy: "auto" as ReasoningReplayPolicy },
  { key: "DeepSeek", desc: "支持思考模型", base_url: "https://api.deepseek.com/v1", model_id: "deepseek-reasoner",
    context_window: 65536, reasoning_replay_policy: "preserve_across_turns_with_tools" as ReasoningReplayPolicy },
  { key: "Ollama", desc: "本机模型服务", base_url: "http://localhost:11434/v1", model_id: "qwen3:8b",
    context_window: 32768, reasoning_replay_policy: "auto" as ReasoningReplayPolicy },
] as const;

interface TestOutcome { ok: boolean; latency_ms: number; model_id: string; message: string }

export function AiModelsSection() {
  const { state, refreshAll } = useAppStore();
  const loadProfiles = useCallback(() => dmcCall<{ profiles: AiProfileSafeView[] }>("ai.profile_list"), []);
  const profileQuery = useCachedQuery<{ profiles: AiProfileSafeView[] }>(aiProfilesKey(), loadProfiles);
  const profiles = profileQuery.data?.profiles ?? [];
  const [selectedKey, setSelectedKey] = useState<string>("OpenAI");
  const syncedInitial = useRef(false);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const { run, status, busy } = useSettingsAction();
  const aiEnabled = state.config?.ai_enabled ?? false;

  useEffect(() => {
    if (syncedInitial.current || !profiles.length) return;
    syncedInitial.current = true;
    const active = profiles.find((p) => p.is_active) ?? profiles[0];
    if (active) setSelectedKey(active.name);
  }, [profiles]);

  function refresh() {
    invalidatePrefix(aiProfilesKey());
  }

  const savedMatch = profiles.find((p) => p.id === selectedKey || p.name === selectedKey);
  const presetMatch = providers.find((p) => p.key === selectedKey) ?? providers[0];
  const extraProfiles = profiles.filter((p) => !providers.some((pr) => pr.key === p.name));

  function toggleAi() {
    void run(async () => {
      const next = !aiEnabled;
      await dmcCall("config.update", { ai_enabled: next });
      await refreshAll();
      if (next) void prefetchCached(aiProfilesKey(), loadProfiles);
      return next ? "已启用内置 AI 助手。" : "已关闭内置 AI 助手。";
    });
  }

  return <>
    <div className="st-line">
      <div><strong>启用内置 AI 助手</strong><small>关闭后隐藏助手入口，不影响启动器的其他功能</small></div>
      <button type="button" role="switch" className="toggle" aria-label="启用内置 AI 助手" aria-checked={aiEnabled}
        disabled={!state.config || busy} onClick={toggleAi}><span>ON</span><span>OFF</span></button>
    </div>
    <div className="st-columns">
      <section>
        <div className="st-lead"><h2>模型 Profile</h2><span>{savedMatch?.name ?? presetMatch.key}</span></div>
        <div className="st-provider-stack">
          {providers.map((item) => {
            const matched = profiles.find((p) => p.name === item.key);
            const active = selectedKey === item.key || (matched && selectedKey === matched.id);
            return <button type="button" key={item.key} className="st-choice st-profile" disabled={busy}
              aria-pressed={Boolean(active)} onClick={() => { setSelectedKey(item.key); setConfirmDelete(false); }}>
              <b>{item.key}{matched?.is_active ? " · 当前默认" : ""}</b>
              <small>{matched ? `${matched.model_id} · ${matched.has_api_key ? "已配密钥" : "未配密钥"}` : item.desc}</small>
            </button>;
          })}
          {extraProfiles.map((profile) => <button type="button" key={profile.id} className="st-choice st-profile"
            disabled={busy} aria-pressed={selectedKey === profile.id || selectedKey === profile.name}
            onClick={() => { setSelectedKey(profile.id); setConfirmDelete(false); }}>
            <b>{profile.name}{profile.is_active ? " · 当前默认" : ""}</b>
            <small>{profile.model_id} · {profile.has_api_key ? "已配密钥" : "未配密钥"}</small>
          </button>)}
        </div>
      </section>
      <section>
        <div className="st-lead"><h2>连接参数</h2></div>
        <ProfileEditor key={savedMatch?.id ?? presetMatch.key} existing={savedMatch} fallback={presetMatch}
          busy={busy} status={status} confirmDelete={confirmDelete} setConfirmDelete={setConfirmDelete}
          onTest={(params) => void run(async () => {
            const data = await dmcCall<TestOutcome>("ai.profile_test", params);
            return `${data.message} · ${data.latency_ms} ms`;
          })}
          onSave={(params) => void run(async () => {
            const saved = await dmcCall<AiProfileSafeView>("ai.profile_upsert", params);
            setSelectedKey(saved.name);
            refresh();
            return "模型连接参数已保存并激活。";
          })}
          onDelete={savedMatch ? () => void run(async () => {
            await dmcCall("ai.profile_delete", { id: savedMatch.id });
            setConfirmDelete(false);
            refresh();
            return "模型档案已删除。";
          }) : undefined} />
      </section>
    </div>
  </>;
}

function ProfileEditor({ existing, fallback, busy, status, confirmDelete, setConfirmDelete, onSave, onTest, onDelete }: {
  existing?: AiProfileSafeView;
  fallback: typeof providers[number];
  busy: boolean;
  status: string;
  confirmDelete: boolean;
  setConfirmDelete: (v: boolean) => void;
  onSave: (params: Record<string, unknown>) => void;
  onTest: (params: Record<string, unknown>) => void;
  onDelete?: () => void;
}) {
  const [baseUrl, setBaseUrl] = useState(existing?.base_url ?? fallback.base_url);
  const [modelId, setModelId] = useState(existing?.model_id ?? fallback.model_id);
  const [policy, setPolicy] = useState<ReasoningReplayPolicy>(
    existing?.reasoning_replay_policy ?? fallback.reasoning_replay_policy,
  );

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const keyField = event.currentTarget.elements.namedItem("api_key");
    const api_key = keyField instanceof HTMLInputElement ? keyField.value.trim() || undefined : undefined;
    if (keyField instanceof HTMLInputElement) keyField.value = "";
    const action = (event.nativeEvent as SubmitEvent).submitter;
    if (action instanceof HTMLButtonElement && action.value === "test") {
      onTest({ id: existing?.id, base_url: baseUrl.trim(), model_id: modelId.trim(), api_key });
      return;
    }
    onSave({
      id: existing?.id ?? `profile_${fallback.key.toLowerCase()}`,
      name: existing?.name ?? fallback.key,
      base_url: baseUrl.trim(),
      model_id: modelId.trim(),
      role: existing?.role ?? "primary",
      context_window: existing?.context_window ?? fallback.context_window,
      reasoning_replay_policy: policy,
      is_active: true,
      api_key,
    });
  }

  return <form onSubmit={submit} autoComplete="off">
    <label className="st-field">接口地址
      <input required type="url" value={baseUrl} spellCheck={false} disabled={busy}
        onChange={(event) => setBaseUrl(event.currentTarget.value)} />
    </label>
    <label className="st-field">模型标识
      <input required value={modelId} spellCheck={false} disabled={busy}
        onChange={(event) => setModelId(event.currentTarget.value)} />
    </label>
    <label className="st-field">API 密钥
      <input type="password" name="api_key" autoComplete="new-password" disabled={busy}
        placeholder={existing?.has_api_key ? "已加密保存 · 留空保持不变" : "单向加密写入 credentials.enc（本地 Ollama 可留空）"} />
    </label>
    <div className="st-line">
      <div><strong>推理内容策略</strong><small>DeepSeek 思考模式需保留 reasoning_content</small></div>
      <SwSelect label="思考链回放" value={policy} variant="inline" alignRight disabled={busy}
        options={(Object.keys(policies) as ReasoningReplayPolicy[]).map((value) => ({ value, label: policies[value] }))}
        onChange={setPolicy} />
    </div>
    <div className="st-line">
      <div><strong>软熔断</strong><small>达到上限后暂停本轮调用，等待手动继续</small></div>
      <code>60 轮</code>
    </div>
    <div className="st-bottom">
      <small role="status">{busy ? "正在处理…" : status || "可先测试连接再保存"}</small>
      <div className="tools">
        {onDelete && (confirmDelete ? <>
          <button type="button" className="btn danger" disabled={busy} onClick={onDelete}>确认删除</button>
          <button type="button" className="btn" onClick={() => setConfirmDelete(false)}>取消</button>
        </> : <button type="button" className="btn danger" disabled={busy} onClick={() => setConfirmDelete(true)}>删除</button>)}
        <button type="submit" value="test" className="btn" disabled={busy}>测试连通</button>
        <button type="submit" className="cta" disabled={busy}>保存并启用</button>
      </div>
    </div>
  </form>;
}
