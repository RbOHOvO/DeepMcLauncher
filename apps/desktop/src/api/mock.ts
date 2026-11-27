/** 仅供浏览器预览的内存命令实现、审批样本与本地事件总线。 */
import { javaMajor, mockInstances, previewCoreCall, previewError as error, previewInstance as instanceById, trashBytes } from "./mockData";
import type {
  AccountKind, AccountRecord, AppCapabilitiesEvent, AppConfig, DesktopL3ApprovalEvent, DiskSpace,
  DmcEventEnvelope, FeedbackDecision, InstanceSubdirKind, JavaRuntime, L3Decision, NetworkSettings,
  LaunchHandle, PendingApprovalsSnapshot,
} from "./types";

type Params = Record<string, unknown>;
type EventHandler = (event: DmcEventEnvelope) => void;
const listeners = new Set<EventHandler>();
const l3 = new Map<string, {
  event: DesktopL3ApprovalEvent;
  deadline: number;
  finish?: (decision: L3Decision) => void;
}>();
const feedback = new Map<string, PendingApprovalsSnapshot["ai_feedback"][number]>();
let finishFeedback: ((id: string, decision: FeedbackDecision, items?: string[]) => void) | undefined;
const config: AppConfig = {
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
const mockJava: JavaRuntime[] = [{
  path: "<DataRoot>/shared/java/temurin-21/bin/java", major_version: 21, full_version: "21.0.8",
  arch: "arm64", vendor: "Eclipse Adoptium", managed_by_dmc: true,
}];
const deviceHandles = new Map<string, number>();
const runs = new Map<string, LaunchHandle>([["02", 41_208], ["04", 43_916]].map(([id, processId]) => {
  const instance_id = String(id);
  const run_id = `preview-run-${instance_id}`;
  return [run_id, { run_id, instance_id, pid: Number(processId), log_file: "<DataRoot>/logs/latest.log", started_at: 0 }];
}));
function emit(event: DmcEventEnvelope) {
  for (const listener of listeners) listener(structuredClone(event));
}

export function publishMockEvent(event: DmcEventEnvelope) {
  if (event.topic === "desktop.l3_approval_requested" && !l3.has(event.payload.request_id)) {
    const seconds = Math.min(60, Math.max(0, event.payload.fixed_timeout_secs));
    l3.set(event.payload.request_id, {
      event: event.payload,
      deadline: performance.now() + seconds * 1000,
    });
  }
  if (event.topic === "ai.feedback_requested") feedback.set(event.payload.request_id, event.payload);
  emit(event);
}

export function subscribeMockEvents(listener: EventHandler) {
  listeners.add(listener);
  queueMicrotask(() => {
    if (!listeners.has(listener)) return;
    for (const { run_id, instance_id } of runs.values()) {
      listener({ topic: "mc.process_state", payload: { run_id, instance_id, state: "RUNNING" } });
    }
  });
  return () => { listeners.delete(listener); };
}

export function mockPendingApprovals(): PendingApprovalsSnapshot {
  const now = performance.now();
  return structuredClone({
    l3: [...l3.values()].filter(({ deadline }) => deadline > now).map(({ event, deadline }) => ({
      ...event, fixed_timeout_secs: Math.ceil((deadline - now) / 1000),
    })),
    ai_feedback: [...feedback.values()],
  });
}

export function resolveMockL3(requestId: string, decision: L3Decision): boolean {
  const request = l3.get(requestId);
  if (!request) return false;
  l3.delete(requestId);
  const expired = performance.now() >= request.deadline;
  request.finish?.(expired ? "Timeout" : decision);
  return !expired || decision === "Timeout";
}

export function resolveMockFeedback(requestId: string, decision: FeedbackDecision, items?: string[]): boolean {
  const found = feedback.delete(requestId);
  if (found) finishFeedback?.(requestId, decision, items);
  return found;
}

export async function mockReadArtifact(sessionId: string, artifactId: string, offset: number, limit: number) {
  const { readPreviewArtifact } = await import("@/pages/assistant/previewAssistant");
  return readPreviewArtifact(sessionId, artifactId, offset, limit);
}

function capabilities(): AppCapabilitiesEvent {
  return {
    features: {
      ai_workbench: config.ai_enabled, bmclapi_mirror: config.mirrors.bmclapi.enabled,
      mojang_mirror: config.mirrors.mojang.enabled, doh: config.network.doh_enabled,
    },
    ui_slots: config.ai_enabled ? [{ slot: "topbar.right", widget_id: "ai.drawer_toggle", order: 10 }] : [],
  };
}

function askApproval(command: string, target_summary: string, risk_summary: string): Promise<void> {
  const request_id = crypto.randomUUID();
  const event: DesktopL3ApprovalEvent = {
    request_id, channel: "desktop_ui", command, target_summary, risk_summary, fixed_timeout_secs: 60,
  };
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => resolveMockL3(request_id, "Timeout"), 60_000);
    l3.set(request_id, {
      event,
      deadline: performance.now() + 60_000,
      finish(decision) {
        clearTimeout(timer);
        if (decision === "Approved") resolve();
        else if (decision === "Timeout") reject(error("APPROVAL_TIMEOUT", "审批已超时。"));
        else reject(error("APPROVAL_DENIED", "已取消操作。"));
      },
    });
    emit({ topic: "desktop.l3_approval_requested", payload: event });
  });
}

