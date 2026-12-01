//! 编辑单个模型连接；密钥草稿只存在于表单内，保存成功才清空已提交的值。
import { useEffect, useRef, useState, type FormEvent } from "react";
import type { AiProfileSafeView, ReasoningReplayPolicy } from "@/api/types";
import { SwSelect } from "@/components/SwSelect";
import { formatContextWindow } from "@/pages/assistant/humanFormat";
import type { ProviderPreset } from "@/pages/assistant/modelCatalog";
import { keyForEndpoint, profileOrigin, useProfileModels, type ProfileKeyDraft } from "./useProfileModels";

const policies: Record<ReasoningReplayPolicy, string> = {
  auto: "自动",
  preserve_across_turns_with_tools: "跨轮保留",
  current_user_turn_only: "仅当前轮次",
  omit: "省略",
};

function deriveProfileName(baseUrl: string, modelId: string, fallbackName: string): string {
  const low = `${baseUrl} ${modelId}`.toLowerCase();
  if (low.includes("deepseek") && /deepseek-(?:flash|v4)/i.test(modelId)) return "DeepSeek V4.1 Flash";
  if (low.includes("deepseek")) return "DeepSeek";
  try {
    const host = new URL(baseUrl.trim()).hostname.replace(/^api\./, "");
    if (host) return host;
  } catch { /* 回退预设名称 */ }
  return fallbackName;
}

