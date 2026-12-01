/** 浏览器预览的市场检索、工作区文件、回收区与本地文件拖入状态操作。 */
import { textDigest } from "@/utils/textDigest";
import { safePreviewText } from "./mockRedaction";
import {
  createPreviewModFile,
  getPreviewProject,
  PREVIEW_UPDATED_AT as updated_at,
  previewCatalogProjects as projects,
  previewLoaderVersions as loaderVersions,
  previewReleases as releases,
  previewVersions as versions,
  searchZh,
} from "./mockCatalog";
import type {
  DmcError, ErrorCode, ImportLocalContentResult, InstanceRecord, LocalResourceKind,
} from "./types";

type Params = Record<string, unknown>;
type MakeError = (code: ErrorCode, message: string) => DmcError;

export interface PreviewStorageContext {
  now: () => number;
  error: MakeError;
  instanceById: (id: unknown) => InstanceRecord;
  mockInstances: InstanceRecord[];
  modsByInstance: Map<string, ReturnType<typeof createPreviewModFile>[]>;
  workspaces: Map<string, Map<string, string>>;
  trash: {
    id: string; blob_filename: string; sha256: string; original_instance_id: string;
    original_rel_path: string; size_bytes: number; has_remote_source: boolean; created_at: number;
  }[];
  saveSnapshot: (instance: InstanceRecord, kind: string) => unknown;
}

const maxBytes = 2 ** 31;
const maxAge = 14 * 86400;
let mockHasCurseForgeKey = true;
export const previewNotesPath = ".dmc/PROJECT.md";
const noteKey = (id: string) => `dmc.preview.inst_notes:${id}`;

export function writePreviewProjectNote(files: Map<string, string>, id: string, text: string | null) {
  localStorage.setItem(noteKey(id), text ?? "");
  if (text === null) files.delete(previewNotesPath);
  else files.set(previewNotesPath, text);
}

export function ensureWorkspace(workspaces: Map<string, Map<string, string>>, id: string): Map<string, string> {
  let files = workspaces.get(id);
  if (!files) {
    files = new Map(Object.entries(id === "01" ? {
      "config/工坊.txt": "Java 21\n",
      "resourcepacks/vanilla-preview.zip": "",
      "shaderpacks/clear-preview.zip": "",
    } : {}));
    const saved = localStorage.getItem(noteKey(id)) ?? (id === "01" ? "# 工坊记录\n\n首次启动前核对 Fabric API 和 Java 21。" : "");
    if (saved) files.set(previewNotesPath, saved);
    workspaces.set(id, files);
  }
  return files;
}

export async function handleWorkspaceCommand(
  command: string,
  instance: InstanceRecord,
  p: Params,
  workspaces: Map<string, Map<string, string>>,
  error: MakeError,
) {
  const path = String(p.rel_path ?? p.path ?? "").replace(/\/$/, "");
  const allowed = /^(config|defaultconfigs|mods|kubejs|datapacks|resourcepacks|shaderpacks|screenshots)(\/[^\\/:]+)*$/i;
  if ((!allowed.test(path) && !/^(?:options\.txt|\.dmc\/PROJECT\.md)$/i.test(path))
    || path.split("/").some((part) => part === "." || part === "..")) {
    throw error("SANDBOX_VIOLATION", "此路径位于版本工作区之外。");
  }
  const files = ensureWorkspace(workspaces, instance.id);
  const write = (text: string | null) => {
    if (path === previewNotesPath) {
      const safe = text === null ? null : safePreviewText(text);
      if (safe !== (files.get(path) ?? null)) {
        writePreviewProjectNote(files, instance.id, safe);
        ++instance.mutation_rev;
      }
    }
    else if (text === null) files.delete(path);
    else files.set(path, text);
    return null;
  };
  const startsAt = `${path}/`;
  const current = files.get(path);
  switch (command) {
    case "workspace.list": {
      const entries = new Map<string, boolean>();
      for (const file of files.keys()) {
        if (!file.startsWith(startsAt)) continue;
        const [name, subdir] = file.slice(startsAt.length).split("/");
        entries.set(startsAt + name, subdir !== undefined);
      }
      return [...entries].map(([rel_path, is_dir]) => ({ rel_path, is_dir }));
    }
    case "workspace.search": {
      const query = String(p.query ?? "");
      const match = (line: string) => p.case_insensitive
        ? line.toLowerCase().includes(query.toLowerCase()) : line.includes(query);
      return [...files].filter(([name]) => name === path || name.startsWith(startsAt))
        .flatMap(([rel_path, text]) => (rel_path === previewNotesPath ? safePreviewText(text) : text).split("\n").flatMap((line, index) =>
          match(line) ? [{ rel_path, line_number: index + 1, text: line }] : [])).slice(0, Number(p.max_hits ?? 200));
    }
    case "workspace.read": {
      if (current === undefined) throw error("NOT_FOUND", "文件不存在。");
      const start = Number(p.offset_line ?? 0);
      const visible = path === previewNotesPath ? safePreviewText(current) : current;
      return visible.split("\n").slice(start, start + Number(p.limit_lines ?? 200)).join("\n").slice(0, Number(p.max_bytes ?? 32_768));
    }
    case "workspace.write": {
      const expected = p.expected_sha256;
      const absent = p.expected_absent === true;
      if (expected != null && (absent || typeof expected !== "string" || !/^[a-f0-9]{64}$/i.test(expected))) {
        throw error("INVALID_PARAMS", "文件写入条件无效。");
      }
      const matches = typeof expected !== "string"
        || (current !== undefined && await textDigest(current) === expected.toLowerCase());
      if (!matches || (absent && current !== undefined) || current !== files.get(path)) {
        throw error("CONFLICT", "文件已在外部更改。");
      }
      return write(String(p.text ?? ""));
    }
    case "workspace.delete":
      if (current === undefined) throw error("NOT_FOUND", "文件不存在。");
      return write(null);
    case "workspace.edit": {
      const old = String(p.old ?? "");
      if (!old || current?.split(old).length !== 2) throw error("CONFLICT", "需要恰好一处匹配文本。");
      return write(current.replace(old, () => String(p.new ?? "")));
    }
    default: throw error("NOT_FOUND", "未知工作区命令。");
  }
}