async function updateConfig(params: Params): Promise<AppConfig> {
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
    const network = params.network as NetworkSettings;
    if (!Number.isInteger(network.max_concurrency) || network.max_concurrency < 1 || network.max_concurrency > 128) {
      throw error("INVALID_PARAMS", "下载并发须在 1 至 128 之间。");
    }
    if (network.proxy_host && /[@\s/\\]/.test(network.proxy_host)) throw error("INVALID_PARAMS", "请输入不含凭据的代理主机。");
    if (network.doh_url) {
      const url = new URL(network.doh_url);
      if (url.username || url.password) throw error("INVALID_PARAMS", "DoH 地址不能包含凭据。");
    }
    config.network = structuredClone(network);
  }
  emit({ topic: "app.capabilities", payload: capabilities() });
  return config;
}

function createAccount(kind: AccountKind, params: Params): AccountRecord {
  const username = kind === "microsoft" ? "MicrosoftPlayer" : String(params.username ?? "").trim();
  if (!username) throw error("INVALID_PARAMS", "请输入玩家名称。");
  const uuid = crypto.randomUUID();
  const account: AccountRecord = {
    id: uuid, uuid: typeof params.custom_uuid === "string" ? params.custom_uuid : uuid,
    kind, username, updated_at: new Date().toISOString(),
  };
  config.accounts.push(account);
  if (params.set_as_default === true || !config.default_account_id) config.default_account_id = account.id;
  return account;
}

function diskSpace(): DiskSpace {
  return {
    disks: [{ name: "预览磁盘", mount_point: "/preview", available_bytes: 96 * 2 ** 30, total_bytes: 256 * 2 ** 30 }],
    app_dir: "<AppDir>", data_root: config.data_root ?? "<DataRoot>", trash_bytes: trashBytes(),
  };
}

export function mockOpenInstanceSubdir(instanceId: string, kind: InstanceSubdirKind): string {
  instanceById(instanceId);
  const suffix = { root: "", crash_reports: "crash-reports", resource_packs: "resourcepacks", shader_packs: "shaderpacks" };
  const dir = kind in suffix ? suffix[kind as keyof typeof suffix] : kind;
  return ["<DataRoot>", "instances", instanceId, dir].filter(Boolean).join("/");
}

