//! 管理模型目录的防抖请求与缓存，并协调模型切换、上下文上限和推理回放策略。
import { useCallback, useLayoutEffect, useMemo, useRef, useState } from "react";
import { dmcCall, toDmcError } from "@/api/dmc";
import type { AiProfileSafeView, ReasoningReplayPolicy } from "@/api/types";
import { formatContextWindow } from "@/pages/assistant/humanFormat";
import { inferMaxContextWindow, type ProviderPreset } from "@/pages/assistant/modelCatalog";
import { aiProfileModelsKey, getCached, peekCached, setCached } from "@/state/dataCache";

interface RemoteModelEntry {
  id: string;
  owned_by?: string;
  context_window?: number;
}

interface ModelsFetchOutcome {
  ok: boolean;
  latency_ms: number;
  models: RemoteModelEntry[];
  message: string;
}

function isLocalUrl(url: string): boolean {
  return /localhost|127\.0\.0\.1|\[::1\]|0\.0\.0\.0/i.test(url);
}

export function profileOrigin(url: string): string {
  try {
    const parsed = new URL(url.trim());
    return parsed.protocol === "http:" || parsed.protocol === "https:" ? parsed.origin : "";
  } catch { return ""; }
}

export interface ProfileKeyDraft { value: string; origin: string }

export function keyForEndpoint(draft: ProfileKeyDraft | undefined, url: string) {
  return draft?.origin && draft.origin === profileOrigin(url) ? draft.value.trim() : "";
}

function inferPolicy(baseUrl: string, modelId: string, fallback: ReasoningReplayPolicy): ReasoningReplayPolicy {
  if (/deepseek|reasoner|thinking|r1/i.test(`${baseUrl} ${modelId}`)) return "preserve_across_turns_with_tools";
  return fallback;
}

