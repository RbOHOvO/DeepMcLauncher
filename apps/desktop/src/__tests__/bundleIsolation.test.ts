// @vitest-environment node
//! 检查 Rollup 的静态依赖闭包和各工作区按需加载的入口。
import { expect, it } from "vitest";
import { build } from "vite";
import type { OutputChunk } from "rollup";

it("keeps browser fixtures and secondary workspaces outside the shell import graph", async () => {
  const result = await build({ configFile: "vite.config.ts", logLevel: "silent", build: { write: false } });
  if (!("output" in result)) throw new Error("Expected the desktop application bundle");
  const chunks = result.output.filter((asset): asset is OutputChunk => asset.type === "chunk");
  const byFile = new Map(chunks.map((chunk) => [chunk.fileName, chunk]));
  const entry = chunks.find((chunk) => chunk.isEntry);
  if (!entry) throw new Error("Missing desktop entry");
  function closure(root: OutputChunk) {
    const seen = new Set<OutputChunk>();
    function visit(chunk: OutputChunk) {
      if (seen.has(chunk)) return;
      seen.add(chunk);
      for (const filename of chunk.imports) visit(byFile.get(filename)!);
    }
    visit(root);
    return seen;
  }
  const eager = closure(entry);
  const modules = [...eager].flatMap((chunk) => Object.keys(chunk.modules));
  expect(modules.some((id) => id.endsWith("/App.tsx"))).toBe(true);
  const fixture = /\/src\/(?:[^/]+\/)*(?:mock|preview)[^/]*\.[cm]?[jt]sx?$/i;
  expect(modules.filter((id) => fixture.test(id))).toEqual([]);
  const panels = [
    "VersionsPage", "DownloadsPage", "SettingsPage", "AssistantWorkspace",
    "AccountPopover", "FirstRunWizard", "L3ApprovalModal", "CrashDiagnosisCard", "CloseGuardModal",
    "SettingsTab", "SavesTab", "ShotsTab", "SnapshotsTab", "LogsTab", "NotesTab", "ModsDepsPanel",
    "PackFiles", "PreflightPanel", "LoaderChangeCard", "ExportPackPanel",
    "ContentTab", "ImportPackTab", "ProjectDrawer",
    "AccountSection", "StorageSection", "JavaSection", "NetworkSection", "AiModelsSection", "PluginsSection",
    "ChatStream", "ToolsDrawer", "McpPluginsTab", "SkillsPluginsTab", "MemoryNotesTab", "PresetEditor",
  ];
  for (const panel of panels) {
    // Each panel must retain its own dynamic entry when a sibling is opened.
    const owner = chunks.find((chunk) => Object.keys(chunk.modules).some((id) => id.endsWith(`/${panel}.tsx`)));
    expect(owner?.isDynamicEntry, panel).toBe(true);
    expect(owner?.facadeModuleId, panel).toMatch(`/${panel}.tsx`);
    expect(eager.has(owner!), panel).toBe(false);
    const dependencies = [...closure(owner!)].flatMap((chunk) => Object.keys(chunk.modules));
    expect(dependencies.filter((id) => fixture.test(id)), panel).toEqual([]);
  }
}, 30_000);