export function importLocalIntoPreview(
  ctx: PreviewStorageContext,
  instanceId: string,
  kind: LocalResourceKind,
  paths: string[],
  checkWritable: (id: string) => void,
): ImportLocalContentResult {
  const instance = ctx.instanceById(instanceId);
  checkWritable(instance.id);
  const imported: string[] = [];
  const replaced: string[] = [];
  const skipped: string[] = [];

  if (kind === "mods") {
    const list = [...(ctx.modsByInstance.get(instance.id) ?? [])];
    for (const raw of paths) {
      const fileName = raw.trim().split(/[\\/]/).pop() ?? "";
      if (!/\.jar$/i.test(fileName)) { skipped.push(fileName || raw); continue; }
      const base = fileName.replace(/\.disabled$/i, "");
      const idx = list.findIndex((item) => item.file_name.replace(/\.disabled$/i, "") === base);
      const entry = createPreviewModFile(fileName, ctx.now(), true);
      if (idx >= 0) { list.splice(idx, 1, entry); replaced.push(fileName); }
      else { list.push(entry); imported.push(fileName); }
    }
    if (imported.length || replaced.length) {
      ctx.saveSnapshot(instance, "content.import_local");
      ctx.modsByInstance.set(instance.id, list);
      instance.mutation_rev += 1;
    }
  } else {
    const dir = kind === "resource_packs" ? "resourcepacks" : "shaderpacks";
    const files = ensureWorkspace(ctx.workspaces, instance.id);
    for (const raw of paths) {
      const fileName = raw.trim().split(/[\\/]/).pop() ?? "";
      if (!/\.zip$/i.test(fileName)) { skipped.push(fileName || raw); continue; }
      const rel = `${dir}/${fileName}`;
      if (files.has(rel)) replaced.push(fileName);
      else imported.push(fileName);
      files.set(rel, "");
    }
    if (imported.length || replaced.length) {
      ctx.saveSnapshot(instance, "content.import_local");
      instance.mutation_rev += 1;
    }
  }
  return { imported, replaced, skipped, mutation_rev: instance.mutation_rev };
}

