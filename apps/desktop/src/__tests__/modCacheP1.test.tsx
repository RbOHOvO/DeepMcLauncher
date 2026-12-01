//! Exercise physical mod identity and update-plan/icon behavior across IPC races.
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { mockInstances } from "@/api/mockData";
import type { InstanceRecord } from "@/api/types";
import { reloadModsFromDisk } from "@/pages/versions/modActions";
import type { InstalledMod, UpdatePlan } from "@/pages/versions/modFiles";
import { resolveMissingModIcons } from "@/pages/versions/modIcons";
import ResourcesTab from "@/pages/versions/ResourcesTab";
import { cacheGeneration, modListKey, modUpdatesKey, peekCached, setCached } from "@/state/dataCache";
import { button, deferred } from "./wave1bDom";

const { call } = vi.hoisted(() => ({ call: vi.fn() }));
vi.mock("@/api/dmc", async (original) => ({
  ...await original<typeof import("@/api/dmc")>(), dmcCall: call,
}));
vi.mock("@/state/store", () => {
  const actions = { navigate: vi.fn(), pushToast: vi.fn(), refreshAll: vi.fn() };
  return { useAppActions: () => actions };
});

let host: HTMLDivElement;
let root: Root;
let version: InstanceRecord;
const mod = (file_name: string): InstalledMod => ({
  file_name, rel_path: `mods/${file_name}`, enabled: !file_name.endsWith(".disabled"), size_bytes: 10,
  icon_url: "https://icons.example/test",
});
const enabled = mod("foo.jar");
const disabled = mod("foo.jar.disabled");
const plan = (fileName: string): UpdatePlan => ({
  updatable: [], up_to_date: [], unmatched_local: [], needs_manual_selection: [fileName],
});

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  call.mockReset().mockResolvedValue([]);
  host = document.createElement("div");
  root = createRoot(host);
  version = { ...mockInstances[0], id: crypto.randomUUID() };
});
afterEach(() => {
  act(() => root.unmount());
  vi.unstubAllGlobals();
});

it.each([enabled, disabled])("P1-11 selects and batch-deletes only $file_name", async (target) => {
  setCached(modListKey(version.id), [enabled, disabled]);
  call.mockImplementation(async (command: string) => command === "mod.remove" ? { mutation_rev: 1 } : []);
  await act(() => root.render(<ResourcesTab instance={version} />));
  const rows = [...host.querySelectorAll<HTMLInputElement>(".res-item input.res-check")];
  const index = target.enabled ? 0 : 1;
  await act(() => rows[index].click());
  expect(rows.map(({ checked }) => checked)).toEqual([target.enabled, !target.enabled]);
  expect(host.querySelector(".batch-msg")?.textContent).toBe("已选 1 项");
  await act(() => button(host.querySelector(".batch-float")!, "删除").click());
  expect(call.mock.calls.filter(([command]) => command === "mod.remove")).toEqual([
    ["mod.remove", { instance_id: version.id, file_name: target.file_name }],
  ]);
  expect(peekCached<InstalledMod[]>(modListKey(version.id))).toEqual(target.enabled ? [disabled] : [enabled]);
});

it.each(["mod.toggle", "mod.remove"])("P1-12 invalidates the optimistic plan and a pre-mutation lookup after %s fails", async (mutation) => {
  const listKey = modListKey(version.id);
  const planKey = modUpdatesKey(version.id);
  setCached(listKey, [enabled]);
  setCached(planKey, plan(enabled.file_name));
  const lookup = deferred<UpdatePlan>();
  call.mockImplementation(async (command: string) => {
    if (command === "mod.plan_updates") return lookup.promise;
    if (command === mutation) throw new Error("mutation failed");
    if (command === "mod.list") return [enabled];
    return [];
  });
  await act(() => root.render(<ResourcesTab instance={version} />));
  expect(host.textContent).toContain("需手动更新");
  await act(() => button(host, "检查更新").click());
  await act(() => host.querySelector<HTMLInputElement>(".res-item input.res-check")!.click());
  await act(() => button(host.querySelector(".batch-float")!, mutation === "mod.toggle" ? "禁用" : "删除").click());
  expect(host.textContent).toContain("mutation failed");
  expect(call).toHaveBeenCalledWith("mod.list", { instance_id: version.id });
  expect(peekCached(listKey)).toEqual([enabled]);
  expect(peekCached(planKey)).toBeUndefined();
  await act(() => lookup.resolve(plan(enabled.file_name)));
  expect(peekCached(planKey)).toBeUndefined();
  expect(host.textContent).not.toContain("需手动更新");
});

it("P1-12 ignores a lookup across a version revision change", async () => {
  setCached(modListKey(version.id), [enabled]);
  const lookup = deferred<UpdatePlan>();
  call.mockImplementation(async (command: string) => command === "mod.plan_updates" ? lookup.promise : []);
  await act(() => root.render(<ResourcesTab instance={version} />));
  await act(() => button(host, "检查更新").click());
  await act(() => root.render(<ResourcesTab instance={{ ...version, mutation_rev: version.mutation_rev + 1 }} />));
  await act(() => lookup.resolve(plan(enabled.file_name)));
  expect(peekCached(modUpdatesKey(version.id))).toBeUndefined();
});

it.each([true, false])("P1-13 retains authoritative deletion when icon lookup starts before reload: %s", async (iconsFirst) => {
  const key = modListKey(version.id);
  setCached(key, [{ ...enabled, icon_url: undefined }]);
  const reload = deferred<InstalledMod[]>();
  const icons = deferred<{ resolved_count: number; resolved: Record<string, { icon_url: string }> }>();
  call.mockImplementation(async (command: string) => command === "mod.list" ? reload.promise : icons.promise);
  const first = iconsFirst ? resolveMissingModIcons(version.id) : reloadModsFromDisk(version.id);
  const second = iconsFirst ? reloadModsFromDisk(version.id) : resolveMissingModIcons(version.id);
  const generation = cacheGeneration(key);
  icons.resolve({ resolved_count: 1, resolved: { "foo.jar": { icon_url: "https://icons.example/foo" } } });
  await (iconsFirst ? first : second);
  expect(cacheGeneration(key)).toBe(generation);
  reload.resolve([]);
  await (iconsFirst ? second : first);
  expect(peekCached(key)).toEqual([]);
});
