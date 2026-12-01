//! 协调助手总开关、模型档案选择和保存操作；密钥等输入草稿由当前编辑器持有。
import { memo, useCallback, useEffect, useRef, useState } from "react";
import { dmcCall } from "@/api/dmc";
import type { AiProfileSafeView } from "@/api/types";
import { formatContextWindow } from "@/pages/assistant/humanFormat";
import { PROVIDER_PRESETS as providers } from "@/pages/assistant/modelCatalog";
import { aiProfilesKey, invalidatePrefix, prefetchCached, useCachedQuery } from "@/state/dataCache";
import { useAppActions, useAppSelector } from "@/state/store";
import { HarnessPrefsPanel } from "./HarnessPrefsPanel";
import { ProfileEditor } from "./ProfileEditor";
import { useSettingsAction } from "./settingsActions";

const EMPTY_PROFILES: AiProfileSafeView[] = [];
const NEW_CUSTOM_KEY = "__new_custom__";

interface TestOutcome {
  latency_ms: number;
  message: string;
}

function profileSummary(profile: AiProfileSafeView): string {
  const keyStatus = profile.has_api_key ? "已配密钥" : "未配密钥";
  return `${profile.model_id} · ${formatContextWindow(profile.context_window)} · ${keyStatus}`;
}

export default memo(function AiModelsSection({ offline = false }: { offline?: boolean }) {
  const config = useAppSelector((s) => s.config);
  const { refreshAll } = useAppActions();
  const loadProfiles = useCallback(() => dmcCall<{ profiles: AiProfileSafeView[] }>("ai.profile_list"), []);
  const profileQuery = useCachedQuery<{ profiles: AiProfileSafeView[] }>(aiProfilesKey(), loadProfiles);
  const profiles = profileQuery.data?.profiles ?? EMPTY_PROFILES;
  const [selectedKey, setSelectedKey] = useState<string>("DeepSeek");
  const syncedInitial = useRef(false);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const { run, status, busy } = useSettingsAction();
  const aiEnabled = config?.ai_enabled ?? false;

  useEffect(() => {
    if (syncedInitial.current || !profiles.length) return;
    syncedInitial.current = true;
    const active = profiles.find((p) => p.is_active) ?? profiles[0];
    if (active) setSelectedKey(active.id);
  }, [profiles]);

  const refresh = () => {
    invalidatePrefix(aiProfilesKey());
    invalidatePrefix("ai.profile_models:", false);
  };
  const presetIdOf = (key: string) => `profile_${key.toLowerCase()}`;
  const presetMatches = new Map<string, AiProfileSafeView>();
  const claimedPresetIds = new Set<string>();
  // 先按稳定 ID 匹配，再按旧版显示名认领，避免同一保存档案出现两次。
  for (const item of providers) {
    const byId = profiles.find((p) => p.id === presetIdOf(item.key));
    if (byId) {
      presetMatches.set(item.key, byId);
      claimedPresetIds.add(byId.id);
    }
  }
  for (const item of providers) {
    if (presetMatches.has(item.key)) continue;
    const legacy = profiles.find((p) => !claimedPresetIds.has(p.id) && (p.name === item.key || p.name === item.defaultName));
    if (legacy) {
      presetMatches.set(item.key, legacy);
      claimedPresetIds.add(legacy.id);
    }
  }
  const isCreatingCustom = selectedKey === NEW_CUSTOM_KEY;
  const savedMatch = isCreatingCustom
    ? undefined
    : (profiles.find((p) => p.id === selectedKey) ?? presetMatches.get(selectedKey));
  const presetMatch = providers.find(
    (p) => p.key === selectedKey || (savedMatch !== undefined && presetMatches.get(p.key)?.id === savedMatch.id),
  ) ?? providers[0];
  const extraProfiles = profiles.filter((p) => !claimedPresetIds.has(p.id));

  function selectProfile(key: string) {
    setSelectedKey(key);
    setConfirmDelete(false);
  }

  function toggleAi() {
    void run(async () => {
      const next = !aiEnabled;
      await dmcCall("config.update", { ai_enabled: next });
      await refreshAll();
      if (next) void prefetchCached(aiProfilesKey(), loadProfiles);
      return next ? "已启用内置 AI 助手。" : "已关闭内置 AI 助手。";
    });
  }

  function testProfile(params: Record<string, unknown>) {
    void run(async () => {
      const result = await dmcCall<TestOutcome>("ai.profile_test", params);
      return `${result.message} · ${result.latency_ms} ms`;
    });
  }

  async function saveProfile(params: Record<string, unknown>) {
    let saved = false;
    await run(async () => {
      const profile = await dmcCall<AiProfileSafeView>("ai.profile_upsert", params);
      setSelectedKey(profile.id);
      refresh();
      saved = true;
      return offline ? "模型档案已保存在本地。" : "模型连接参数已保存并激活。";
    });
    return saved;
  }

  function deleteProfile(id: string) {
    void run(async () => {
      await dmcCall("ai.profile_delete", { id });
      selectProfile("DeepSeek");
      refresh();
      return "模型档案已删除。";
    });
  }

  return <div className="st-ai-compact">
    <div className="st-line">
      <div><strong>启用内置 AI 助手</strong><small>关闭后在助手页使用离线工作台和本地模型配置</small></div>
      <button type="button" role="switch" className="toggle" aria-label="启用内置 AI 助手" aria-checked={aiEnabled}
        disabled={!config || busy} onClick={toggleAi}><span>ON</span><span>OFF</span></button>
    </div>
    <div className="st-columns">
      <section>
        <div className="st-lead">
          <h2>模型 Profile</h2>
          <button type="button" className="btn" disabled={busy}
            onClick={() => selectProfile(NEW_CUSTOM_KEY)}>＋ 新增 API</button>
        </div>
        <div className="st-provider-stack">
          {providers.map((item) => {
            const matched = presetMatches.get(item.key);
            const active = !isCreatingCustom && (selectedKey === item.key || (matched !== undefined && selectedKey === matched.id));
            const badge = matched?.is_active
              ? " · 当前默认"
              : item.key === "DeepSeek" && !profiles.length ? " · 默认推荐" : "";
            return <button type="button" key={item.key} className="st-choice st-profile" disabled={busy}
              aria-pressed={Boolean(active)} onClick={() => selectProfile(matched?.id ?? item.key)}>
              <b>{matched?.name ?? item.defaultName}{badge}</b>
              <small>{matched ? profileSummary(matched) : item.desc}</small>
            </button>;
          })}
          {extraProfiles.map((profile) => <button type="button" key={profile.id} className="st-choice st-profile"
            disabled={busy} aria-pressed={!isCreatingCustom && selectedKey === profile.id}
            onClick={() => selectProfile(profile.id)}>
            <b>{profile.name}{profile.is_active ? " · 当前默认" : ""}</b>
            <small>{profileSummary(profile)}</small>
          </button>)}
          {isCreatingCustom && <div className="st-choice st-profile" aria-pressed="true">
            <b>新增 OpenAI 兼容接口</b>
            <small>{offline ? "在本地保存接口、密钥与模型标识" : "仅填地址与密钥，自动拉取可用模型（默认 DeepSeek）"}</small>
          </div>}
        </div>
      </section>
      <section>
        <div className="st-lead">
          <h2>API 连接与模型</h2>
          <span>{isCreatingCustom ? (offline ? "本地配置" : "自动发现") : (savedMatch?.name ?? presetMatch.defaultName)}</span>
        </div>
        <ProfileEditor
          key={isCreatingCustom ? NEW_CUSTOM_KEY : (savedMatch?.id ?? presetMatch.key)}
          existing={savedMatch}
          isCustom={isCreatingCustom || Boolean(savedMatch && !claimedPresetIds.has(savedMatch.id))}
          fallback={presetMatch}
          busy={busy}
          status={status}
          confirmDelete={confirmDelete}
          setConfirmDelete={setConfirmDelete}
          onTest={offline ? undefined : testProfile}
          onSave={saveProfile}
          onDelete={savedMatch ? () => deleteProfile(savedMatch.id) : undefined}
        />
      </section>
    </div>
    {!offline && <HarnessPrefsPanel />}
  </div>;
});
