//! Exercises MC workflow routing, revisioned mutations, feedback and offline diagnostics at the desktop boundary.
import { invoke } from "@tauri-apps/api/core";
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";
import { dmcCall, mcHarness, resolveAiFeedback, subscribeDmcEvents } from "@/api/dmc";
import type { TrialChoice, TrialObservationEvent } from "@/api/eventTypes";
import coreSchema from "@/api/generated/core-command-schemas.json";
import aiSchema from "@/api/generated/ai-command-schemas.json";
import { historyTimeline } from "@/pages/assistant/chatRecords";
import { InteractiveCards } from "@/pages/assistant/chat/InteractiveCards";
import { PresetEditor } from "@/pages/assistant/tools/PresetEditor";
import { deletePreset, savePreset, togglePreset } from "@/pages/assistant/presetActions";
import type { PresetEntry, SessionOpen } from "@/pages/assistant/sessionTypes";
import { resolveSlashPreset, slashMenu } from "@/pages/assistant/slashCommands";
import { startTurn } from "@/pages/assistant/turnStream";
import { PreflightPanel } from "@/pages/versions/PreflightPanel";
import { fetchCached, invalidatePrefix, preflightKey } from "@/state/dataCache";
import { prewarmInstanceWorkspace } from "@/state/prewarm";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@/state/store", () => ({ useAppActions: () => ({ replyToAiFeedback: resolveAiFeedback, pushToast: vi.fn() }) }));

const scope = { kind: "instance", instance_id: "03" } as const;
const crash: PresetEntry = { id: "builtin.crash", name: "崩溃诊断", cmd: "crash", scope: "instance",
  system_template: "分析启动日志。", template_revision: 1, enabled: true, builtin: true };
const custom = { id: "user.shader", name: "光影排查", cmd: "shader", system_template: "检查渲染器。", scope: "all" } as const;
const trial: TrialObservationEvent = {
  request_id: "feedback", session_id: "session", turn_id: "turn",
  card: { kind: "trial_observation", card: { clone_id: "clone", campaign_id: "campaign", expected_revision: 3,
    trial_id: "trial", trial_run_id: "run", choices: ["reproduced", "not_reproduced", "inconclusive"] } },
};

let root: Root | undefined;
function native() {
  Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
}
async function mount(element: ReturnType<typeof createElement>) {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const host = document.createElement("div");
  root = createRoot(host);
  await act(async () => root!.render(element));
  return host;
}
afterEach(() => {
  if (root) act(() => root!.unmount());
  root = undefined;
  Reflect.deleteProperty(window, "__TAURI_INTERNALS__");
  invalidatePrefix("ai.presets_list:");
  vi.unstubAllGlobals();
  vi.resetAllMocks();
});

describe("slash workflows", () => {
  it.each(["compact", "fork", "undo", "mode", "effort", "model", "memory", "tools", "plugins", "new"])(
    "keeps /%s local even when a catalog entry collides", (cmd) => {
      const collision = { ...crash, cmd };
      expect(resolveSlashPreset("/" + cmd, [collision], scope)).toBeUndefined();
      expect(slashMenu([collision]).filter((item) => item.cmd === "/" + cmd)).toHaveLength(1);
    });
  it("resolves bare and qualified commands and checks scope in both directions", () => {
    expect(resolveSlashPreset("/crash", [crash], scope)).toEqual({ presetId: crash.id, text: "/crash" });
    expect(resolveSlashPreset("/crash 报错", [crash], scope)).toEqual({ presetId: crash.id, text: "报错" });
    expect(resolveSlashPreset("/crash", [crash], { kind: "global" })?.error).toContain("选择一个版本");
    expect(resolveSlashPreset("/shader", [{ ...crash, cmd: "shader", scope: "global" }], scope)?.error).toContain("全局");
    const disabled = { ...crash, enabled: false };
    expect(resolveSlashPreset("/crash", [disabled], scope)).toBeUndefined();
    expect(slashMenu([disabled]).some((item) => item.cmd === "/crash")).toBe(false);
    expect(slashMenu([crash]).at(-1)?.desc).toContain("需选择版本");
  });
  it("sends the preset ID and the player's text through the native turn transport", async () => {
    native();
    const base: SessionOpen = { session_id: "test-preset", scope, events: [], can_undo: false, latest_turn_snapshot_ref: null };
    vi.mocked(invoke).mockResolvedValueOnce({ ok: true, result: { status: { kind: "completed" } } })
      .mockResolvedValueOnce({ ok: true, result: base });
    const done = vi.fn();
    const preset = resolveSlashPreset("/crash 报错", [crash], scope);
    if (!preset?.presetId) throw new Error("Expected the crash workflow");
    startTurn(base, "/crash 报错", "profile", "auto_edit", "high", () => () => {}, scope, { onFinished: done },
      undefined, { preset });
    await vi.waitFor(() => expect(done).toHaveBeenCalled());
    expect(invoke).toHaveBeenCalledWith("dmc_call", expect.objectContaining({ command: "ai.send_message",
      params: { scope, session_id: base.session_id, text: "报错", preset_id: crash.id, mode: "auto_edit", effort: "high", profile_id: "profile" } }));
  });
});

