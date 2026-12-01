//! Browser preflight reports use the selected version or clone and the preview host's Java inventory.
import { javaPlan } from "@/pages/downloads/previewJava";
import type { PreflightReport } from "@/pages/versions/preflightTypes";
import { mockJava } from "./mockExtras";
import { cloneInstances, previewError, previewInstance } from "./mockTargets";
import type { LaunchHandle } from "./types";

export function previewPreflight(params: Record<string, unknown>, runs: ReadonlyMap<string, LaunchHandle>): PreflightReport {
  const { instance_id, clone_id, run_id } = params;
  if (("clone_id" in params) === ("instance_id" in params)
    || typeof (clone_id ?? instance_id) !== "string"
    || (run_id != null && typeof run_id !== "string")
    || Object.keys(params).some((key) => !["instance_id", "clone_id", "run_id"].includes(key))) {
    throw previewError("INVALID_PARAMS", "请选择一个版本或副本。");
  }
  const clone = typeof clone_id === "string" ? cloneInstances.get(clone_id) : undefined;
  if (clone_id !== undefined && !clone) throw previewError("NOT_FOUND", "指定副本不存在。");
  const source = previewInstance(clone?.sourceId ?? instance_id);
  if (typeof run_id === "string") {
    const run = runs.get(run_id);
    if (!run) throw previewError("NOT_FOUND", "没有找到该次运行。");
    if (clone || run.instance_id !== source.id) throw previewError("SANDBOX_VIOLATION", "运行记录属于其他目标。");
  }
  const { game, runtime, mutation_rev } = clone?.config ?? source;
  const { plan } = javaPlan(game.mc_version);
  const custom = runtime.java_mode === "custom";
  const java = custom ? mockJava.find((j) => j.path === runtime.java_path) : plan.existing_match;
  const fabric = game.loader === "fabric";
  const skipped = fabric ? ["loader_patch"] : [];
  const selected = new Set<string>();
  for (const arg of runtime.extra_jvm_args) {
    const flag = /^-XX:([+-])(Use[A-Za-z0-9]+GC)$/.exec(arg);
    if (flag?.[1] === "+") selected.add(flag[2]);
    else if (flag) selected.delete(flag[2]);
  }
  const collectors = [...selected];
  const report: PreflightReport = {
    schema_version: 1, game,
    target: { instance_id: source.id, clone_id: clone?.config.id ?? null, mutation_rev, config_fingerprint: "f".repeat(64) },
    java: { required_major: plan.required_major, selected_major: java?.major_version ?? null,
      selected_arch: java?.arch ?? null, source: !java ? "unverified" : custom ? "custom_probe" : "managed_probe", rosetta: "installed" },
    heap: { xms_mib: 512, xmx_mib: runtime.max_memory_mb, host_mib: 8192, active_collectors: collectors, coverage: [...skipped] },
    findings: [],
    log_groups: fabric ? [{ kind: "tick", signature: "server-tick-block-entity", count: 500, sources: ["logs/latest.log"],
      first_line: 84, last_line: 583, sample: "[Server thread/ERROR] Error ticking block entity: create:mechanical_pump" }] : [],
    coverage: { partial: false, skipped_checks: skipped, omitted_group_count: 0 },
  };
  if (!java) skipped.push("java_probe");
  report.coverage.partial = skipped.length > 0;
  const evidence = [{ source_kind: "instance_config" as const, relative_path: "instance.toml", first_line: null, last_line: null }];
  if (collectors.length > 1) report.findings.push({
    code: "GC_COLLECTOR_CONFLICT", severity: "error", confidence: "confirmed", subjects: collectors, evidence,
    action_hint_zh: "保留一种垃圾收集器并移除冲突的 JVM 参数。",
  });
  if (runtime.max_memory_mb > 6144) report.findings.push({
    code: "HEAP_LOW_HEADROOM", severity: "advisory", confidence: "confirmed", subjects: ["-Xmx" + runtime.max_memory_mb + "M"], evidence,
    action_hint_zh: "调低最大堆，为系统及原生库预留内存。",
  });
  return report;
}
