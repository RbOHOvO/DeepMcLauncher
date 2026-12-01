//! 浏览器预览的版本生命周期、模组、快照、存档与崩溃分析内存操作。
import { cloneInstances, mockInstances, previewError, previewInstance } from "./mockTargets";
import { createPreviewModFile, mockDictionary } from "./mockCatalog";
import {
  buildPreviewSave, previewExternalMcVersions, previewInspectMods, previewMissingDepsPlan,
} from "./mockExtras";
import {
  ensureWorkspace, handleCatalogAndTrash,
  handleWorkspaceCommand,
  importLocalIntoPreview, previewNotesPath, writePreviewProjectNote,
  type PreviewStorageContext,
} from "./mockWorkspace";
import type {
  CrashFinding, ImportLocalContentResult, InstanceRecord, LoaderKind, LocalResourceKind,
} from "./types";

export { mockDictionary, mockInstances, previewError, previewInstance };

type Params = Record<string, unknown>;
const now = () => Math.floor(Date.now() / 1000);
const modFile = (file_name: string, enabled = true) => createPreviewModFile(file_name, now(), enabled);

export function javaMajor(version: unknown) {
  const [major, minor, patch] = String(version).split(".").map(Number);
  if (major >= 26) return 25;
  if (major === 1 && (minor > 20 || (minor === 20 && patch >= 5))) return 21;
  if (major === 1 && minor >= 18) return 17;
  return major === 1 && minor === 17 ? 16 : 8;
}

const verifiedOnce = new Set<string>();
const modsByInstance = new Map([
  ["01", [modFile("create.jar"), modFile("sodium.jar")]],
  ["03", [modFile("create.jar")]],
  ["04", [modFile("preview-local.jar")]],
]);

export function previewModInspection(instanceId: string) {
  return previewInspectMods(modsByInstance.get(instanceId) ?? []);
}

const workspaces = new Map<string, Map<string, string>>();
export function previewProjectNote(id: string) {
  return ensureWorkspace(workspaces, id).get(previewNotesPath) ?? null;
}
export function setPreviewProjectNote(id: string, content: string | null) {
  writePreviewProjectNote(ensureWorkspace(workspaces, id), id, content);
}
const saves = new Map<string, string[]>([["01", ["工厂与原野", "零件试验场"]], ["02", ["光影探索"]]]);
const backups = new Set<string>();
const snapshots = new Map<string, ReturnType<typeof captureSnapshot>[]>();
const trash = [{
  id: "trash-preview-local", blob_filename: "preview-local.jar", sha256: "0".repeat(64), original_instance_id: "01",
  original_rel_path: "mods/旧工坊.jar", size_bytes: 12 * 2 ** 20, has_remote_source: false, created_at: now() - 21 * 86400,
}, {
  id: "trash-preview-remote", blob_filename: "preview-remote.jar", sha256: "1".repeat(64), original_instance_id: "01",
  original_rel_path: "mods/旧兼容包.jar", size_bytes: 8 * 2 ** 20, has_remote_source: true, created_at: now() - 21 * 86400,
}];
export const trashBytes = () => trash.reduce((sum, item) => sum + item.size_bytes, 0);

function captureSnapshot(instance: InstanceRecord, op_kind: string) {
  const mods = structuredClone(modsByInstance.get(instance.id) ?? []);
  return {
    config: structuredClone(instance), mods, projectNote: previewProjectNote(instance.id),
    summary: { snapshot_id: `snap_${crypto.randomUUID()}`, created_at: now(),
      base_rev: instance.mutation_rev, op_kind, mods_count: mods.length, config_files_count: 1 },
  };
}

export function saveSnapshot(instance: InstanceRecord, kind: string) {
  const entry = captureSnapshot(instance, kind);
  snapshots.set(instance.id, [entry, ...(snapshots.get(instance.id) ?? [])]);
  return entry.summary;
}

const storageCtx: PreviewStorageContext = {
  now, error: previewError, instanceById: previewInstance, mockInstances,
  modsByInstance, workspaces, trash, saveSnapshot,
};

export function importPreviewLocalFiles(
  instanceId: string,
  kind: LocalResourceKind,
  paths: string[],
  checkWritable: (id: string) => void,
): ImportLocalContentResult {
  return importLocalIntoPreview(storageCtx, instanceId, kind, paths, checkWritable);
}