it("binds a workflow only to its matching diary input and forks before the activation", () => {
  const activation = { type: "turn_preset_applied", turn_id: "active", id: crash.id,
    instruction: crash.system_template, template_revision: 1 } as const;
  const timeline = historyTimeline({ session_id: "s", scope, can_undo: false, latest_turn_snapshot_ref: null,
    events: [{ ...activation, turn_id: "abandoned" }, activation,
      { type: "user_input", turn_id: "active", text: "报错", attached_run_id: null, created_at: 1 }] });
  expect(timeline).toHaveLength(1);
  expect(timeline[0]).toMatchObject({ id: "active", presetId: crash.id, startSeq: 1, userText: "报错" });
});

it("uses the displayed list revision for the editor toggle and the returned revisions for custom mutations", async () => {
  native();
  const answer = (revision: number) => ({ ok: true, result: { revision, presets: [crash] } });
  vi.mocked(invoke).mockResolvedValueOnce(answer(7)).mockResolvedValueOnce(answer(8))
    .mockResolvedValueOnce(answer(9)).mockResolvedValueOnce(answer(10));
  const host = await mount(createElement(PresetEditor));
  await act(async () => host.querySelector<HTMLButtonElement>('button[aria-label="启用 /crash"]')!.click());
  const saved = await savePreset(8, custom);
  await deletePreset(saved.revision, custom.id);
  expect(vi.mocked(invoke).mock.calls.map(([, args]) => args)).toMatchObject([
    { command: "ai.presets_list", params: {} },
    { command: "ai.presets_upsert", params: { expected_revision: 7, id: crash.id, enabled: false } },
    { command: "ai.presets_upsert", params: { expected_revision: 8, preset: custom } },
    { command: "ai.presets_delete", params: { expected_revision: 9, id: custom.id } },
  ]);
});

it("preview mutations reject stale revisions and preserve the complete catalog", async () => {
  const initial = await mcHarness.listPresets();
  expect(initial.presets.map((p) => p.cmd)).toEqual(["crash", "conflict", "perf", "bisect", "pack", "migrate"]);
  const created = await savePreset(initial.revision, custom);
  await expect(togglePreset(initial.revision, crash.id, false)).rejects.toMatchObject({ code: "CONFLICT" });
  const edited = await savePreset(created.revision, { ...custom, cmd: "shaders" });
  expect(edited.presets.at(-1)).toMatchObject({ cmd: "shaders", template_revision: edited.revision });
  const removed = await deletePreset(edited.revision, custom.id);
  expect(removed.presets).toEqual(initial.presets);
});