export async function handleCatalogAndTrash(
  command: string,
  p: Params,
  ctx: PreviewStorageContext,
  actions: {
    writable: (id: string) => void;
    progress: (label: string, files: number, instanceId?: string) => Promise<{ downloaded_files: number; downloaded_bytes: number }>;
  },
): Promise<{ handled: true; value: unknown } | { handled: false }> {
  switch (command) {
    case "content.curseforge_key_status": return { handled: true, value: { has_api_key: mockHasCurseForgeKey } };
    case "content.set_curseforge_api_key":
      mockHasCurseForgeKey = Boolean(typeof p.api_key === "string" && p.api_key.trim());
      return { handled: true, value: { has_api_key: mockHasCurseForgeKey } };
    case "content.search_zh": return { handled: true, value: searchZh(p) };
    case "content.search": {
      const query = String(p.query ?? "").trim().toLowerCase();
      const category = typeof p.category === "string" && p.category.trim() ? p.category.trim() : undefined;
      const source = typeof p.source === "string" && p.source.trim() ? p.source.trim().toLowerCase() : "all";
      const sort = typeof p.sort === "string" ? p.sort : "default";
      const offset = Math.max(0, Number(p.offset ?? 0));
      const limit = Math.max(1, Number(p.limit ?? 20));
      if (source === "curseforge" && !mockHasCurseForgeKey) {
        return { handled: true, value: {
          hits: [], local_hits: searchZh(p), offline: false, total_hits: 0, reachable_total: 0, offset, limit,
          curseforge_configured: false, curseforge_notice: "未配置 CurseForge API Key。",
        } };
      }
      const hideLibrary = p.project_type === "mod" && !query && !category && (sort === "default" || sort === "relevance");
      const filtered = projects.filter((item) => (!p.project_type || item.project_type === p.project_type)
        && (source === "all" ? (mockHasCurseForgeKey || item.source === "modrinth") : item.source === source)
        && (!category || item.display_categories.includes(category))
        && (!hideLibrary || !item.display_categories.includes("library"))
        && (!query || `${item.title} ${item.slug} ${item.keywords}`.toLowerCase().includes(query)));
      if (sort === "downloads") filtered.sort((a, b) => b.downloads - a.downloads);
      else if (sort === "updated" || sort === "newest") filtered.sort((a, b) => b.date_modified.localeCompare(a.date_modified));
      else filtered.sort((a, b) => b.follows - a.follows);
      // 单源使用平台原生分页。双源聚合只在前 2,000 个结果内归并翻页。
      const reachable = source === "all" && mockHasCurseForgeKey ? Math.min(2_000, filtered.length) : filtered.length;
      return { handled: true, value: {
        hits: filtered.slice(offset, Math.min(offset + limit, reachable)),
        local_hits: !p.project_type || p.project_type === "mod" || p.project_type === "datapack" ? searchZh(p) : [],
        offline: false,
        total_hits: filtered.length,
        reachable_total: reachable,
        offset, limit,
        curseforge_configured: mockHasCurseForgeKey,
      } };
    }
    case "content.get_project": {
      const item = getPreviewProject(p.id_or_slug ?? p.project_id ?? p.slug, ctx.error);
      return { handled: true, value: { ...item, id: item.project_id, display_title: item.title, title: item.title } };
    }
    case "content.list_versions": {
      const item = getPreviewProject(p.id_or_slug ?? p.project_id ?? p.slug, ctx.error);
      const loaders = item.project_type === "mod" ? ["fabric", "neoforge", "forge", "quilt"] : ["minecraft"];
      if (Array.isArray(p.loaders) && p.loaders.length && !loaders.some((loader) => (p.loaders as unknown[]).includes(loader))) {
        return { handled: true, value: [] };
      }
      const game_versions = releases.filter((id) => !Array.isArray(p.game_versions) || !p.game_versions.length || p.game_versions.includes(id));
      return { handled: true, value: game_versions.length ? [{ id: `${item.slug}-preview-v1`, project_id: item.project_id,
        version_number: "1.0.0-preview", date_published: updated_at, loaders, game_versions, files: [],
        source: item.source, third_party_download_allowed: true, website_url: item.website_url }] : [] };
    }
    case "content.import_local": {
      const paths = Array.isArray(p.paths) ? p.paths.map(String) : [];
      const kind = (p.kind === "resource_packs" || p.kind === "shader_packs" ? p.kind : "mods") as LocalResourceKind;
      return { handled: true, value: importLocalIntoPreview(ctx, String(p.instance_id ?? ""), kind, paths, actions.writable) };
    }
    case "content.install": {
      if (p.content_kind === "modpack") {
        const id = `mc_${crypto.randomUUID()}`;
        const name = String(p.name ?? "预览整合包");
        await actions.progress("content.install", 10);
        const seed = structuredClone(ctx.mockInstances[0]);
        ctx.mockInstances.push({ ...seed, id, name, mutation_rev: 0, starred: false, created_at: new Date().toISOString() });
        return { handled: true, value: { instance_id: id, name, format: p.source === "curseforge" ? "curseforge" : "modrinth",
          mc_version: "1.21.4", loader: "fabric", loader_version: "0.16.14",
          extracted_files: 6, downloaded_pack_files: 8, downloaded_core_files: 12, skipped_curseforge_files: 0 } };
      }
      const target = ctx.instanceById(p.instance_id ?? p.id);
      return { handled: true, value: { mutation_rev: ++target.mutation_rev, pre_snapshot_id: null, changed_paths: [] } };
    }
    case "mc.list_versions": return { handled: true, value: { latest: { release: "26.1", snapshot: "25w09a" },
      versions: versions.filter((item) => p.include_snapshots || item.type === "release") } };
    case "mc.list_loader_versions": {
      const set = loaderVersions[p.loader as keyof typeof loaderVersions] ?? [String(p.mc_version)];
      return { handled: true, value: set.map((version) => ({ version, mc_version: p.mc_version, stable: true, released_at: updated_at })) };
    }
    case "trash.list": return { handled: true, value: { entries: ctx.trash,
      total_bytes: ctx.trash.reduce((sum, item) => sum + item.size_bytes, 0), max_bytes: maxBytes, max_age_secs: maxAge } };
    case "trash.evict": {
      const before = ctx.trash.reduce((sum, item) => sum + item.size_bytes, 0);
      let evicted_entries = 0;
      let remaining_bytes = before;
      for (const row of [...ctx.trash].sort((a, b) => a.created_at - b.created_at)) {
        if (!row.has_remote_source || (remaining_bytes <= Number(p.max_bytes ?? maxBytes) && ctx.now() - row.created_at <= Number(p.max_age_secs ?? maxAge))) continue;
        ctx.trash.splice(ctx.trash.indexOf(row), 1);
        remaining_bytes -= row.size_bytes;
        evicted_entries++;
      }
      return { handled: true, value: { evicted_entries, evicted_bytes: before - remaining_bytes, remaining_bytes } };
    }
    default: return { handled: false };
  }
}