export async function importPreviewModpackArchive(
  path: string,
  customName: string | undefined,
  progress: (label: string, files: number) => Promise<unknown>,
) {
  const fileName = path.trim().split(/[\\/]/).pop() ?? "preview-pack.mrpack";
  const isMrpack = /\.mrpack$/i.test(fileName);
  const name = customName?.trim() || fileName.replace(/\.(mrpack|zip)$/i, "") || "预览整合包";
  await progress("instance.import", isMrpack ? 12 : 6);
  const id = `mc_${crypto.randomUUID()}`;
  const seed = structuredClone(mockInstances[0]);
  mockInstances.push({
    ...seed, id, name, mutation_rev: 0, starred: false, created_at: new Date().toISOString(),
    stats: { play_time_sec: 0 }, game: { mc_version: "1.21.8", loader: "fabric", loader_version: "0.16.14" },
  });
  modsByInstance.set(id, [modFile("fabric-api.jar"), modFile("sodium.jar")]);
  return {
    instance_id: id, name, format: isMrpack ? "modrinth" : "curseforge",
    mc_version: "1.21.8", loader: "fabric", loader_version: "0.16.14",
    extracted_files: 12, downloaded_pack_files: isMrpack ? 18 : 0, downloaded_core_files: 24,
    skipped_curseforge_files: 0, required_java_major: 21,
  };
}

interface PreviewActions {
  approve: (command: string, target: string, risk: string) => Promise<void>;
  writable: (id: string) => void;
  progress: (label: string, files: number, instanceId?: string) => Promise<{ downloaded_files: number; downloaded_bytes: number }>;
}

