//! Version and clone identities shared by browser preview commands.
import type { DmcError, ErrorCode, InstanceRecord } from "./types";
import { PREVIEW_UPDATED_AT as updated_at } from "./mockCatalog";

const instanceSpecs = [
  ["01", "机械动力 · 工业纪元", "1.21.4", "fabric", "0.16", 6144],
  ["02", "原版纯净 · 光影探索", "1.21.4", "vanilla", "", 4096],
  ["03", "测试整合包 · 故障演练", "1.21.1", "fabric", "0.16", 8192],
  ["04", "光影建筑 · 叙事工坊", "1.20.1", "forge", "47", 5120],
] as const;

export const mockInstances: InstanceRecord[] = instanceSpecs.map(
  ([id, name, mc_version, loader, loader_version, max_memory_mb]) => ({
    id, name, schema_version: 1, group: "", starred: id === "01", icon: "", mutation_rev: 0,
    created_at: updated_at, game: { mc_version, loader, loader_version },
    runtime: {
      java_mode: "auto", java_path: "", memory_mode: "fixed", max_memory_mb,
      extra_jvm_args: id === "03" ? ["-XX:+UseG1GC", "-XX:+UseZGC"] : ["-XX:+UseG1GC"],
      window_width: 1280, window_height: 720, fullscreen: false, window_title: "",
      quick_play_server: "", launcher_behavior: "minimize",
    },
    account: { override_account_id: "" }, hooks: { pre_launch: "", post_exit: "" },
    stats: { play_time_sec: 0 },
  }),
);

export function previewError(code: ErrorCode, message: string): DmcError {
  return { code, message, retryable: false };
}

export function previewInstance(id: unknown) {
  const row = mockInstances.find((instance) => instance.id === id);
  if (!row) throw previewError("NOT_FOUND", "指定版本不存在。");
  return row;
}

export const cloneInstances = new Map<string, { sourceId: string; config: InstanceRecord }>();
