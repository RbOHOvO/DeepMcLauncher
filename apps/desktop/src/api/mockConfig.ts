/** 浏览器预览的启动器配置，与原生命令一样在数据目录变更获批后才写入。 */
import type { AppCapabilitiesEvent, AppConfig, NetworkConfigPatch } from "./types";
import { previewError as error } from "./mockData";

export const config: AppConfig = {
  schema_version: 1,
  mirrors: {
    bmclapi: { enabled: true, priority: 100 }, mojang: { enabled: true, priority: 10 },
    priority_order: ["bmclapi", "mojang"],
  },
  network: { doh_enabled: false, proxy_kind: "direct", max_concurrency: 16, user_agent: "DeepMinecraft/0.1.0" },
  accounts: [
    { id: "preview-player", username: "Rubidium", kind: "microsoft",
      uuid: "00000000-0000-4000-8000-000000000001", updated_at: "2026-01-01T00:00:00Z" },
    { id: "preview-ygg", username: "DeepSteve", kind: "yggdrasil",
      yggdrasil_api_url: "https://littleskin.cn/api/yggdrasil",
      uuid: "00000000-0000-4000-8000-000000000002", updated_at: "2026-01-01T00:00:00Z" },
    { id: "preview-offline", username: "CraftOffline", kind: "offline",
      uuid: "00000000-0000-4000-8000-000000000003", updated_at: "2026-01-01T00:00:00Z" },
  ],
  default_account_id: "preview-player",
  ai_enabled: true, ai_profiles: [],
  ui: { theme: "light", accent: "cobalt", fun_kaomoji: true, paper_grain: true, reduce_motion: false },
};

export function capabilities(): AppCapabilitiesEvent {
  return {
    features: {
      ai_workbench: config.ai_enabled, bmclapi_mirror: config.mirrors.bmclapi.enabled,
      mojang_mirror: config.mirrors.mojang.enabled, doh: config.network.doh_enabled,
    },
    ui_slots: config.ai_enabled ? [{ slot: "topbar.right", widget_id: "ai.drawer_toggle", order: 10 }] : [],
  };
}

function parseUrlNoCreds(raw: string, requireHttps: boolean, label: string): string {
  let parsed: URL;
  try { parsed = new URL(raw); } catch { throw error("INVALID_PARAMS", `${label}格式无效。`); }
  if ((requireHttps && parsed.protocol !== "https:") || parsed.username || parsed.password) {
    throw error("INVALID_PARAMS", `${label}须为不含凭据的${requireHttps ? " HTTPS " : ""}地址。`);
  }
  return parsed.href;
}

export async function updateConfig(
  params: Record<string, unknown>,
  askApproval: (command: string, target: string, risk: string) => Promise<void>,
): Promise<AppConfig> {
  const candidate = params.data_root;
  if (candidate !== undefined && candidate !== null
    && (typeof candidate !== "string" || !/^(\/|[A-Za-z]:[\\/]|\\\\)/.test(candidate))) {
    throw error("INVALID_PARAMS", "数据目录须填写绝对路径。");
  }
  if (candidate !== undefined && candidate !== (config.data_root ?? null)) {
    const baseline = config.data_root;
    await askApproval("config.update", candidate ?? "系统默认数据根目录", "更改游戏数据根目录，重启后生效。");
    if (config.data_root !== baseline) throw error("CLONE_BASE_CONFLICT", "数据目录已变更，请重新发起。");
    if (candidate === null) delete config.data_root;
    else config.data_root = candidate;
  }
  if (typeof params.ai_enabled === "boolean") config.ai_enabled = params.ai_enabled;
  if (typeof params.default_memory_mb === "number" && (params.default_memory_mb === 0 || (params.default_memory_mb >= 512 && params.default_memory_mb <= 65536))) {
    config.default_memory_mb = Math.round(params.default_memory_mb);
  }
  if ("ms_client_id" in params) {
    const raw = typeof params.ms_client_id === "string" ? params.ms_client_id.trim() : "";
    if (!raw) delete config.ms_client_id;
    else if (/[\s\p{Cc}]/u.test(raw)) throw error("INVALID_PARAMS", "微软登录 Client ID 无效。");
    else config.ms_client_id = raw;
  }
  if ("update_feed_url" in params) {
    const raw = typeof params.update_feed_url === "string" ? params.update_feed_url.trim() : "";
    if (!raw) delete config.update_feed_url;
    else config.update_feed_url = parseUrlNoCreds(raw, true, "更新源");
  }
  if (params.ui && typeof params.ui === "object") {
    const { theme, accent, fun_kaomoji, paper_grain, reduce_motion } = config.ui;
    const patch = params.ui as Partial<Record<keyof AppConfig["ui"], unknown>>;
    config.ui = {
      theme: typeof patch.theme === "string" ? patch.theme : theme,
      accent: typeof patch.accent === "string" ? patch.accent : accent,
      fun_kaomoji: typeof patch.fun_kaomoji === "boolean" ? patch.fun_kaomoji : fun_kaomoji,
      paper_grain: typeof patch.paper_grain === "boolean" ? patch.paper_grain : paper_grain,
      reduce_motion: typeof patch.reduce_motion === "boolean" ? patch.reduce_motion : reduce_motion,
    };
  }
  if (params.network && typeof params.network === "object") {
    const patch = params.network as NetworkConfigPatch;
    const { doh_url, proxy_host, proxy_port, proxy_cred_key, speed_limit_bytes_per_sec } = patch;
    const network = {
      ...config.network,
      doh_enabled: patch.doh_enabled ?? config.network.doh_enabled,
      proxy_kind: patch.proxy_kind ?? config.network.proxy_kind,
      max_concurrency: patch.max_concurrency ?? config.network.max_concurrency,
      user_agent: patch.user_agent ?? config.network.user_agent,
      ...(doh_url !== undefined && { doh_url: doh_url ?? undefined }),
      ...(proxy_host !== undefined && { proxy_host: proxy_host ?? undefined }),
      ...(proxy_port !== undefined && { proxy_port: proxy_port ?? undefined }),
      ...(proxy_cred_key !== undefined && { proxy_cred_key: proxy_cred_key ?? undefined }),
      ...(speed_limit_bytes_per_sec !== undefined && { speed_limit_bytes_per_sec: speed_limit_bytes_per_sec ?? undefined }),
    };
    if (!Number.isInteger(network.max_concurrency) || network.max_concurrency < 1 || network.max_concurrency > 128) {
      throw error("INVALID_PARAMS", "下载并发须在 1 至 128 之间。");
    }
    if (network.proxy_host && /[@\s/\\]/.test(network.proxy_host)) throw error("INVALID_PARAMS", "请输入不含凭据的代理主机。");
    if (network.doh_url) parseUrlNoCreds(network.doh_url, true, "DoH 地址");
    config.network = network;
  }
  return config;
}
