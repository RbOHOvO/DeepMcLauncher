//! Reproduce note conflicts, empty saves, loader terminal paths, draft switches and live log overlap.
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { mockCall } from "@/api/mock";
import { mockInstances } from "@/api/mockData";
import type { InstanceRecord } from "@/api/types";
import LoaderChangeCard from "@/pages/versions/LoaderChangeCard";
import NotesTab from "@/pages/versions/NotesTab";
import { RunLogOutput } from "@/pages/versions/RunLogOutput";
import SavesTab from "@/pages/versions/SavesTab";
import SettingsTab from "@/pages/versions/SettingsTab";
import { getCached, setCached, snapshotListKey } from "@/state/dataCache";
import { appendLogLines, EMPTY_LOG, mergeLogHistory, selectLogView, type LogWindow } from "@/state/logWindow";
import { initialState } from "@/state/reducer";
import { button, deferred, editField } from "./wave1bDom";

const { call, refreshAll, pushToast, cancel } = vi.hoisted(() => ({
  call: vi.fn(), refreshAll: vi.fn(), pushToast: vi.fn(), cancel: vi.fn(),
}));
vi.mock("@/api/dmc", async (original) => ({
  ...await original<typeof import("@/api/dmc")>(), dmcCall: call, cancelDmcCall: cancel,
}));
let liveBuffer: { lines: LogWindow } | undefined;
vi.mock("@/state/store", () => ({
  useAppActions: () => ({ refreshAll, pushToast }),
  useAppSelector: (selector: (state: typeof initialState) => unknown) => selector(initialState),
  useIsInstanceInstalling: () => false,
  useInstallingTaskInstanceIds: () => new Set(),
  useRunLogBuffer: () => liveBuffer,
}));
vi.mock("@/components/VirtualLogPane", () => ({
  VirtualLogPane: ({ view }: { view: ReturnType<typeof selectLogView> }) =>
    <output>{view.rows(0, view.length).map(({ text }) => text).join("\n")}</output>,
}));

let host: HTMLDivElement;
let root: Root;
let version: InstanceRecord;
function versionFixture(id = crypto.randomUUID()): InstanceRecord {
  const seed = mockInstances[0];
  return {
    ...seed, id, game: { ...seed.game, loader: "fabric", loader_version: "old" },
    runtime: { ...seed.runtime, extra_jvm_args: [] },
  };
}

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  call.mockReset().mockResolvedValue([]);
  refreshAll.mockReset().mockResolvedValue(undefined);
  pushToast.mockReset();
  cancel.mockReset().mockResolvedValue(true);
  host = document.createElement("div");
  document.body.appendChild(host);
  root = createRoot(host);
  version = versionFixture();
  liveBuffer = undefined;
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
  localStorage.clear();
  vi.unstubAllGlobals();
});

it.each([null, "已有正文\r\n"])("P1-10 sends an atomic workspace write based on %j and retains a conflicting draft", async (original) => {
  const conflict = { code: "CLONE_BASE_CONFLICT", message: "conflict", retryable: false };
  call.mockImplementation(async (cmd: string) => {
    if (cmd === "workspace.write") throw conflict;
    if (cmd === "workspace.list") return [];
    if (call.mock.calls.filter(([cmd]) => cmd === "workspace.read").length > 1) return "外部修改";
    if (original === null) throw { code: "NOT_FOUND", message: "missing", retryable: false };
    return original;
  });
  await act(() => root.render(<NotesTab instance={version} />));
  const editor = host.querySelector("textarea")!;
  editField(editor, "本地草稿");
  await act(async () => {
    button(host, "保存笔记").click();
    // The SHA-256 operation completes on Web Crypto's worker outside the React act queue.
    await vi.waitFor(() => expect(call).toHaveBeenCalledWith("workspace.write", expect.anything()));
  });
  expect(call.mock.calls.map(([cmd]) => cmd).filter((cmd) => cmd !== "workspace.list"))
    .toEqual(["workspace.read", "workspace.write", "workspace.read"]);
  expect(call).toHaveBeenCalledWith("workspace.write", {
    instance_id: version.id, rel_path: ".dmc/PROJECT.md", text: "本地草稿",
    ...(original === null ? { expected_absent: true } : {
      expected_sha256: "cfb4ad5c5b697aeee3c470a4e26d57a397f34dc52ddcd7f8b8fa62ce9cd38daa",
    }),
  });
  expect(editor.value).toBe("本地草稿");
  expect(host.textContent).toContain("文件已在外部更改，草稿已保留");
});

it("P1-10 preview supports both preconditions and rejects a stale write", async () => {
  const target = { instance_id: "01", rel_path: "config/wave1b-notes.txt" };
  await mockCall("workspace.write", { ...target, text: "first", expected_absent: true });
  await expect(mockCall("workspace.write", { ...target, text: "overwritten", expected_absent: true }))
    .rejects.toMatchObject({ code: "CONFLICT" });
  await mockCall("workspace.write", {
    ...target, text: "second", expected_sha256: "a7937b64b8caa58f03721bb6bacf5c78cb235febe0e70b1b84cd99541461a08e",
  });
  await expect(mockCall("workspace.write", { ...target, text: "overwritten", expected_sha256: "0".repeat(64) }))
    .rejects.toMatchObject({ code: "CONFLICT" });
  await expect(mockCall("workspace.read", target)).resolves.toBe("second");
});