export function ProfileEditor({
  existing, isCustom, fallback, busy, status, confirmDelete, setConfirmDelete, onSave, onTest, onDelete,
}: {
  existing?: AiProfileSafeView;
  isCustom: boolean;
  fallback: ProviderPreset;
  busy: boolean;
  status: string;
  confirmDelete: boolean;
  setConfirmDelete: (v: boolean) => void;
  onSave: (params: Record<string, unknown>) => Promise<boolean>;
  onTest?: (params: Record<string, unknown>) => void;
  onDelete?: () => void;
}) {
  const offline = !onTest;
  const defaultBase = existing?.base_url ?? fallback.base_url;
  const [name, setName] = useState(existing?.name ?? (isCustom ? "" : fallback.defaultName));
  const [baseUrl, setBaseUrl] = useState(defaultBase);
  const [apiKeyDraft, setApiKeyDraft] = useState<ProfileKeyDraft>();
  const [keyCleared, setKeyCleared] = useState(false);
  const origin = profileOrigin(baseUrl);
  useEffect(() => {
    if (!keyCleared) return;
    const timer = window.setTimeout(() => setKeyCleared(false), 4500);
    return () => window.clearTimeout(timer);
  }, [keyCleared]);
  const aliveRef = useRef(true);
  useEffect(() => {
    aliveRef.current = true;
    return () => { aliveRef.current = false; };
  }, []);
  const {
    modelId, applyModelSelection, modelOptions, fetching, fetchHint, fetchModels,
    detectedMax, contextWindow, currentCtxNum, setContextWindow, setManualCtx, policy, setPolicy,
  } = useProfileModels(existing, fallback, baseUrl, apiKeyDraft, !offline);
  const displayContext = Number.isFinite(currentCtxNum) && currentCtxNum >= 1024
    ? currentCtxNum
    : fallback.context_window;

  const modelHint = fetchHint || (detectedMax
    ? `当前上下文 ${formatContextWindow(detectedMax)}`
    : "填完地址和密钥自动拉取");

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const api_key = keyForEndpoint(apiKeyDraft, baseUrl) || undefined;
    const action = (event.nativeEvent as SubmitEvent).submitter;
    const chosenModel = modelId.trim() || fallback.model_id;
    if (action instanceof HTMLButtonElement && action.value === "test") {
      onTest?.({ id: existing?.id, base_url: baseUrl.trim(), model_id: chosenModel, api_key });
      return;
    }
    const cleanName = name.trim() || deriveProfileName(baseUrl, chosenModel, fallback.defaultName);
    const slug = cleanName.toLowerCase().replace(/[^a-z0-9_-]+/g, "_").replace(/^_+|_+$/g, "") || "custom";
    const parsedWindow = Number(contextWindow);
    const defaultMax = detectedMax ?? fallback.context_window;
    const submittedKey = apiKeyDraft;
    void onSave({
      id: existing?.id ?? (isCustom ? `profile_${slug}_${Date.now().toString(36)}` : `profile_${fallback.key.toLowerCase()}`),
      name: cleanName,
      base_url: baseUrl.trim(),
      model_id: chosenModel,
      role: existing?.role ?? "primary",
      context_window: Number.isInteger(parsedWindow) && parsedWindow >= 1024 && parsedWindow <= 2000000 ? parsedWindow : defaultMax,
      reasoning_replay_policy: policy,
      is_active: true,
      api_key,
    }).then((ok) => {
      if (ok && aliveRef.current) {
        setApiKeyDraft((current) => (current === submittedKey ? undefined : current));
      }
    });
  }

  return <form onSubmit={submit} autoComplete="off">
    <label className="st-field">接口地址（默认 DeepSeek）
      <input required type="url" value={baseUrl} spellCheck={false} disabled={busy}
        placeholder="https://api.deepseek.com/v1"
        onChange={(event) => {
          const next = event.currentTarget.value;
          if (apiKeyDraft && apiKeyDraft.origin !== profileOrigin(next)) {
            setApiKeyDraft(undefined);
            setKeyCleared(true);
          }
          setBaseUrl(next);
        }} />
    </label>
    <label className="st-field">API 密钥
      <input type="password" name="api_key" autoComplete="new-password" disabled={busy || !origin}
        value={apiKeyDraft?.value ?? ""} onChange={(event) => {
          const value = event.currentTarget.value;
          setApiKeyDraft(value ? { origin, value } : undefined);
          setKeyCleared(false);
        }}
        placeholder={existing?.has_api_key && profileOrigin(existing.base_url) === origin
          ? "已加密保存 · 留空保持不变（自动沿用）" : (offline ? "本地加密保存（本地 Ollama 可留空）" : "粘贴密钥后自动获取可用模型（本地 Ollama 可留空）")} />
    </label>
    {keyCleared && <small role="status">接口地址已更改，密钥草稿已清除。请为新地址填写密钥。</small>}
    <div className="st-field">
      <div className="st-model-head">
        <span>{offline ? "模型标识" : "可用模型（自动获取）"}</span>
        {!offline && <span className="st-model-hint mono">{modelHint}</span>}
      </div>
      <div className="st-inline">
        <div className="st-model-sel">
          {!offline && modelOptions.length > 0 ? (
            <SwSelect label="选择可用模型" value={modelId} disabled={busy || fetching}
              options={modelOptions} onChange={(next) => applyModelSelection(next)} />
          ) : (
            <input required value={modelId} spellCheck={false} disabled={busy}
              placeholder={offline ? "如 deepseek-flash" : "输入密钥自动拉取，或手动填 deepseek-flash"}
              onChange={(event) => applyModelSelection(event.currentTarget.value)} />
          )}
        </div>
        {!offline && <button type="button" className="btn" disabled={busy || fetching || !origin}
          onClick={() => void fetchModels(true)}>
          {fetching ? "获取中…" : "获取模型"}
        </button>}
      </div>
    </div>

    <details className="st-panel-note">
      <summary>
        高级参数（上下文 {formatContextWindow(displayContext)} · {policies[policy]}）
      </summary>
      <label className="st-field">档案名称（留空自动按接口命名）
        <input value={name} maxLength={40} placeholder={deriveProfileName(baseUrl, modelId, fallback.defaultName)} disabled={busy}
          onChange={(event) => setName(event.currentTarget.value)} />
      </label>
      <label className="st-field">手动指定模型标识
        <input value={modelId} spellCheck={false} disabled={busy} placeholder="如 deepseek-flash / gpt-4.1"
          onChange={(event) => applyModelSelection(event.currentTarget.value)} />
      </label>
      <div className="st-inline">
        <label className="st-field">上下文窗口（Tokens{detectedMax ? ` · 最大 ${formatContextWindow(detectedMax)}` : ""}）
          <input type="number" min={1024} max={2000000} step={1} value={contextWindow} disabled={busy}
            onChange={(event) => {
              setManualCtx(true);
              setContextWindow(event.currentTarget.value);
            }} />
        </label>
        {detectedMax && currentCtxNum !== detectedMax && (
          <button type="button" className="btn" disabled={busy} onClick={() => {
            setManualCtx(false);
            setContextWindow(String(detectedMax));
          }}>设为最大（{formatContextWindow(detectedMax)}）</button>
        )}
      </div>
      <div className="st-line">
        <div><strong>推理内容策略</strong><small>DeepSeek 思考模式自动启用跨轮保留</small></div>
        <SwSelect label="思考链回放" value={policy} variant="inline" alignRight disabled={busy}
          options={(Object.keys(policies) as ReasoningReplayPolicy[]).map((value) => ({ value, label: policies[value] }))}
          onChange={setPolicy} />
      </div>
    </details>

    <div className="st-bottom">
      <small role="status">{busy ? "正在处理…" : status || (offline ? "" : "填地址和密钥即可自动发现模型")}</small>
      <div className="tools">
        {onDelete && (confirmDelete ? <>
          <button type="button" className="btn danger" disabled={busy} onClick={onDelete}>确认删除</button>
          <button type="button" className="btn" onClick={() => setConfirmDelete(false)}>取消</button>
        </> : <button type="button" className="btn danger" disabled={busy} onClick={() => setConfirmDelete(true)}>删除</button>)}
        {onTest && <button type="submit" value="test" className="btn" disabled={busy}>测试连通</button>}
        <button type="submit" className="cta" disabled={busy}>{offline ? "保存档案" : "保存并启用"}</button>
      </div>
    </div>
  </form>;
}
