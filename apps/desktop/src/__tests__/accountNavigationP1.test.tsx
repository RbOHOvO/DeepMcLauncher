//! Exercise explicit Home-to-Assistant navigation and account login identity/cancellation.
import { act, useReducer, useRef } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { mockInstances } from "@/api/mockData";
import { AccountPopover } from "@/components/AccountPopover";
import { FirstRunWizard } from "@/components/FirstRunWizard";
import { HomeDock } from "@/components/HomeDock";
import { useAssistantNavigation } from "@/pages/assistant/useAssistantNavigation";
import AccountSection from "@/pages/settings/AccountSection";
import { appReducer, initialState } from "@/state/reducer";
import type { AppState } from "@/state/types";
import { button, deferred, editField } from "./wave1bDom";

const { call, cancel, refreshAll, pushToast, openVersionAssistant, navigate } = vi.hoisted(() => ({
  call: vi.fn(), cancel: vi.fn(), refreshAll: vi.fn(), pushToast: vi.fn(), openVersionAssistant: vi.fn(), navigate: vi.fn(),
}));
vi.mock("@/api/dmc", async (original) => ({
  ...await original<typeof import("@/api/dmc")>(), dmcCall: call, cancelDmcCall: cancel,
}));
let state: AppState;
vi.mock("@/state/store", () => ({
  useAppSelector: (select: (s: AppState) => unknown) => select(state),
  useAppActions: () => ({ refreshAll, pushToast, openVersionAssistant, navigate }),
  useInstallingTaskInstanceIds: () => new Set<string>(),
}));

let host: HTMLDivElement;
let root: Root;
const [a, b] = mockInstances;
beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  state = {
    ...initialState, instances: [a, b], selectedInstanceId: a.id,
    capabilities: { ...initialState.capabilities, features: { ai_workbench: true } },
  };
  call.mockReset().mockResolvedValue([]);
  cancel.mockReset().mockResolvedValue(true);
  refreshAll.mockReset().mockResolvedValue(undefined);
  pushToast.mockReset();
  openVersionAssistant.mockReset();
  navigate.mockReset();
  host = document.createElement("div");
  document.body.appendChild(host);
  root = createRoot(host);
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
  vi.unstubAllGlobals();
});

it("P1-25 opens Home version A explicitly after the assistant switched to B", async () => {
  function Probe() {
    const [app, dispatch] = useReducer(appReducer, state);
    const nonce = useRef(0);
    openVersionAssistant.mockImplementation((instanceId: string) =>
      dispatch({ type: "openVersionAssistant", target: { instanceId, nonce: ++nonce.current } }));
    const nav = useAssistantNavigation({
      active: app.page === "assistant", instances: app.instances, selectedInstanceId: app.selectedInstanceId,
      assistantTarget: app.assistantTarget, consumeAssistantTarget: (nonce) => dispatch({ type: "consumeAssistantTarget", nonce }),
    });
    return <>
      <HomeDock active={app.page === "home"} instance={a} position={0} inert={false} />
      <button onClick={() => nav.changeScope(`version:${b.id}`)}>Switch to B</button>
      <button onClick={() => dispatch({ type: "navigate", page: "home" })}>Return Home</button>
      <output>{nav.selectedScope.value}/{app.selectedInstanceId}/{app.assistantTarget?.nonce ?? "consumed"}</output>
    </>;
  }
  await act(() => root.render(<Probe />));
  await act(() => button(host, "版本助手").click());
  await act(() => button(host, "Switch to B").click());
  expect(host.querySelector("output")?.textContent).toBe(`version:${b.id}/${a.id}/consumed`);
  await act(() => button(host, "Return Home").click());
  await act(() => button(host, "版本助手").click());
  expect(openVersionAssistant.mock.calls).toEqual([[a.id], [a.id]]);
  expect(host.querySelector("output")?.textContent).toBe(`version:${a.id}/${a.id}/consumed`);
});

it("P1-29 cancels the exact setup call on Skip and ignores late account success", async () => {
  const late = deferred<unknown>();
  call.mockImplementation(async (command: string) => {
    if (command === "system.disk_space") return { data_root: "/test/mc", disks: [] };
    if (command === "auth.create_offline") return late.promise;
    return [];
  });
  const onClose = vi.fn();
  await act(() => root.render(<FirstRunWizard onClose={onClose} inert={false} />));
  await act(() => button(host, "继续").click());
  editField(host.querySelector<HTMLInputElement>('input[name="username"]')!, "PlayerA");
  await act(() => button(host, "创建账号").click());
  const request = call.mock.calls.find(([command]) => command === "auth.create_offline")!;
  expect(request[3]).toMatch(/^onboarding_auth_/);
  await act(() => button(host, "跳过账号").click());
  expect(cancel).toHaveBeenCalledExactlyOnceWith(request[3]);
  await act(() => late.resolve({ id: "late-account" }));
  expect(onClose).toHaveBeenCalledOnce();
  expect(refreshAll).not.toHaveBeenCalled();
});

it.each(["Settings", "Home"])("P1-30 discards discovered roles when username or server changes in %s", async (surface) => {
  const firstServer = "https://skin-a.example/api";
  const secondServer = "https://skin-b.example/api";
  call.mockImplementation(async (command: string, params?: { username: string }) => {
    if (command !== "auth.login_yggdrasil") return [];
    throw {
      code: "CONFLICT", message: "Choose a role", retryable: false,
      hint: `available_profiles=${JSON.stringify([{ id: `role-${params?.username}`, name: `Role ${params?.username}` }])}`,
    };
  });

  const panel = { current: null };
  await act(() => root.render(surface === "Settings"
    ? <AccountSection /> : <AccountPopover open inert={false} panelRef={panel} onClose={vi.fn()} />));
  await act(() => button(host, "外置皮肤站").click());
  const server = host.querySelector<HTMLInputElement>(surface === "Settings" ? 'input[placeholder^="HTTPS"]' : 'input[type="url"]')!;
  const username = host.querySelector<HTMLInputElement>('input[name="username"]')!;
  const password = host.querySelector<HTMLInputElement>('input[name="password"]')!;
  const roleLabel = surface === "Settings" ? "绑定角色" : "选择皮肤站角色";
  const rolePicker = () => host.querySelector(`[aria-label^="${roleLabel}"]`);
  const login = () => call.mock.calls.filter(([cmd]) => cmd === "auth.login_yggdrasil").at(-1)![1];
  async function submit() {
    editField(password, "test-password");
    await act(async () => { username.form!.requestSubmit(); });
  }
  editField(server, firstServer);
  editField(username, "Alice");
  await submit();
  expect(login()).toMatchObject({ username: "Alice", profile_id: null });
  expect(rolePicker()).toBeTruthy();

  await submit();
  expect(login()).toMatchObject({ username: "Alice", profile_id: "role-Alice" });
  editField(username, "Bob");
  expect(rolePicker()).toBeNull();
  await submit();
  expect(login()).toMatchObject({ username: "Bob", profile_id: null });
  expect(rolePicker()).toBeTruthy();

  editField(server, secondServer);
  expect(rolePicker()).toBeNull();
  await submit();
  expect(login()).toMatchObject({ server_url: secondServer, username: "Bob", profile_id: null });
});