it.each([0, 1])("P1-14 restores the only deleted world from entry point %s", async (index) => {
  localStorage.setItem(`deepminecraft.backups.v1.${version.id}`, JSON.stringify([{ world: "Lost world", file: "backup.zip" }]));
  await act(() => root.render(<SavesTab instance={version} />));
  const restores = [...host.querySelectorAll("button")].filter((item) => item.textContent === "还原备份");
  expect(restores).toHaveLength(2);
  await act(() => restores[index].click());
  expect(host.querySelector<HTMLInputElement>("#world-target")?.value).toBe("Lost world");
  expect(host.querySelector<HTMLInputElement>("#world-backup")?.value).toBe("backup.zip");
  await act(() => button(host, "还原世界").click());
  expect(call).toHaveBeenCalledWith("saves.restore", {
    instance_id: version.id, target_save_name: "Lost world", backup_zip_path: "backup.zip",
  });
});

it.each([
  ["CANCELLED", true, "已保留原配置"],
  ["CANCELLED", false, "回滚未完成"],
  ["INSTALL_FAILED", false, "回滚未完成"],
  ["INSTALL_FAILED", undefined, "加载失败"],
] as const)("P1-15 refreshes on %s (rolled_back %s)", async (code, rolled_back, message) => {
  const result = deferred<void>();
  call.mockImplementation(async (cmd: string) => {
    if (cmd !== "mc.change_loader") return [];
    await result.promise;
    throw { code, message: "加载失败", rolled_back, retryable: false };
  });
  const onClose = vi.fn();
  setCached(snapshotListKey(version.id), ["old"]);
  await act(() => root.render(<LoaderChangeCard instance={version} onClose={onClose} onChanged={vi.fn()} />));
  await act(() => button(host, "仅原版").click());
  await act(() => button(host, "应用并补齐依赖").click());
  if (code === "CANCELLED") {
    await act(() => button(host, "取消变更").click());
    expect(cancel).toHaveBeenCalledWith(call.mock.calls.find(([cmd]) => cmd === "mc.change_loader")![3]);
  }
  await act(() => result.resolve());
  const toast = pushToast.mock.lastCall?.[0].message;
  expect(toast).toContain(message);
  if (rolled_back !== true) expect(toast).not.toContain("已保留原配置");
  expect(refreshAll).toHaveBeenCalledOnce();
  expect(getCached(snapshotListKey(version.id))).toBeUndefined();
  expect(onClose).not.toHaveBeenCalled();
});

it("P1-15/16 carries per-version drafts through a loader success, rebases sibling settings and supports discard", async () => {
  const other = versionFixture();
  const updated = {
    ...version, mutation_rev: version.mutation_rev + 1,
    name: "Saved name", game: { ...version.game, loader: "vanilla", loader_version: "" },
    runtime: { ...version.runtime, window_width: 1777 },
  };
  call.mockImplementation(async (cmd: string) => {
    if (cmd === "mc.change_loader") return { instance: updated, downloaded_files: 0 };
    if (cmd === "instance.update") {
      return { ...updated, name: "Draft for A", mutation_rev: updated.mutation_rev + 1 };
    }
    return [];
  });
  const render = (record: InstanceRecord) =>
    act(() => root.render(<SettingsTab key={record.id} instance={record} />));
  const title = () => host.querySelector<HTMLInputElement>('.v-params-col input[required]')!;
  await render(version);
  editField(title(), "Draft for A");
  await act(() => host.querySelector<HTMLButtonElement>('[aria-label="应用内存优化"]')!.click());
  await render(other);
  expect(title().value).toBe(other.name);
  editField(title(), "Draft for B");
  await render(version);
  expect(title().value).toBe("Draft for A");
  setCached(snapshotListKey(version.id), ["old"]);
  await act(() => button(host, "更改加载器").click());
  await act(() => vi.dynamicImportSettled());
  await act(() => button(host, "仅原版").click());
  await act(() => button(host, "应用并补齐依赖").click());
  expect(title().value).toBe("Draft for A");
  expect(button(host, "补装加载器")).toBeTruthy();
  expect(getCached(snapshotListKey(version.id))).toBeUndefined();
  expect(refreshAll).toHaveBeenCalledOnce();
  await act(() => button(host, "保存设置").click());
  expect(call).toHaveBeenCalledWith("instance.update", {
    instance_id: version.id, mutation_rev: updated.mutation_rev, name: "Draft for A",
    runtime: expect.objectContaining({
      window_width: 1777, extra_jvm_args: expect.arrayContaining(["-XX:+UseG1GC"]),
    }),
  }, undefined);
  await render(other);
  expect(title().value).toBe("Draft for B");
  await act(() => button(host, "舍弃修改").click());
  expect(title().value).toBe(other.name);
  expect(button(host, "保存设置").disabled).toBe(true);
});

it("P1-17 keeps startup errors on the first live frame and deduplicates disk/live overlap", async () => {
  const lines = ["ERROR startup", ...Array.from({ length: 398 }, (_, i) => `INFO startup ${i}`), "WARN overlap"];
  const history = { data: { lines }, loading: false, fetching: false, error: "" };
  liveBuffer = { lines: appendLogLines(EMPTY_LOG, ["WARN overlap", "INFO new"]) };
  await act(() => root.render(<RunLogOutput active runId="startup" live level="ALL" history={history} busy="">{null}</RunLogOutput>));
  expect(host.textContent).toContain("显示 401 / 共 401 行日志");
  const output = host.querySelector("output")!.textContent!;
  expect(output).toContain("ERROR startup");
  expect(output).toContain("INFO new");
  expect(output.match(/WARN overlap/g)).toHaveLength(1);
  const then = appendLogLines(EMPTY_LOG, lines);
  expect(mergeLogHistory(then, appendLogLines(EMPTY_LOG, [lines[150]]))).toBe(then);
});
