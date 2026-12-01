//! Count manifest row renders while selecting a version and receiving unrelated desktop events.
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";
import * as api from "@/api/dmc";
import { mockInstances } from "@/api/mockData";
import ContentTab from "@/pages/downloads/ContentTab";
import { ProjectIcon } from "@/pages/downloads/DownloadParts";
import CoreTab from "@/pages/downloads/CoreTab";
import { BlockTile } from "@/pages/downloads/Tiles";
import { AppProvider, useAppActions } from "@/state/store";
import { cmdKey, setCached } from "@/state/dataCache";
import type { AppActions } from "@/state/types";

vi.mock("@/pages/downloads/ProjectDrawer", () => ({ default: () => null }));
vi.mock("@/pages/downloads/DownloadParts", async (original) => ({
  ...await original<typeof import("@/pages/downloads/DownloadParts")>(), ProjectIcon: vi.fn(() => null),
}));
vi.mock("@/pages/downloads/useInstallJavaMatch", () => ({ useInstallJavaMatch: () => ({}) }));
vi.mock("@/pages/downloads/Tiles", async (original) => ({
  ...await original<typeof import("@/pages/downloads/Tiles")>(),
  BlockTile: vi.fn(() => null),
}));

it("renders only the two manifest rows whose selection changed", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const host = document.createElement("div");
  const root = createRoot(host);
  const releases = Array.from({ length: 220 }, (_, i) => ({
    id: `1.20.${i}`, type: "release", releaseTime: "2025-07-12",
  }));
  setCached(cmdKey("mc.list_versions", { include_snapshots: true }), {
    latest: { release: releases[0].id, snapshot: "" }, versions: releases,
  });
  vi.spyOn(api, "subscribeDmcEvents").mockReturnValue(new Promise(() => {}));
  vi.spyOn(api, "dmcCall").mockResolvedValue([]);
  let actions!: AppActions;
  function Controls() {
    actions = useAppActions();
    return null;
  }
  const manifestRowsRendered = () => vi.mocked(BlockTile).mock.calls.filter(([props]) => props.size === 28).length;
  try {
    await act(async () => root.render(<AppProvider><Controls /><CoreTab /></AppProvider>));
    const rows = host.querySelectorAll<HTMLButtonElement>(".core-row");
    expect(rows).toHaveLength(220);
    vi.mocked(BlockTile).mockClear();
    await act(async () => actions.pushToast({ tone: "info", message: "已完成" }));
    const emit = vi.mocked(api.subscribeDmcEvents).mock.calls[0][0];
    act(() => emit({ topic: "mc.launch_stage", payload: {
      instance_id: "other", stage: "auth", progress: 12, label_zh: "账号",
    } }));
    act(() => emit({ topic: "task.progress_batch", payload: { dropped_frames: 0, tasks: [{
      label: "file.fetch", task_id: "other-task", completed_bytes: 10, total_bytes: 100, speed_bytes_per_sec: 0,
      completed_files: 0, total_files: 1, status: "running",
    }] } }));
    expect(manifestRowsRendered()).toBe(0);
    await act(async () => rows[3].click());
    expect(rows[3].getAttribute("aria-pressed")).toBe("true");
    expect(manifestRowsRendered()).toBe(2);
  } finally {
    act(() => root.unmount());
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  }
});

it("keeps all market rows when target metadata changes and updates just the selected pair", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const host = document.createElement("div");
  const root = createRoot(host);
  const hits = Array.from({ length: 20 }, (_, i) => ({
    project_id: `hit-${i}`, title: `Project ${i}`, versions: [], downloads: i,
  }));
  setCached(cmdKey("content.search", {
    project_type: "mod", query: "", extra_categories: [], sort: "default", offset: 0, limit: 20,
  }), { hits, total_hits: hits.length, offset: 0 });
  vi.spyOn(api, "subscribeDmcEvents").mockReturnValue(new Promise(() => {}));
  vi.spyOn(api, "dmcCall").mockResolvedValue([]);
  const target = mockInstances[0];
  const renderTarget = (revision: number) => root.render(<AppProvider>
    <ContentTab category="mod" target={{ ...target, mutation_rev: revision }} />
  </AppProvider>);
  try {
    await act(async () => renderTarget(1));
    const rows = host.querySelectorAll<HTMLButtonElement>("button.resource-row");
    expect(rows).toHaveLength(20);
    vi.mocked(ProjectIcon).mockClear();
    await act(async () => renderTarget(2));
    expect(ProjectIcon).toHaveBeenCalledTimes(0);
    await act(async () => rows[4].click());
    expect(vi.mocked(ProjectIcon).mock.calls.map(([props]) => props.title)).toEqual(["Project 0", "Project 4"]);
  } finally {
    act(() => root.unmount());
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  }
});
