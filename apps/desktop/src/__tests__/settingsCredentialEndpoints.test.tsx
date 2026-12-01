//! Exercise credential binding through the profile and proxy forms.
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { mockCall } from "@/api/mock";
import type { AppConfig, NetworkSettings } from "@/api/types";
import { PROVIDER_PRESETS } from "@/pages/assistant/modelCatalog";
import NetworkSection from "@/pages/settings/NetworkSection";
import { ProfileEditor } from "@/pages/settings/ProfileEditor";
import { useProfileModels } from "@/pages/settings/useProfileModels";
import PluginsSection from "@/pages/settings/PluginsSection";
import { aiProfileModelsKey, cmdKey, fetchCached, getCached, setCached } from "@/state/dataCache";
import { deferred } from "./wave1bDom";

const { call } = vi.hoisted(() => ({ call: vi.fn() }));
vi.mock("@/api/dmc", async (original) => ({
  ...await original<typeof import("@/api/dmc")>(), dmcCall: call,
}));
const proxyA: NetworkSettings = {
  proxy_kind: "http", proxy_host: "proxy-a.example", proxy_port: 7890, proxy_cred_key: "proxy:legacy_a",
  doh_enabled: false, max_concurrency: 16, user_agent: "test",
};
const state = { config: {
  network: { ...proxyA }, mirrors: { mojang: { enabled: true }, bmclapi: { enabled: true } },
} };
vi.mock("@/state/store", () => ({
  useAppSelector: (select: (s: typeof state) => unknown) => select(state),
  useAppActions: () => ({ refreshAll: async () => {} }),
}));

