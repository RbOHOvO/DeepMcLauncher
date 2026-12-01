//! Measure row renders and search-index reads through the versions resource toolbar and cache.
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { mockInstances } from "@/api/mockData";
import ResourcesTab from "@/pages/versions/ResourcesTab";
import type { InstalledMod } from "@/pages/versions/modFiles";
import { invalidatePrefix, jarInspectKey, modListKey, setCached } from "@/state/dataCache";

vi.mock("@/state/store", () => {
  const actions = { pushToast: vi.fn(), refreshAll: vi.fn(), navigate: vi.fn() };
  return { useAppActions: () => actions };
});

const instance = mockInstances[0];
const modKey = modListKey(instance.id);
const inspectKey = jarInspectKey(instance.id);
let root: Root;
let host: HTMLElement;
const countSizeRead = vi.fn<(index: number) => void>();
const countIdRead = vi.fn();
const countVersionRead = vi.fn<(index: number) => void>();
function mod(index: number, icon = "original"): InstalledMod {
  return {
    enabled: true, file_name: `Mod-${index}.jar`, rel_path: `mods/Mod-${index}.jar`,
    icon_url: `${icon}.png`,
    // Only the row reads its size. The icon URL avoids a fallback icon's mod ID lookup.
    get size_bytes() { countSizeRead(index); return index + 1; },
    get version() { countVersionRead(index); return "1.0"; },
    get mod_id() { countIdRead(); return `library-${index}`; },
  };
}
const mods = Array.from({ length: 220 }, (_, i) => mod(i));
beforeEach(async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  host = document.createElement("div");
  root = createRoot(host);
  setCached(modKey, mods);
  setCached(inspectKey, { anomalies: [] });
  await act(() => root.render(<ResourcesTab instance={instance} />));
  expect(host.querySelectorAll(".res-row-wrap")).toHaveLength(mods.length);
  countSizeRead.mockClear();
  countIdRead.mockClear();
  countVersionRead.mockClear();
});
afterEach(() => {
  act(() => root.unmount());
  invalidatePrefix(modKey);
  invalidatePrefix(inspectKey);
  vi.unstubAllGlobals();
});

it("isolates single selections, expansions and resolved icons among 220 installed mods", () => {
  const checkbox = host.querySelector<HTMLInputElement>('[aria-label="选择 Mod-21"]')!;
  act(() => checkbox.click());
  expect(checkbox.checked).toBe(true);
  expect(countVersionRead).toHaveBeenCalledTimes(1);
  expect(countSizeRead.mock.calls).toEqual([[21]]);
  countSizeRead.mockClear();
  act(() => host.querySelectorAll<HTMLElement>(".res-main-hit")[42].click());
  expect(host.querySelector(".res-detail")?.textContent).toContain("Mod-42.jar");
  // The opened row renders the size in both its summary and its details.
  expect(countSizeRead.mock.calls).toEqual([[42], [42]]);
  countSizeRead.mockClear();
  act(() => setCached(modKey, mods.map((item, i) => i === 100 ? mod(i, "resolved") : item)));
  expect(host.querySelectorAll(".res-item img")[100].getAttribute("src")).toBe("resolved.png");
  expect(countSizeRead.mock.calls).toEqual([[100]]);
});

async function searchMods(query: string) {
  const search = host.querySelector<HTMLInputElement>('[aria-label="搜索模组"]')!;
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
  await act(async () => {
    setter.call(search, query);
    search.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

it("reuses the search index and skips all retained mod rows when filtering", async () => {
  for (const [query, count] of [["LIBRARY-21", 11], ["MOD-217", 1]] as const) {
    await searchMods(query);
    expect(host.querySelectorAll(".res-row-wrap")).toHaveLength(count);
  }
  expect(countIdRead).toHaveBeenCalledTimes(0);
  expect(countSizeRead).toHaveBeenCalledTimes(0);
});

it("keeps the shift-selection anchor on its file when search changes its row position", async () => {
  act(() => host.querySelector<HTMLInputElement>('[aria-label="选择 Mod-21"]')!.click());
  await searchMods("library-21");
  act(() => {
    const target = host.querySelector<HTMLInputElement>('[aria-label="选择 Mod-213"]')!;
    target.dispatchEvent(new MouseEvent("click", { bubbles: true, shiftKey: true }));
  });
  const selected = [...host.querySelectorAll(".res-row-wrap.is-picked .res-name")];
  expect(selected.map((item) => item.textContent)).toEqual(["Mod-21", "Mod-210", "Mod-211", "Mod-212", "Mod-213"]);
});
