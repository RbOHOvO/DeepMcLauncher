/** 在浏览器预览中模拟带修订号的工作流预设和预设会话轮次。 */
import { safePreviewText } from "@/api/mockRedaction";
import type { TrialObservationEvent } from "@/api/eventTypes";
import { previewError } from "@/api/mockData";
import type { DesktopAiFeedbackEvent } from "@/api/eventTypes";
import type { PresetEntry, PresetInput, PresetList, PresetScope, SessionScope } from "./sessionTypes";
import { BUILTIN_COMMANDS } from "./slashCommands";

const builtinRows: [string, string, PresetScope, string][] = [
  ["crash", "崩溃诊断", "instance", "从崩溃日志提取证据，核对 Java 与模组依赖，再在隔离副本中验证修复。"],
  ["conflict", "模组排冲", "instance", "检查渲染器、加载器和前置依赖，仅在隔离副本中验证改动。"],
  ["perf", "性能调优", "all", "对照堆内存、GC 和 tick 耗时，记录每次单项调整的前后差异。"],
  ["bisect", "副本二分排查", "instance", "在隔离副本复现基线，再按依赖组分批试启动并记录玩家观察。"],
  ["pack", "整合包规划", "all", "按玩法与性能预算规划整合包，核对兼容发布并提交待确认蓝图。"],
  ["migrate", "版本迁移规划", "all", "比较目标加载器、Java 和模组发布，规划独立目标版本及存档备份。"],
];
let catalog: PresetList = { revision: 0, presets: builtinRows.map(([cmd, name, scope, system_template]) => ({
  id: "builtin." + cmd, cmd, name, scope, system_template, enabled: true, builtin: true, template_revision: 1,
})) };

function validInput(value: unknown): value is PresetInput {
  if (!value || typeof value !== "object") return false;
  const p = value as Partial<PresetInput>;
  const bytes = (s: string) => new TextEncoder().encode(s).length;
  return typeof p.id === "string" && /^user\.[a-z0-9][a-z0-9_-]{0,31}$/.test(p.id)
    && typeof p.cmd === "string" && /^[a-z0-9][a-z0-9_-]{0,31}$/i.test(p.cmd)
    && typeof p.name === "string" && !!p.name.trim() && bytes(p.name) <= 256
    && typeof p.system_template === "string" && !!p.system_template.trim() && bytes(p.system_template) <= 4096
    && (p.scope === undefined || ["all", "global", "instance"].includes(p.scope))
    && safePreviewText(p.name + "\n" + p.system_template) === p.name + "\n" + p.system_template;
}

export function previewPresetCall(command: string, p: Record<string, unknown>) {
  if (command === "ai.presets_list") return catalog;
  if (p.expected_revision !== catalog.revision) throw previewError("CONFLICT", "预设列表已更新，请重新载入。");
  const revision = catalog.revision + 1;
  let presets = [...catalog.presets];
  if (command === "ai.presets_delete") {
    if (!presets.some((item) => item.id === p.id && !item.builtin)) throw previewError("NOT_FOUND", "找不到自定义预设。");
    presets = presets.filter((item) => item.id !== p.id);
  } else if ("preset" in p) {
    const input = p.preset;
    if (!validInput(input)) throw previewError("INVALID_PARAMS", "请核对指令、作用域、模板长度与隐私内容。");
    const cmd = input.cmd.toLowerCase();
    if (BUILTIN_COMMANDS.some((local) => local.cmd === "/" + cmd)
      || presets.some((item) => item.id !== input.id && item.cmd.toLowerCase() === cmd)) {
      throw previewError("CONFLICT", "斜杠指令重复或已被保留。");
    }
    const entry = { ...input, scope: input.scope ?? "all", template_revision: revision, enabled: true, builtin: false };
    const index = presets.findIndex((item) => item.id === input.id);
    if (index < 0) presets.push(entry);
    else presets[index] = entry;
    if (presets.filter((item) => !item.builtin).length > 32) throw previewError("INVALID_PARAMS", "最多可保存 32 个自定义预设。");
  } else {
    const index = presets.findIndex((item) => item.builtin && item.id === p.id);
    if (index < 0 || typeof p.enabled !== "boolean") throw previewError("INVALID_PARAMS", "请选择内置预设与启用状态。");
    presets[index] = { ...presets[index], enabled: p.enabled };
  }
  catalog = { revision, presets };
  return catalog;
}

export function previewTurnPreset(id: unknown, scope: SessionScope) {
  if (id == null) return;
  const preset = catalog.presets.find((item) => item.enabled && item.id === id);
  if (!preset) throw previewError("NOT_FOUND", "预设不存在或已停用。");
  if (preset.scope !== "all" && preset.scope !== scope.kind) throw previewError("INVALID_PARAMS", "请选择适用的会话范围。");
  return preset;
}

export function previewTrialCard(): TrialObservationEvent["card"] {
  const id = crypto.randomUUID();
  return { kind: "trial_observation", card: {
    clone_id: "clone_" + id, campaign_id: "campaign_" + id, expected_revision: 2,
    trial_id: "trial_" + id, trial_run_id: "run_" + id,
    choices: ["reproduced", "not_reproduced", "inconclusive"],
  } };
}

export function presetStep(preset: PresetEntry, plan: boolean, instanceId?: string): {
  card?: DesktopAiFeedbackEvent["card"]; tool_name: string; args: Record<string, unknown>;
} {
  if (preset.id === "builtin.bisect" && !plan) {
    const card = previewTrialCard();
    const { clone_id, campaign_id, expected_revision, trial_id, trial_run_id } = card.card;
    return { card, tool_name: "mod.bisect", args: {
      action: "record", clone_id, campaign_id, expected_revision, trial_id, trial_run_id,
    } };
  }
  return instanceId ? { tool_name: "mc.preflight", args: { instance_id: instanceId } }
    : { tool_name: "instance.list", args: {} };
}

export function presetReply(preset: PresetEntry, plan: boolean, choice?: string) {
  switch (preset.id) {
    case "builtin.bisect":
      if (plan) return "二分计划：在隔离副本复现基线，按依赖组拆分模组，再逐轮记录试启动结果。";
      if (choice === "inconclusive") return "已记录「无法确定」。保留当前试验组，待复现条件明确后重试。";
      return choice === "reproduced" ? "已记录「问题复现」。下一轮将细分仍启用的模组组。" : "已记录「未复现 / 正常」。下一轮将复核停用的模组组。";
    case "builtin.crash": return "先核对 latest.log 的首个异常与加载器版本，再在隔离副本中复现启动过程。";
    case "builtin.conflict": return "优先核对 Fabric API 前置与渲染器版本。保留原版本，在副本逐项验证。";
    case "builtin.perf": return "建议采集同一场景的 tick 耗时与 GC 日志，再对比调整堆上限前后的停顿。";
    case "builtin.pack": return "整合包草案：先确定 Minecraft 与 Fabric 版本，锁定 Fabric API，再逐项核对玩法和性能模组的兼容发布。";
    case "builtin.migrate": return "迁移计划：盘点当前模组，核对目标 Java 与加载器，备份存档，再创建独立目标版本。";
    default: return "已按「" + preset.name + "」工作流整理本轮请求。";
  }
}
