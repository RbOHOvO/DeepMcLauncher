//! Exercise the resource tab's bulk removal and nine-second Undo against the preview command handlers.
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import * as api from "@/api/dmc";
import { mockInstances } from "@/api/mockData";
import type { InstanceRecord } from "@/api/types";
import ResourcesTab from "@/pages/versions/ResourcesTab";
import type { InstalledMod } from "@/pages/versions/modFiles";

vi.mock("@/state/store", () => {
  const actions = { navigate: vi.fn(), pushToast: vi.fn(), refreshAll: vi.fn() };
  return { useAppActions: () => actions };
});

let host: HTMLElement;
let root: Root;
let instance: InstanceRecord;

beforeEach(async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  host = document.createElement("div");
  root = createRoot(host);
  instance = await api.dmcCall("instance.create", { config: { ...mockInstances[0], id: crypto.randomUUID() } });
  for (const file of ["a.jar", "b.jar"]) {
    await api.dmcCall("mod.install", { instance_id: instance.id, file_name: file });
  }
  await act(() => root.render(<ResourcesTab instance={instance} />));
  await act(() => host.querySelector<HTMLInputElement>('[title="全选当前列表"] input')!.click());
});

afterEach(() => {
  act(() => root.unmount());
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

async function removeBoth() {
  await act(() => host.querySelector<HTMLButtonElement>(".batch-float .danger")!.click());
}

it.each([false, true])("uses the first snapshot and final removal revision (intervening edit %s)", async (intervened) => {
  const calls = vi.spyOn(api, "dmcCall");
  await removeBoth();
  const removals = await Promise.all(calls.mock.calls.flatMap(([command], i) =>
    command === "mod.remove" ? [calls.mock.results[i].value] : [])) as { pre_snapshot_id: string; mutation_rev: number }[];
  expect(removals).toHaveLength(2);
  if (intervened) {
    await api.dmcCall("instance.update", { instance_id: instance.id, name: "New name" });
  }
  const undo = host.querySelector<HTMLButtonElement>(".res-undo-btn")!;
  await act(() => undo.click());
  expect(calls).toHaveBeenCalledWith("snapshot.rollback", {
    instance_id: instance.id, snapshot_id: removals[0].pre_snapshot_id,
    expected_rev: removals[1].mutation_rev, skip_missing: false,
  });
  const mods = await api.dmcCall<InstalledMod[]>("mod.list", { instance_id: instance.id });
  if (intervened) {
    expect(host.querySelector('[role="alert"]')?.textContent).toMatch(/其他变更.*快照历史/);
    expect(mods).toHaveLength(0);
    expect(mockInstances.find((item) => item.id === instance.id)?.name).toBe("New name");
  } else {
    expect(host.querySelector('[role="alert"]')).toBeNull();
    expect(mods.map((item) => item.file_name)).toEqual(["a.jar", "b.jar"]);
  }
});

it("withholds Undo when an external write splits a bulk removal", async () => {
  const call = api.dmcCall;
  vi.spyOn(api, "dmcCall").mockImplementation(async <T,>(...args: Parameters<typeof call>) => {
    if (args[0] === "mod.remove" && args[1]?.file_name === "b.jar") {
      await call("instance.update", { instance_id: instance.id, name: "Concurrent edit" });
    }
    return call<T>(...args);
  });
  await removeBoth();
  expect(host.querySelector(".res-undo-btn")).toBeNull();
  expect(host.querySelector('[role="alert"]')?.textContent).toMatch(/其他变更.*快照历史/);
});