export async function previewCoreCall(command: string, p: Params, actions: PreviewActions): Promise<unknown> {
  const delegated = await handleCatalogAndTrash(command, p, storageCtx, actions);
  if (delegated.handled) return delegated.value;

  switch (command) {
    case "instance.scan_external_mc": {
      const mc_dir = String(p.mc_dir ?? "").trim();
      const scanned = previewExternalMcVersions(mc_dir);
      await actions.approve(command, scanned.mc_dir, "扫描外部 .minecraft 目录中的可迁移版本列表。");
      return scanned;
    }
    case "instance.import_external_mc": {
      const mc_dir = String(p.mc_dir ?? "").trim();
      const scanned = previewExternalMcVersions(mc_dir);
      const found = scanned.versions.find((v) => v.version_id === String(p.version_id ?? "").trim());
      if (!found) throw previewError("NOT_FOUND", "外部目录中未找到指定版本。");
      const name = String(p.name ?? "").trim() || found.version_id;
      await actions.approve(command, `${scanned.mc_dir} [${found.version_id}]`, `从外部 .minecraft 目录迁移指定版本并创建独立版本，不会改动源目录文件。`);
      const id = `mc_${crypto.randomUUID()}`;
      const installCore = p.install_core !== false;
      await actions.progress("instance.import_external_mc", installCore ? 16 : 8, id);
      const seed = structuredClone(mockInstances[0]);
      mockInstances.push({
        ...seed, id, name, mutation_rev: 0, starred: false, created_at: new Date().toISOString(),
        stats: { play_time_sec: 0 },
        game: { mc_version: found.mc_version, loader: found.loader, loader_version: found.loader_version },
      });
      modsByInstance.set(id, found.mods_count > 0 ? [modFile("fabric-api.jar"), modFile("sodium.jar")] : []);
      if (p.include_saves !== false && found.saves_count > 0) saves.set(id, ["迁移主世界"]);
      return {
        instance_id: id, name, mc_version: found.mc_version, loader: found.loader, loader_version: found.loader_version,
        copied_files: found.mods_count + (p.include_saves !== false ? found.saves_count * 6 : 0) + 4,
        downloaded_core_files: installCore ? 18 : 0,
      };
    }
    case "instance.create": {
      const seed = structuredClone(mockInstances[0]);
      const candidate = typeof p.config === "object" && p.config !== null ? p.config as Partial<InstanceRecord> : p;
      const id = String(candidate.id ?? "").trim();
      if (!id || mockInstances.some((item) => item.id === id)) throw previewError("CONFLICT", "版本 ID 为空或已存在。");
      const created: InstanceRecord = { ...seed, id, name: String(candidate.name ?? ""), mutation_rev: 0,
        starred: candidate.starred === true, created_at: new Date().toISOString(), stats: { play_time_sec: 0 },
        game: candidate.game as InstanceRecord["game"] | undefined ?? {
          mc_version: String(p.mc_version), loader: (p.loader ?? "vanilla") as LoaderKind, loader_version: String(p.loader_version ?? ""),
        } };
      mockInstances.push(created);
      return created;
    }
    case "instance.import": {
      const archive = String(p.archive_path ?? p.path ?? "").trim();
      if (!archive) throw previewError("INVALID_PARAMS", "archive_path 不能为空。");
      await actions.approve(command, archive, "读取本地整合包文件并创建全新独立版本。");
      return importPreviewModpackArchive(archive, typeof p.name === "string" ? p.name : undefined, actions.progress);
    }
  }
  if (!/^(instance|mc|jar|mod|snapshot|saves|crash|workspace|log)\./.test(command)) {
    throw previewError("NOT_FOUND", "此命令在浏览器预览中不可用。");
  }
  const cloneId = String(p.clone_id ?? "");
  const clone = cloneId ? cloneInstances.get(cloneId) : undefined;
  const source = previewInstance(p.instance_id ?? p.id ?? clone?.sourceId);
  if (cloneId && clone?.sourceId !== source.id) throw previewError("NOT_FOUND", "指定隔离副本不存在。");
  const instance = clone && /^(mod|workspace|jar)\./.test(command) ? clone.config : source;
  const id = instance.id;
  const mods = modsByInstance.get(id) ?? [];
  const worldNames = saves.get(id) ?? [];
  const snap = () => (snapshots.get(id) ?? []).find(({ summary }) => summary.snapshot_id === p.snapshot_id);
  const modify = async (operation: string, fn: () => void) => {
    actions.writable(id);
    const { snapshot_id } = saveSnapshot(instance, operation);
    const base_rev = instance.mutation_rev;
    fn();
    return { snapshot_id, base_rev, mutation_rev: ++instance.mutation_rev };
  };
  if (command.startsWith("workspace.")) {
    if ((p.rel_path ?? p.path) === previewNotesPath && ["workspace.write", "workspace.edit", "workspace.delete"].includes(command)) {
      actions.writable(id);
    }
    return handleWorkspaceCommand(command, instance, p, workspaces, previewError);
  }
  switch (command) {
    case "instance.update": {
      if (p.mutation_rev !== undefined && p.mutation_rev !== instance.mutation_rev) throw previewError("CLONE_BASE_CONFLICT", "版本修订号已变更。");
      await modify("instance.update", () => {
        for (const field of ["name", "group", "starred", "icon", "game", "runtime", "account", "hooks"] as const) {
          if (p[field] !== undefined) Object.assign(instance, { [field]: structuredClone(p[field]) });
        }
      });
      return instance;
    }
    case "instance.delete":
      await actions.approve(command, instance.name, "永久删除正式版本及其存档。");
      actions.writable(id);
      mockInstances.splice(mockInstances.indexOf(instance), 1); return null;
    case "instance.create_shortcut": {
      const target = String(p.target_dir ?? "<USER_HOME>/Desktop");
      await actions.approve(command, `${target}/DeepMinecraft - ${instance.name}.command`, `在桌面创建一键直启版本「${instance.name}」的快捷方式。`);
      return { instance_id: id, shortcut_path: `${target}/DeepMinecraft - ${instance.name}.command`, platform: "macos" };
    }
    case "instance.clone": {
      const clone_id = `clone_${crypto.randomUUID()}`;
      const config = { ...structuredClone(instance), id: clone_id, hooks: { pre_launch: "", post_exit: "" } };
      cloneInstances.set(clone_id, { sourceId: id, config });
      modsByInstance.set(clone_id, structuredClone(mods));
      return { schema_version: 1, clone_id, source_instance_id: id, base_mutation_rev: instance.mutation_rev,
        created_at: now(), copy_strategy: "independent_copy", baseline_fingerprints: {}, trial_verified: false };
    }
    case "instance.diff_clone": return { clone_id: cloneId, source_instance_id: id, entries: [], trial_verified: false,
      base_mutation_rev: instance.mutation_rev, current_formal_rev: instance.mutation_rev, has_conflicts: false,
      verification_status: "not_trial_verified", warning_zh: "副本尚未试启动。" };
    case "instance.apply_clone":
    case "instance.discard_clone":
      cloneInstances.delete(cloneId); modsByInstance.delete(cloneId); workspaces.delete(cloneId); snapshots.delete(cloneId);
      return null;
    case "mc.install_instance": return { ...instance.game, instance_id: id, required_java_major: javaMajor(instance.game.mc_version),
      recommended_companion_mods: [], ...await actions.progress("mc.install_instance", 24, id) };
    case "mc.verify_instance": {
      actions.writable(id);
      await actions.progress("mc.verify_instance", 10, id);
      const alreadyClean = verifiedOnce.has(id);
      verifiedOnce.add(id);
      return { instance_id: id, verified_ok: true, repaired_files: alreadyClean ? 0 : 2,
        repaired_bytes: alreadyClean ? 0 : 3_482_112, required_java_major: javaMajor(instance.game.mc_version) };
    }
    case "mc.change_loader": {
      actions.writable(id);
      const loader = String(p.loader ?? "vanilla") as LoaderKind;
      const loader_version = loader === "vanilla" ? "" : String(p.loader_version ?? "").trim();
      if (loader !== "vanilla" && !loader_version) throw previewError("INVALID_PARAMS", "请选择有效的模组加载器版本号。");
      saveSnapshot(instance, "mc.change_loader");
      const progress = p.install_core === false ? { downloaded_files: 0, downloaded_bytes: 0 }
        : await actions.progress("mc.change_loader", 16, id);
      instance.game = { ...instance.game, loader, loader_version };
      instance.mutation_rev += 1;
      return { ...instance.game, instance_id: id, instance: structuredClone(instance),
        required_java_major: javaMajor(instance.game.mc_version), recommended_companion_mods: [], ...progress };
    }
    case "instance.export": {
      const format = p.format === "zip" ? "zip" : "mrpack";
      const output_path = String(p.output_path ?? "").trim();
      if (!output_path || !output_path.toLowerCase().endsWith(`.${format}`)) throw previewError("INVALID_PARAMS", `导出路径须以 .${format} 结尾。`);
      await actions.approve(command, output_path, `导出「${instance.name}」为 ${format === "mrpack" ? "Modrinth 整合包 (.mrpack)" : "MCBBS / PCL 整合包 (.zip)"}，可能覆盖同名文件。`);
      const progress = await actions.progress("instance.export", 14, id);
      return { instance_id: id, output_path, format, file_count: progress.downloaded_files, total_bytes: progress.downloaded_bytes };
    }
    case "mc.export_script":
      if (p.output_path) await actions.approve(command, String(p.output_path), "导出启动脚本到宿主机路径。");
      return { instance_id: id, platform: p.platform ?? "posix_sh", script: "#!/bin/sh\n# 浏览器预览\necho DeepMinecraft", output_path: p.output_path ?? null };
    case "mod.list": return mods;
    case "mod.resolve_icons": return { resolved: {}, resolved_count: 0 };
    case "mod.plan_missing_deps": return previewMissingDepsPlan(mods);
    case "mod.plan_updates": return { updatable: [], up_to_date: mods.map(({ file_name }) => file_name), needs_manual_selection: [], unmatched_local: [] };
    case "mod.batch_update": return { mutation_rev: instance.mutation_rev, changed_paths: [] };
    case "mod.install_missing_deps": {
      const plan = (typeof p.plan === "object" && p.plan !== null ? p.plan : {}) as { ready_to_install?: { file?: { filename?: string } }[] };
      const ready = Array.isArray(plan.ready_to_install) ? plan.ready_to_install : [];
      if (!ready.length) return { mutation_rev: instance.mutation_rev, pre_snapshot_id: null, changed_paths: [] };
      await actions.progress("mod.install_missing_deps", ready.length, id);
      const res = await modify(command, () => {
        const next = [...mods];
        for (const item of ready) {
          const fname = item.file?.filename || "fabric-api.jar";
          if (!next.some((m) => m.file_name.replace(/\.disabled$/i, "") === fname)) next.push(modFile(fname));
        }
        modsByInstance.set(id, next);
      });
      return { mutation_rev: res.mutation_rev, pre_snapshot_id: res.snapshot_id, changed_paths: ready.map((r) => `mods/${r.file?.filename || "fabric-api.jar"}`) };
    }
    case "mod.install": return modify(command, () => {
      const name = String(p.file_name ?? `${String(p.project_id_or_slug ?? "preview-mod")}.jar`);
      const base = name.replace(/\.disabled$/i, "");
      modsByInstance.set(id, [...mods.filter((item) => item.file_name.replace(/\.disabled$/i, "") !== base), modFile(name)]);
    });
    case "mod.remove":
    case "mod.toggle": {
      const item = mods.find(({ file_name }) => file_name === p.file_name);
      if (!item) throw previewError("NOT_FOUND", "模组文件不存在。");
      const receipt = await modify(command, () => {
        const rest = mods.filter((entry) => entry !== item);
        if (command === "mod.toggle") {
          const name = item.file_name.replace(/\.disabled$/, "") + (p.enable === true ? "" : ".disabled");
          rest.push(modFile(name, p.enable === true));
        } else {
          const entryId = crypto.randomUUID();
          trash.push({ id: entryId, blob_filename: `${entryId}.jar`, sha256: item.sha256, original_instance_id: id,
            original_rel_path: item.rel_path, size_bytes: item.size_bytes, has_remote_source: false, created_at: now() });
        }
        modsByInstance.set(id, rest);
      });
      if (command === "mod.toggle") return receipt;
      return { ...receipt, pre_snapshot_id: receipt.snapshot_id, changed_paths: [item.rel_path] };
    }
    case "jar.inspect": return previewModInspection(id);
    case "snapshot.list": return (snapshots.get(id) ?? []).map(({ summary }) => summary);
    case "snapshot.create": return saveSnapshot(instance, "manual_snapshot");
    case "snapshot.delete": {
      actions.writable(id);
      const list = snapshots.get(id) ?? [];
      const index = list.findIndex(({ summary }) => summary.snapshot_id === p.snapshot_id);
      if (index < 0) throw previewError("NOT_FOUND", "指定快照不存在。");
      list.splice(index, 1); snapshots.set(id, list); return null;
    }
    case "snapshot.preflight":
      if (!snap()) throw previewError("NOT_FOUND", "指定快照不存在。");
      return { snapshot_id: p.snapshot_id, missing_local_files: [], restorable_from_trash: [], downloadable_from_remote: [], config_files_count: 1 };
    case "snapshot.recover_pending_op": return "NoPendingOp";
    case "snapshot.rollback": {
      if (p.expected_rev != null && p.expected_rev !== instance.mutation_rev) {
        throw previewError("CLONE_BASE_CONFLICT", "版本修订号已变更。");
      }
      const saved = snap();
      if (!saved) throw previewError("NOT_FOUND", "指定快照不存在。");
      return modify(command, () => {
        const rev = instance.mutation_rev;
        Object.assign(instance, structuredClone(saved.config), { mutation_rev: rev });
        modsByInstance.set(id, structuredClone(saved.mods));
        setPreviewProjectNote(id, saved.projectNote);
      });
    }
    case "saves.list": return worldNames.map((world) => buildPreviewSave(world, now()));
    case "saves.backup": {
      const name = String(p.save_name);
      if (!worldNames.includes(name)) throw previewError("NOT_FOUND", "指定存档不存在。");
      const file_name = `preview-${name}-${Date.now()}.zip`;
      backups.add(file_name);
      return { save_name: name, backup_path: `<DataRoot>/backups/${file_name}`, file_name, size_bytes: 1_215_520 };
    }
    case "saves.delete":
    case "saves.restore": {
      const name = String(p.target_save_name ?? p.save_name);
      await actions.approve(command, name, command === "saves.delete" ? "永久删除正式存档。" : "从备份恢复正式存档。");
      actions.writable(id);
      if (command === "saves.restore" && !backups.has(String(p.backup_zip_path).split(/[\\/]/).at(-1) ?? "")) {
        throw previewError("NOT_FOUND", "预览备份文件不存在。");
      }
      saves.set(id, command === "saves.delete" ? worldNames.filter((item) => item !== name) : [...new Set([...worldNames, name])]);
      return null;
    }
    case "crash.analyze": return { exit_code: id === "03" ? 1 : null, suspect_mods: [], ai_handoff_recommended: false,
      summary_zh: id === "03" ? "预览诊断：模组前置缺失。" : "未发现已知崩溃信号。", findings: id === "03" ? [{
        rule_id: "missing_dependency", title: "缺少依赖", summary_zh: "Fabric API 未找到。", detail_zh: "请检查前置版本是否匹配。",
        evidence: ["[ERROR] Fabric API missing"], extracted: { mod_id: "fabric-api" },
        suggested_actions: [{ kind: "install_missing_dependency", label_zh: "0 AI 一键补齐缺失前置" }],
      } satisfies CrashFinding] : [] };
    case "crash.export_bundle":
      await actions.approve(command, String(p.output_zip_path), "将脱敏崩溃包写到指定路径。");
      return { output_zip_path: p.output_zip_path, file_count: 3 };
    case "log.read": return { instance_id: id, run_id: p.run_id ?? null, state: null,
      lines: ["[INFO] DeepMinecraft 浏览器预览", "[INFO] Java 与加载器元数据读取完成。"] };
    default: throw previewError("NOT_FOUND", "此命令在浏览器预览中不可用。");
  }
}