let host: HTMLDivElement;
let root: Root;
beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  host = document.createElement("div");
  root = createRoot(host);
  state.config.network = { ...proxyA };
});
afterEach(() => {
  act(() => root.unmount());
  call.mockReset();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

function input(selector: string) {
  return host.querySelector<HTMLInputElement>(selector)!;
}
function edit(selector: string, value: string) {
  act(() => {
    const field = input(selector);
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(field, value);
    field.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

it.each(["https://provider-b.example/v1", "", "invalid", "ftp://provider-a.example/v1"])(
  "clears the key for provider A when the endpoint changes to %j", async (nextUrl) => {
    vi.useFakeTimers();
    const providerA = "https://provider-a.example/v1";
    const providerB = "https://provider-b.example/v1";
    const fallback = { ...PROVIDER_PRESETS[0], base_url: providerA };
    call.mockResolvedValue({ ok: true, latency_ms: 10, message: "成功", models: [{ id: "demo" }] });
    await act(() => root.render(<ProfileEditor fallback={fallback} isCustom busy={false} status="" confirmDelete={false}
      setConfirmDelete={vi.fn()} onSave={vi.fn()} onTest={vi.fn()} />));

    edit('[name="api_key"]', "draft-for-a");
    // Case, default port and path changes still identify A.
    edit('[type="url"]', "https://PROVIDER-A.example:443/v2");
    await act(() => vi.advanceTimersByTimeAsync(450));
    expect(call).toHaveBeenCalledWith("ai.profile_models", expect.objectContaining({ api_key: "draft-for-a" }));
    call.mockClear();

    edit('[type="url"]', providerA); // schedule another discovery on A
    edit('[type="url"]', nextUrl);
    expect(input('[name="api_key"]').value).toBe("");
    expect(host.textContent).toContain("密钥草稿已清除");
    edit('[type="url"]', providerB);
    await act(() => vi.advanceTimersByTimeAsync(500));
    expect(call).not.toHaveBeenCalledWith("ai.profile_models", expect.objectContaining({ api_key: "draft-for-a" }));

    edit('[name="api_key"]', "draft-for-b");
    await act(() => vi.advanceTimersByTimeAsync(450));
    expect(call.mock.calls).toEqual([["ai.profile_models", { base_url: providerB, api_key: "draft-for-b", id: undefined }]]);
  },
);

it("guards the discovery request itself when a mismatched draft reaches the hook", async () => {
  vi.useFakeTimers();
  const baseUrl = "https://provider-b.example/v1";
  const fallback = PROVIDER_PRESETS[0];
  const existing = {
    id: "saved-b", name: "B", base_url: baseUrl, model_id: fallback.model_id, context_window: fallback.context_window,
    reasoning_replay_policy: fallback.reasoning_replay_policy, is_active: true, has_api_key: true, role: "primary",
  };
  const draftA = { origin: "https://provider-a.example", value: "draft-for-a" };
  call.mockResolvedValue({ ok: false, message: "测试", models: [] });
  function Probe() {
    useProfileModels(existing, fallback, baseUrl, draftA);
    return null;
  }
  await act(() => root.render(<Probe />));
  await act(() => vi.advanceTimersByTimeAsync(450));
  expect(call.mock.calls).toEqual([["ai.profile_models", { base_url: baseUrl, id: "saved-b", api_key: undefined }]]);
});

it("blocks credentials until proxy B is persisted, then writes and activates B's endpoint key", async () => {
  call.mockImplementation(async (command: string, params?: { network?: NetworkSettings; cred_key?: string }) => {
    if (command === "config.update" && params?.network) {
      state.config.network = { ...state.config.network, ...params.network };
      if (params.network.proxy_cred_key === null) delete state.config.network.proxy_cred_key;
    }
    if (command === "config.set_proxy_credentials") return { cred_key: params?.cred_key };
    return {};
  });
  await act(() => root.render(<NetworkSection />));
  edit('[name="username"]', "test-user");
  edit('[name="password"]', "draft-for-a");
  await act(async () => { input('[name="password"]').form!.requestSubmit(); });
  const keyA = state.config.network.proxy_cred_key;
  expect(keyA).toMatch(/^proxy:[\w.-]+$/);
  call.mockClear();

  edit('[name="host"]', "proxy-b.example");
  edit('[name="username"]', "test-user");
  edit('[name="password"]', "draft-for-b");
  const form = input('[name="password"]').form!;
  const save = form.querySelector("button")!;
  expect(save.disabled).toBe(true);
  expect(form.textContent).toContain("请先保存新的代理地址");
  await act(async () => { form.dispatchEvent(new Event("submit", { cancelable: true, bubbles: true })); });
  expect(call.mock.calls.filter(([command]) => command === "config.set_proxy_credentials")).toEqual([]);

  await act(async () => { input('[name="host"]').form!.requestSubmit(); });
  expect(state.config.network.proxy_host).toBe("proxy-b.example");
  expect(state.config.network.proxy_cred_key).toBeUndefined();
  expect(save.disabled).toBe(false);
  await act(async () => { form.requestSubmit(); });
  const writes = call.mock.calls.filter(([command]) => command === "config.set_proxy_credentials");
  expect(writes).toHaveLength(1);
  const key = writes[0][1].cred_key;
  expect(key).toMatch(/^proxy:[\w.-]+$/);
  expect(key).not.toBe(keyA);
  expect(writes[0][1]).toMatchObject({ username: "test-user", password: "draft-for-b" });
  expect(state.config.network).toMatchObject({ proxy_host: "proxy-b.example", proxy_cred_key: key });
});

it("P1-26 saves and tests the OpenAI preset with Advanced closed", async () => {
  const fallback = PROVIDER_PRESETS.find(({ key }) => key.toLowerCase() === "openai")!;
  const onSave = vi.fn().mockResolvedValue(true);
  const onTest = vi.fn();
  await act(() => root.render(<ProfileEditor fallback={fallback} isCustom={false} busy={false} status="" confirmDelete={false}
    setConfirmDelete={vi.fn()} onSave={onSave} onTest={onTest} />));
  const context = input('input[type="number"]');
  expect(context.value).toBe("1047576");
  expect(context.closest("details")?.open).toBe(false);
  expect(context.validity.valid).toBe(true);
  await act(() => context.form!.requestSubmit(host.querySelector<HTMLButtonElement>('button[value="test"]')!));
  expect(onTest).toHaveBeenCalledOnce();
  await act(() => context.form!.requestSubmit());
  expect(onSave).toHaveBeenCalledWith(expect.objectContaining({ context_window: 1047576 }));
  edit('input[type="number"]', "2000001");
  expect(context.validity.rangeOverflow).toBe(true);
  await act(() => context.form!.requestSubmit());
  expect(onSave).toHaveBeenCalledOnce();
});

it.each(["cached", "invalid", "empty"])("P1-27 cancels slow A discovery when endpoint changes to %s", async (target) => {
  vi.useFakeTimers();
  const a = "http://localhost:23123/v1";
  const b = "http://localhost:23124/v1";
  const result = deferred<unknown>();
  call.mockReturnValue(result.promise);
  setCached(aiProfileModelsKey(undefined, b), {
    ok: true, latency_ms: 5, message: "B models", models: [{ id: "model-b" }],
  });
  function Probe({ url }: { url: string }) {
    const { modelOptions, fetching, fetchHint } = useProfileModels(undefined, PROVIDER_PRESETS[0], url, undefined);
    return <output>{[...modelOptions.map(({ value }) => value), fetching, fetchHint].join(" ")}</output>;
  }
  await act(() => root.render(<Probe url={a} />));
  await act(() => vi.advanceTimersByTimeAsync(450));
  expect(call).toHaveBeenCalledWith("ai.profile_models", expect.objectContaining({ base_url: a }));
  await act(() => root.render(<Probe url={target === "cached" ? b : target === "invalid" ? "not a URL" : ""} />));
  await act(() => result.resolve({ ok: true, latency_ms: 15, message: "A models", models: [{ id: "model-a" }] }));
  expect(host.textContent).not.toMatch(/model-a|A models|true/);
  if (target === "cached") expect(host.textContent).toContain("model-b");
  expect(call).toHaveBeenCalledOnce();
});

it("P1-28 sends only the changed transfer and DoH fields from network settings", async () => {
  state.config.network.speed_limit_bytes_per_sec = 5 * 1024 * 1024;
  call.mockResolvedValue({});
  await act(() => root.render(<NetworkSection />));
  await act(() => host.querySelector<HTMLButtonElement>('[aria-label="DoH 加密解析"]')!.click());
  expect(call).toHaveBeenCalledWith("config.update", { network: { doh_enabled: true } });
  edit('input[max="128"]', "32");
  await act(() => input('input[max="128"]').form!.requestSubmit());
  expect(call).toHaveBeenCalledWith("config.update", { network: { max_concurrency: 32 } });
  edit('input[max="2000"]', "0");
  await act(() => input('input[max="2000"]').form!.requestSubmit());
  expect(call).toHaveBeenCalledWith("config.update", { network: { speed_limit_bytes_per_sec: null } });
  edit('input[name="dohUrl"]', "https://dns.example/query");
  await act(() => input('input[name="dohUrl"]').form!.requestSubmit());
  expect(call).toHaveBeenCalledWith("config.update", { network: { doh_url: "https://dns.example/query" } });
});

it("P1-28 sends narrow DoH patches in Plugins and merges patches in browser preview", async () => {
  call.mockResolvedValue({});
  await act(() => root.render(<PluginsSection />));
  await act(() => host.querySelector<HTMLButtonElement>('[aria-label="DoH 域名解析"]')!.click());
  expect(call).toHaveBeenCalledWith("config.update", { network: { doh_enabled: true } });
  const original = structuredClone((await mockCall("config.get", {}) as AppConfig).network);
  try {
    await mockCall("config.update", { network: { doh_enabled: true, speed_limit_bytes_per_sec: 4096 } });
    await mockCall("config.update", { network: { max_concurrency: 32 } });
    const config = await mockCall("config.get", {}) as AppConfig;
    expect(config.network).toMatchObject({ ...original, doh_enabled: true, max_concurrency: 32, speed_limit_bytes_per_sec: 4096 });
    await mockCall("config.update", { network: { speed_limit_bytes_per_sec: null } });
    expect((await mockCall("config.get", {}) as AppConfig).network.speed_limit_bytes_per_sec).toBeUndefined();
  } finally {
    await mockCall("config.update", { network: { ...original, speed_limit_bytes_per_sec: original.speed_limit_bytes_per_sec ?? null } });
  }
});

it.each(["Network", "Plugins"])("P1-31 invalidates every online catalog when BMCLAPI is toggled from %s", async (section) => {
  const keys = [
    cmdKey("mc.list_versions"), cmdKey("mc.list_loader_versions", { loader: "fabric" }),
    cmdKey("content.search", { source: "modrinth" }), cmdKey("content.search", { source: "curseforge" }),
    cmdKey("content.get_project", { source: "curseforge" }), cmdKey("content.list_versions", { source: "curseforge" }),
  ];
  for (const key of keys) setCached(key, "old source");
  const result = deferred<string>();
  const pending = fetchCached(keys[0], () => result.promise, { force: true });
  const unrelated = cmdKey("java.list");
  setCached(unrelated, "keep");
  call.mockResolvedValue({});
  await act(() => root.render(section === "Network" ? <NetworkSection /> : <PluginsSection />));
  const label = section === "Network" ? "BMCLAPI" : "BMCLAPI 镜像";
  await act(() => host.querySelector<HTMLButtonElement>(`[aria-label="${label}"]`)!.click());
  expect(call).toHaveBeenCalledWith("config.set_mirror_enabled", { mirror_id: "bmclapi", enabled: false });
  result.resolve("late old source");
  await pending;
  expect(keys.map((key) => getCached(key))).toEqual(keys.map(() => undefined));
  expect(getCached(unrelated)).toBe("keep");
});