const previewShotSvg = (title: string, accent: string, bg: string) =>
  `data:image/svg+xml;utf8,${encodeURIComponent(
    `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 640 360"><rect width="640" height="360" fill="${bg}"/>`
    + `<polygon points="0,280 210,130 390,250 520,165 640,240 640,360 0,360" fill="${accent}" opacity="0.28"/>`
    + `<rect x="44" y="44" width="76" height="76" fill="${accent}"/><rect x="136" y="44" width="22" height="76" fill="#EFECE6" opacity="0.7"/>`
    + `<text x="44" y="318" fill="#EFECE6" font-family="monospace" font-size="22" font-weight="700">${title}</text></svg>`,
  )}`;

const mockShots = new Map([
  ["01", [
    { file_name: "2026-11-26_14.22.10.png", size_bytes: 1_842_000, modified_at: 1795674130,
      data: previewShotSvg("CREATE WORKSHOP · 1920x1080", "#2E5BFF", "#12151E") },
    { file_name: "2026-11-25_21.08.44.png", size_bytes: 2_190_500, modified_at: 1795612124,
      data: previewShotSvg("BRASS FOUNDRY · 1920x1080", "#E5931A", "#171411") },
  ]],
]);

export function mockListScreenshots(instanceId: string) {
  instanceById(instanceId);
  return (mockShots.get(instanceId) ?? []).map(({ file_name, size_bytes, modified_at }) => ({
    file_name, rel_path: `screenshots/${file_name}`, size_bytes, modified_at,
  }));
}

export function mockReadScreenshot(instanceId: string, fileName: string): string {
  const item = (mockShots.get(instanceId) ?? []).find((shot) => shot.file_name === fileName);
  if (!item) throw error("NOT_FOUND", "预览截图不存在。");
  return item.data;
}

function mockLaunch(params: Params): LaunchHandle {
  const instance = instanceById(params.instance_id);
  const run_id = crypto.randomUUID();
  const run = {
    run_id, instance_id: instance.id, pid: 41_200 + runs.size,
    log_file: "<DataRoot>/logs/latest.log", started_at: Math.floor(Date.now() / 1000),
  };
  runs.set(run_id, run);
  emit({ topic: "mc.process_state", payload: { run_id, instance_id: instance.id, state: "STARTING" } });
  setTimeout(() => {
    if (!runs.has(run_id)) return;
    emit({ topic: "mc.process_state", payload: { run_id, instance_id: instance.id, state: "RUNNING" } });
    emit({ topic: "mc.log_batch", payload: { run_id, seq: 1, dropped_frames: 0, lines: ["[INFO] 预览运行已就绪。"] } });
  }, 250);
  return run;
}

async function progress(label: string, total_files: number) {
  const task_id = crypto.randomUUID();
  const total_bytes = total_files * 2 ** 20;
  for (const ratio of [0.1, 0.5, 0.85, 1]) {
    emit({ topic: "task.progress_batch", payload: { dropped_frames: 0, tasks: [{
      task_id, label, completed_bytes: Math.round(total_bytes * ratio), total_bytes,
      speed_bytes_per_sec: 6 * 2 ** 20, completed_files: Math.round(total_files * ratio), total_files,
      status: ratio === 1 ? "completed" : "running",
    }] } });
    if (ratio < 1) await new Promise<void>((resolve) => setTimeout(resolve, 180));
  }
  return { downloaded_files: total_files, downloaded_bytes: total_bytes };
}
const skinPresets = [{ name: "LittleSkin", api_url: "https://littleskin.cn/api/yggdrasil" },
  { name: "Blessing Skin", api_url: "https://skin.example.invalid/api/yggdrasil" },
  { name: "Ely.by", api_url: "https://authserver.ely.by" }];

function parseSkin(params: Params) {
  try {
    const raw = String(params.shortcut_url ?? params.url ?? "").trim();
    const prefix = "authlib-injector:yggdrasil-server:";
    const url = new URL(raw.startsWith(prefix) ? decodeURIComponent(raw.slice(prefix.length)) : raw);
    if (url.protocol !== "https:" || url.username || url.password) throw Error();
    return { api_url: url.href, parsed_url: url.href, discovered: params.discover === true,
      resolved_origin: url.origin, cross_origin_redirect: false, skin_domains: [] };
  } catch { throw error("INVALID_PARAMS", "请输入有效的 HTTPS 皮肤站地址。"); }
}
function javaPlan(mc_version: unknown) {
  const required_major = javaMajor(mc_version);
  const target_arch = required_major === 8 ? "x86_64" : "arm64";
  const existing_match = mockJava.find((row) => row.major_version === required_major && row.arch === target_arch);
  return { mc_version, plan: { required_major, target_arch, requires_rosetta: target_arch === "x86_64", existing_match,
    download_source: existing_match ? undefined : "adoptium_temurin" },
    rosetta: { state: "installed", install_command: null }, installed_count: mockJava.length };
}

function installJava(params: Params) {
  const major_version = Number(params.major_version ?? params.major);
  const arch = params.arch === "x86_64" || (params.arch === undefined && major_version === 8) ? "x86_64" : "arm64";
  const install_dir = `<DataRoot>/shared/java/temurin-${major_version}-${arch}`;
  const path = `${install_dir}/bin/java`;
  const runtime: JavaRuntime = { major_version, arch, path, full_version: `${major_version}.0.1`,
    vendor: "Eclipse Adoptium", managed_by_dmc: true };
  if (!mockJava.some((entry) => entry.path === path)) mockJava.push(runtime);
  return { java_path: path, install_dir, major_version, arch, source: "adoptium_temurin", runtime };
}

async function dispatch(command: string, params: Params): Promise<unknown> {
  if (command.startsWith("ai.") || command === "artifact.read") {
    const { previewAiCall, resolvePreviewFeedback } = await import("@/pages/assistant/previewAssistant");
    finishFeedback = resolvePreviewFeedback;
    return await previewAiCall(command, params, config.ai_enabled, {
      publish: publishMockEvent, clear: (requestId) => { feedback.delete(requestId); },
    });
  }
  switch (command) {
    case "app.status": return capabilities();
    case "config.get": return config;
    case "config.schema": return { type: "object", title: "AppConfig" };
    case "config.update": return await updateConfig(params);
    case "config.set_mirror_enabled": {
      const id = params.mirror_id;
      if (id !== "bmclapi" && id !== "mojang") throw error("NOT_FOUND", "下载源不存在。");
      const enabled = params.enabled === true;
      config.mirrors[id].enabled = enabled;
      emit({ topic: "app.capabilities", payload: capabilities() });
      return { mirror_id: id, enabled, mirrors: config.mirrors };
    }
    case "config.set_proxy_credentials": return { cred_key: String(params.cred_key) };
    case "auth.list": return { accounts: config.accounts, default_account_id: config.default_account_id ?? null };
    case "auth.create_offline": return createAccount("offline", params);
    case "auth.login_microsoft_browser": return createAccount("microsoft", params);
    case "auth.login_yggdrasil": {
      const { api_url } = parseSkin({ url: params.server_url ?? params.api_url });
      const account = createAccount("yggdrasil", params);
      account.yggdrasil_api_url = api_url;
      return account;
    }
    case "auth.yggdrasil_presets": return skinPresets;
    case "auth.parse_yggdrasil_shortcut": return parseSkin(params);
    case "auth.start_microsoft_device": {
      const device_handle_id = crypto.randomUUID();
      const expires_in_secs = 900;
      deviceHandles.set(device_handle_id, Date.now() + expires_in_secs * 1000);
      return { device_handle_id, user_code: "DEMO7421", verification_uri: "https://microsoft.com/devicelogin",
        expires_in_secs, interval_secs: 5, message: "浏览器预览设备码" };
    }
    case "auth.poll_microsoft_device": {
      const id = String(params.device_handle_id);
      const deadline = deviceHandles.get(id);
      deviceHandles.delete(id);
      if (!deadline || Date.now() >= deadline) throw error("NOT_FOUND", "设备码已过期，请重新获取。");
      return createAccount("microsoft", params);
    }
    case "auth.remove":
    case "auth.set_default": {
      const account = config.accounts.find(({ id }) => id === params.account_id);
      if (!account) throw error("NOT_FOUND", "指定账号不存在。");
      if (command === "auth.set_default") {
        config.default_account_id = account.id;
        return null;
      }
      config.accounts.splice(config.accounts.indexOf(account), 1);
      if (config.default_account_id === account.id) config.default_account_id = config.accounts[0]?.id;
      return { removed_account: account, default_account_id: config.default_account_id ?? null };
    }
    case "instance.list": return mockInstances;
    case "instance.get": return instanceById(params.instance_id ?? params.id);
    case "java.list":
    case "java.scan": return mockJava;
    case "java.match": return javaPlan(params.mc_version);
    case "java.install": return installJava(params);
    case "system.disk_space": return diskSpace();
    case "mc.launch": return mockLaunch(params);
    case "mc.subdir": return mockOpenInstanceSubdir(String(params.instance_id), params.kind as InstanceSubdirKind);
    case "mc.stop": {
      const run_id = String(params.run_id);
      const run = runs.get(run_id);
      if (!run) throw error("PROCESS_NOT_FOUND", "运行任务已退出。");
      runs.delete(run_id);
      emit({ topic: "mc.process_state", payload: { run_id, instance_id: run.instance_id, state: "EXITED", exit_code: 0 } });
      return null;
    }
    default: return await previewCoreCall(command, params, {
      approve: askApproval, progress,
      writable(id) {
        if ([...runs.values()].some(({ instance_id }) => instance_id === id)) throw error("INSTANCE_BUSY", "版本正在运行。");
      },
    });
  }
}

export async function mockCall(command: string, params: Params): Promise<unknown> {
  return structuredClone(await dispatch(command, params));
}

export async function mockInspectDroppedModpack(path: string) {
  const fileName = path.trim().split(/[\\/]/).pop() ?? "preview-pack.mrpack";
  const isMrpack = /\.mrpack$/i.test(fileName);
  const name = fileName.replace(/\.(mrpack|zip)$/i, "") || "预览整合包";
  return {
    format: isMrpack ? "modrinth" as const : "curseforge" as const,
    name,
    version: "1.0.0",
    summary: "浏览器预览整合包清单元数据",
    mc_version: "1.21.8",
    loader: "fabric" as const,
    loader_version: "0.16.14",
    remote_file_count: isMrpack ? 18 : 0,
    override_file_count: 12,
    skipped_curseforge_files: 0,
  };
}

export async function mockImportDroppedModpack(path: string, customName?: string) {
  const fileName = path.trim().split(/[\\/]/).pop() ?? "preview-pack.mrpack";
  const isMrpack = /\.mrpack$/i.test(fileName);
  const name = customName?.trim() || fileName.replace(/\.(mrpack|zip)$/i, "") || "预览整合包";
  await progress("instance.import", isMrpack ? 12 : 6);
  const id = `mc_${crypto.randomUUID()}`;
  const seed = structuredClone(mockInstances[0]);
  mockInstances.push({
    ...seed,
    id,
    name,
    mutation_rev: 0,
    starred: false,
    created_at: new Date().toISOString(),
    stats: { play_time_sec: 0 },
    game: { mc_version: "1.21.8", loader: "fabric", loader_version: "0.16.14" },
  });
  return {
    instance_id: id,
    name,
    format: isMrpack ? "modrinth" : "curseforge",
    mc_version: "1.21.8",
    loader: "fabric",
    loader_version: "0.16.14",
    extracted_files: 12,
    downloaded_pack_files: isMrpack ? 18 : 0,
    downloaded_core_files: 24,
    skipped_curseforge_files: 0,
    required_java_major: 21,
  };
}