export function useProfileModels(
  existing: AiProfileSafeView | undefined,
  fallback: ProviderPreset,
  baseUrl: string,
  apiKeyDraft: ProfileKeyDraft | undefined,
  discover = true,
) {
  const defaultBase = existing?.base_url ?? fallback.base_url;
  const defaultModel = existing?.model_id ?? fallback.model_id;
  const [modelId, setModelId] = useState(defaultModel);
  const [manualCtx, setManualCtx] = useState(false);
  const [contextWindow, setContextWindow] = useState(() => {
    const inferred = inferMaxContextWindow(defaultModel);
    return String(existing?.context_window ?? inferred ?? fallback.context_window);
  });
  const [policy, setPolicy] = useState<ReasoningReplayPolicy>(
    existing?.reasoning_replay_policy ?? fallback.reasoning_replay_policy,
  );
  const initialCached = existing?.has_api_key || isLocalUrl(defaultBase)
    ? peekCached<ModelsFetchOutcome>(aiProfileModelsKey(existing?.id, defaultBase))
    : undefined;
  const [remoteModels, setRemoteModels] = useState<RemoteModelEntry[]>(
    () => (initialCached?.ok ? initialCached.models : []),
  );
  const [fetching, setFetching] = useState(false);
  const [fetchHint, setFetchHint] = useState(
    () => (initialCached?.ok ? `${initialCached.message} · ${initialCached.latency_ms} ms` : ""),
  );
  const fetchSeq = useRef(0);
  const manualCtxRef = useRef(manualCtx);
  manualCtxRef.current = manualCtx;

  const selectedRemote = remoteModels.find((m) => m.id === modelId);
  const detectedMax = selectedRemote?.context_window ?? inferMaxContextWindow(modelId);
  const currentCtxNum = Number.parseInt(contextWindow, 10);

  const applyModelSelection = useCallback((nextModel: string, list: RemoteModelEntry[] = remoteModels) => {
    setModelId(nextModel);
    const remote = list.find((m) => m.id === nextModel);
    const maxCtx = remote?.context_window ?? inferMaxContextWindow(nextModel);
    if (!manualCtxRef.current && maxCtx) setContextWindow(String(maxCtx));
    setPolicy((prev) => (existing ? prev : inferPolicy(baseUrl, nextModel, prev)));
  }, [baseUrl, existing, remoteModels]);

  const applyFetchedOutcome = useCallback((cleanUrl: string, res: ModelsFetchOutcome) => {
    if (res.ok && res.models.length > 0) {
      setRemoteModels(res.models);
      setFetchHint(`${res.message} · ${res.latency_ms} ms`);
      setModelId((current) => {
        if (current && res.models.some((m) => m.id === current)) return current;
        const preferred = (cleanUrl.toLowerCase().includes("deepseek")
          ? res.models.find((m) => m.id === "deepseek-flash") : undefined) ?? res.models[0];
        const maxCtx = preferred.context_window ?? inferMaxContextWindow(preferred.id);
        if (!manualCtxRef.current && maxCtx) setContextWindow(String(maxCtx));
        if (!existing) setPolicy((p) => inferPolicy(cleanUrl, preferred.id, p));
        return preferred.id;
      });
    } else {
      setRemoteModels([]);
      setFetchHint(res.message);
    }
  }, [existing]);

  const fetchModels = useCallback(async (force = false) => {
    const seq = ++fetchSeq.current;
    const cleanUrl = baseUrl.trim();
    if (!profileOrigin(cleanUrl)) {
      setFetching(false);
      setRemoteModels([]);
      setFetchHint("");
      return;
    }
    const key = keyForEndpoint(apiKeyDraft, cleanUrl);
    const canCache = !key;
    const cacheKey = aiProfileModelsKey(existing?.id, cleanUrl);
    if (!force && canCache) {
      const fresh = getCached<ModelsFetchOutcome>(cacheKey);
      if (fresh?.ok && fresh.models.length > 0) {
        setFetching(false);
        applyFetchedOutcome(cleanUrl, fresh);
        return;
      }
    }
    setFetching(true);
    setFetchHint((prev) => prev || "正在自动获取可用模型…");
    try {
      const res = await dmcCall<ModelsFetchOutcome>("ai.profile_models", {
        id: existing?.id, base_url: cleanUrl, api_key: key || undefined,
      });
      if (seq !== fetchSeq.current) return;
      if (canCache && res.ok) setCached(cacheKey, res);
      applyFetchedOutcome(cleanUrl, res);
    } catch (err) {
      if (seq !== fetchSeq.current) return;
      setRemoteModels([]);
      setFetchHint(toDmcError(err).message);
    } finally {
      if (seq === fetchSeq.current) setFetching(false);
    }
  }, [apiKeyDraft, baseUrl, applyFetchedOutcome, existing?.id]);

  // 已有密钥、输入新密钥或本地端点时自动拉取模型（命中缓存 0ms 复用，变更时 450ms 防抖）
  useLayoutEffect(() => {
    if (!discover) return;
    fetchSeq.current += 1;
    setFetching(false);
    const cleanUrl = baseUrl.trim();
    const key = keyForEndpoint(apiKeyDraft, cleanUrl);
    const origin = profileOrigin(cleanUrl);
    const savedKey = existing?.has_api_key && profileOrigin(existing.base_url) === origin;
    const canFetch = origin && (key || savedKey || isLocalUrl(cleanUrl));
    const cached = !key ? getCached<ModelsFetchOutcome>(aiProfileModelsKey(existing?.id, cleanUrl)) : undefined;
    if (canFetch && cached?.ok && cached.models.length > 0) {
      applyFetchedOutcome(cleanUrl, cached);
      return () => { fetchSeq.current += 1; };
    }
    setRemoteModels([]);
    setFetchHint("");
    const timer = canFetch ? window.setTimeout(() => { void fetchModels(); }, 450) : undefined;
    return () => {
      fetchSeq.current += 1;
      window.clearTimeout(timer);
    };
  }, [baseUrl, apiKeyDraft, existing, applyFetchedOutcome, fetchModels, discover]);

  // 其他表单字段的输入不会改变目录，只在模型或远端清单变化时重建选项。
  const modelOptions = useMemo(() => {
    const options = remoteModels.map((model) => {
      const ctx = model.context_window ?? inferMaxContextWindow(model.id);
      const suffix = ctx ? ` · ${formatContextWindow(ctx)}` : "";
      const tag = model.id === "deepseek-flash" ? "（默认推荐）" : "";
      return { value: model.id, label: `${model.id}${suffix}${tag}` };
    });
    if (modelId && !options.some((option) => option.value === modelId)) {
      const ctx = inferMaxContextWindow(modelId);
      const suffix = ctx ? ` · ${formatContextWindow(ctx)}` : "";
      options.unshift({ value: modelId, label: modelId + suffix });
    }
    return options;
  }, [remoteModels, modelId]);

  return {
    modelId, applyModelSelection, modelOptions, fetching, fetchHint, fetchModels,
    detectedMax, contextWindow, currentCtxNum, setContextWindow, setManualCtx, policy, setPolicy,
  };
}