it.each(trial.card.card.choices)("submits one %s observation and shows the receipt", async (choice: TrialChoice) => {
  native();
  vi.mocked(invoke).mockResolvedValue(true);
  const host = await mount(createElement(InteractiveCards, { request: trial }));
  const buttons = host.querySelectorAll("button");
  expect([...buttons].map((b) => b.textContent)).toEqual(["问题复现", "未复现 / 正常", "无法确定"]);
  await act(async () => buttons[trial.card.card.choices.indexOf(choice)].click());
  expect(invoke).toHaveBeenCalledExactlyOnceWith("dmc_resolve_ai_feedback",
    { requestId: trial.request_id, decision: "approved", selectedItems: [choice] });
  expect(host.querySelector('[role="status"]')?.textContent).toContain("已提交");
  expect(host.querySelector("button")).toBeNull();
});

it("browser /bisect waits for an observation and records the selected item", async () => {
  const unsubscribe = await subscribeDmcEvents((event) => {
    if (event.topic === "ai.feedback_requested" && event.payload.card.kind === "trial_observation") {
      void resolveAiFeedback(event.payload.request_id, "approved", ["inconclusive"]);
    }
  });
  try {
    const result = await dmcCall<{ text: string }>("ai.send_message", {
      scope, session_id: "preview-bisect", text: "/bisect", preset_id: "builtin.bisect", profile_id: "preview", mode: "auto_edit",
    });
    expect(result.text).toContain("无法确定");
    const reopened = await dmcCall<SessionOpen>("ai.session_open", { scope, session_id: "preview-bisect" });
    expect(reopened.events).toContainEqual(expect.objectContaining({ type: "feedback_resolved", selected_items: ["inconclusive"] }));
  } finally { unsubscribe(); }
});

it("registers the four commands and runs preflight offline for the selected version", async () => {
  expect(coreSchema["mc.preflight"]).toMatchObject({ offline_supported: true, risk_policy: "safe" });
  for (const command of ["ai.presets_list", "ai.presets_upsert", "ai.presets_delete"]) expect(aiSchema).toHaveProperty([command]);
  const config = await dmcCall<{ ai_enabled: boolean }>("config.get");
  await dmcCall("config.update", { ai_enabled: false });
  try {
    const host = await mount(createElement(PreflightPanel, { instanceId: "03", onClose: vi.fn() }));
    await act(() => vi.dynamicImportSettled());
    expect(host.textContent).toContain("×500");
    expect(host.textContent).toContain("加载器 JVM 参数");
    expect(host.textContent!.indexOf("GC_COLLECTOR_CONFLICT")).toBeLessThan(host.textContent!.indexOf("HEAP_LOW_HEADROOM"));
    const report = await mcHarness.preflight({ instance_id: "03" });
    expect(report).toMatchObject({ schema_version: 1, target: { instance_id: "03", clone_id: null },
      java: { required_major: 21 }, heap: { xmx_mib: 8192 }, log_groups: [{ count: 500 }], coverage: { partial: true } });
    await expect(dmcCall("mc.preflight", { instance_id: "03", clone_id: "clone" })).rejects.toMatchObject({ code: "INVALID_PARAMS" });
    await expect(mcHarness.preflight({ instance_id: "03", run_id: "preview-run-02" })).rejects.toMatchObject({ code: "SANDBOX_VIOLATION" });
  } finally { await dmcCall("config.update", { ai_enabled: config.ai_enabled }); }
});

it("uses the selected version's prewarmed report on the first commit and reruns only on request", async () => {
  const key = preflightKey("03");
  invalidatePrefix(key);
  prewarmInstanceWorkspace("03");
  await fetchCached(key, () => Promise.reject(new Error("Missing preflight prefetch")));
  const run = vi.spyOn(mcHarness, "preflight");
  try {
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    const host = document.createElement("div");
    root = createRoot(host);
    act(() => root!.render(createElement(PreflightPanel, { instanceId: "03", onClose: vi.fn() })));
    expect(host.textContent).toContain("×500");
    expect(host.querySelector('[role="status"]')).toBeNull();
    expect(run).not.toHaveBeenCalled();
    await act(async () => host.querySelector("button")!.click());
    expect(run).toHaveBeenCalledExactlyOnceWith({ instance_id: "03" });
    expect(host.textContent).toContain("×500");
  } finally {
    run.mockRestore();
  }
});
