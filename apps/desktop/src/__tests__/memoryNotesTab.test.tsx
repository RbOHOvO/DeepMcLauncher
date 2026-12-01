//! 覆盖助手笔记的异步读取、只读预览、条件写入与版本修订刷新。
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { dmcCall } from "@/api/dmc";
import { mockInstances } from "@/api/mockData";
import { MemoryNotesTab } from "@/pages/assistant/tools/MemoryNotesTab";
import type { MemorySnapshot } from "@/pages/assistant/sessionTypes";
import { deferred } from "./wave1bDom";
import { getCached, setCached, snapshotListKey, workspaceReadKey } from "@/state/dataCache";

vi.mock("@/api/dmc", async (importOriginal) => ({
  ...await importOriginal<typeof import("@/api/dmc")>(), dmcCall: vi.fn(),
}));
const { refreshAll } = vi.hoisted(() => ({ refreshAll: vi.fn() }));
vi.mock("@/state/store", () => ({ useAppActions: () => ({ refreshAll }) }));

const sha = "a".repeat(64);
const toast = vi.fn();
let host: HTMLDivElement;
let root: Root;

function snapshot(id: string, patch: Partial<MemorySnapshot> = {}): MemorySnapshot {
  return {
    instance_id: id, global_memory: "global", global_bytes: 6, global_total_bytes: 6,
    global_max_bytes: 16384, global_sha256: sha, global_truncated: false, global_contains_redactions: false,
    instance_notes: id, instance_bytes: id.length, instance_total_bytes: id.length, instance_max_bytes: 32768,
    instance_sha256: sha, instance_truncated: false, instance_contains_redactions: false, ...patch,
  };
}

async function render(id: string) {
  await act(() => root.render(<MemoryNotesTab instances={mockInstances} onToast={toast} defaultInstanceId={id} />));
}

function editor(label = "版本笔记") {
  return host.querySelector<HTMLTextAreaElement>(`textarea[aria-label="${label}"]`)!;
}

function button(label: string) {
  return [...host.querySelectorAll("button")].find((item) => item.textContent === label)!;
}

function edit(input: HTMLTextAreaElement, value: string) {
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(input, value);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.resetAllMocks();
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
  vi.unstubAllGlobals();
});

it("ignores A's late response, including its hash, after B loads and is edited", async () => {
  let finishA!: (value: MemorySnapshot) => void;
  vi.mocked(dmcCall).mockImplementation(async (command, params) => {
    if (command === "ai.memory_set") return { saved: true, after_rev: 4 };
    if (params?.instance_id === "01") return new Promise((resolve) => { finishA = resolve; });
    return snapshot("02", { instance_sha256: "b".repeat(64) });
  });
  await render("01");
  await render("02");
  expect(editor().value).toBe("02");
  edit(editor(), "new B");
  await act(() => finishA(snapshot("01")));
  expect(editor().value).toBe("new B");
  await act(() => button("保存版本笔记").click());
  expect(dmcCall).toHaveBeenCalledWith("ai.memory_set", {
    scope: "instance", content: "new B", instance_id: "02", expected_sha256: "b".repeat(64),
  });
});

it("rejects an unexpected response ID even for the latest request", async () => {
  vi.mocked(dmcCall).mockResolvedValue(snapshot("02"));
  await render("01");
  expect(editor().value).toBe("");
  expect(button("保存版本笔记").disabled).toBe(true);
  expect(host.textContent).toContain("读取结果与所选版本不符");
});

it.each(["truncated", "contains_redactions"] as const)("locks both editors on %s and shows real file sizes", async (flag) => {
  vi.mocked(dmcCall).mockResolvedValue(snapshot("01", {
    [`instance_${flag}`]: true, [`global_${flag}`]: true, instance_total_bytes: 41900, global_total_bytes: 27401,
  }));
  await render("01");
  for (const label of ["版本笔记", "全局记忆"]) {
    expect(editor(label).readOnly).toBe(true);
    expect(button(`保存${label}`).disabled).toBe(true);
    const clear = editor(label).parentElement!.querySelector<HTMLButtonElement>(".pl-editor-foot .btn")!;
    expect(clear.disabled).toBe(true);
    await act(() => clear.click());
  }
  expect(host.textContent).toContain("41900 字节");
  expect(host.textContent).toContain("27401 字节");
  expect(host.textContent).toContain("已设为只读");
  expect(vi.mocked(dmcCall).mock.calls.some(([cmd]) => cmd === "ai.memory_set")).toBe(false);
});

it.each([sha, null])("conditionally saves with the original fingerprint %s and refreshes version caches", async (hash) => {
  const keys = [snapshotListKey("01"), workspaceReadKey("01", ".dmc/PROJECT.md")];
  for (const key of keys) setCached(key, "stale");
  vi.mocked(dmcCall).mockImplementation(async (cmd) => cmd === "ai.memory_get"
    ? snapshot("01", { instance_sha256: hash, instance_notes: hash ? "existing note" : "" })
    : { saved: true, after_rev: 5, before_rev: 4, snapshot_id: "snap", sha256: sha });
  await render("01");
  edit(editor("全局记忆"), "unsaved preference");
  edit(editor(), "project note");
  await act(() => button("保存版本笔记").click());
  expect(dmcCall).toHaveBeenCalledWith("ai.memory_set", {
    scope: "instance", instance_id: "01", content: "project note",
    ...(hash === null ? { expected_absent: true } : { expected_sha256: hash }),
  });
  expect(refreshAll).toHaveBeenCalledOnce();
  for (const key of keys) expect(getCached(key)).toBeUndefined();
  expect(editor("全局记忆").value).toBe("unsaved preference");
});

it("also binds changes to the global document fingerprint", async () => {
  vi.mocked(dmcCall).mockResolvedValue(snapshot("01"));
  await render("01");
  edit(editor("全局记忆"), "preference");
  edit(editor(), "unsaved version notes");
  await act(() => button("保存全局记忆").click());
  expect(editor().value).toBe("unsaved version notes");
  expect(button("保存版本笔记").disabled).toBe(false);
  expect(dmcCall).toHaveBeenCalledWith("ai.memory_set", {
    scope: "global", content: "preference", expected_sha256: sha,
  });
  expect(refreshAll).not.toHaveBeenCalled();
});

it("P1-24 keeps the sibling editor usable while the saved document is reread", async () => {
  const reread = deferred<MemorySnapshot>();
  let reads = 0;
  vi.mocked(dmcCall).mockImplementation(async (command) => {
    if (command === "ai.memory_set") return { saved: true, sha256: sha };
    return reads++ === 0 ? snapshot("01") : reread.promise;
  });
  await render("01");
  edit(editor("全局记忆"), "new global");
  edit(editor(), "first draft");
  await act(() => button("保存全局记忆").click());
  expect(editor().disabled).toBe(false);
  edit(editor(), "updated while waiting");
  await act(() => reread.resolve(snapshot("01", { global_memory: "new global", instance_notes: "other disk note" })));
  expect(editor().value).toBe("updated while waiting");
  expect(button("保存全局记忆").disabled).toBe(true);
  expect(button("保存版本笔记").disabled).toBe(false);
});
