/** 执行精简斜杠指令（/new /compact /fork /undo /mode /effort /model /tools），不消耗额外模型轮次。 */
import type { AiProfileSafeView, TurnSnapshotRef } from "@/api/types";
import type { HarnessMode, PresetEntry, PresetScope, ReasoningEffort, SessionOpen, SessionScope } from "./sessionTypes";

export interface SlashItem {
  cmd: string;
  label: string;
  desc: string;
}

export const BUILTIN_COMMANDS: readonly SlashItem[] = [
  { cmd: "/new", label: "/new", desc: "新建会话" },
  { cmd: "/compact", label: "/compact", desc: "压缩历史上下文" },
  { cmd: "/fork", label: "/fork", desc: "从当前位置分叉会话" },
  { cmd: "/undo", label: "/undo", desc: "撤回上一轮修改" },
  { cmd: "/mode", label: "/mode", desc: "切换权限（default / plan / auto）" },
  { cmd: "/effort", label: "/effort", desc: "切换思考深度（auto / off / low / high / max）" },
  { cmd: "/model", label: "/model", desc: "切换对话模型" },
  { cmd: "/memory", label: "/memory", desc: "编辑跨会话记忆与版本笔记" },
  { cmd: "/plugins", label: "/plugins", desc: "打开插件与工具（内置 / MCP / Skills / 记忆）" },
  { cmd: "/tools", label: "/tools", desc: "打开插件与工具面板" },
];

const localCommands = new Set(BUILTIN_COMMANDS.map(({ cmd }) => cmd));
export const scopeLabels: Record<PresetScope, string> = {
  all: "所有会话", instance: "需选择版本", global: "仅全局会话",
};

export function slashMenu(presets: PresetEntry[] = []): readonly SlashItem[] {
  return [...BUILTIN_COMMANDS, ...presets.filter((p) => p.enabled && !localCommands.has("/" + p.cmd.toLowerCase()))
    .map((p) => ({
      cmd: "/" + p.cmd, label: "/" + p.cmd,
      desc: [p.name, scopeLabels[p.scope], ...(["builtin.pack", "builtin.migrate"].includes(p.id) ? ["只读规划"] : [])].join(" · "),
    }))];
}

export function resolveSlashPreset(input: string, presets: PresetEntry[], scope: SessionScope) {
  const match = /^(\/[^\s]+)(?:\s+([\s\S]*))?$/.exec(input.trim());
  if (!match || localCommands.has(match[1].toLowerCase())) return;
  const preset = presets.find((p) => p.enabled && "/" + p.cmd.toLowerCase() === match[1].toLowerCase());
  if (!preset) return;
  if (preset.scope !== "all" && preset.scope !== scope.kind) {
    return { error: preset.scope === "instance" ? "请先选择一个版本，再使用此工作流。" : "请在全局会话中使用此工作流。" };
  }
  return { presetId: preset.id, text: match[2] || "/" + preset.cmd };
}

export interface SlashContext {
  session: SessionOpen;
  profiles: AiProfileSafeView[];
  activeProfile?: AiProfileSafeView;
  running: boolean;
  operation?: "undo" | "cancel" | "compact";
  undoBlocked?: string;
  latestForkSeq?: number;
  setNotice: (text: string) => void;
  setChosenProfile: (id: string) => void;
  onMode: (mode: HarnessMode) => void;
  onEffort: (effort: ReasoningEffort) => void;
  onCreate: () => void;
  onFork: (session: SessionOpen, seq: number) => void;
  onToggleTools: () => void;
  onOpenMemory?: () => void;
  runCompact: (keep?: number) => Promise<void>;
  undo: (snapshot: TurnSnapshotRef) => Promise<void>;
}

const MODE_LABELS: Record<HarnessMode, string> = {
  default: "标准审批",
  plan: "规划只读",
  auto_edit: "自动写入",
};

const EFFORT_LABELS: Record<ReasoningEffort, string> = {
  auto: "默认",
  off: "关闭",
  low: "低",
  high: "高",
  max: "极致",
};

/** 若输入为已知斜杠指令则返回 true；否则返回 false 交由普通消息发送。 */
export async function tryHandleSlashCommand(trimmed: string, ctx: SlashContext): Promise<boolean> {
  if (!trimmed.startsWith("/")) return false;
  const [head, ...rest] = trimmed.split(/\s+/);
  const cmd = head.toLowerCase();
  const arg = rest.join(" ").trim();
  switch (cmd) {
    case "/compact": {
      if (ctx.running || ctx.operation) {
        ctx.setNotice("当前操作进行中，请稍候再压缩。");
        return true;
      }
      const n = arg ? Number.parseInt(arg, 10) : Number.NaN;
      await ctx.runCompact(Number.isFinite(n) && n >= 1 ? n : undefined);
      return true;
    }
    case "/fork":
      if (ctx.latestForkSeq !== undefined && !ctx.running && !ctx.operation) ctx.onFork(ctx.session, ctx.latestForkSeq);
      else ctx.setNotice("暂无可分叉轮次。");
      return true;
    case "/new":
      ctx.onCreate();
      return true;
    case "/mode": {
      const next: HarnessMode | undefined = arg === "plan" ? "plan"
        : arg === "auto" || arg === "auto_edit" ? "auto_edit"
          : arg === "default" ? "default" : undefined;
      if (next) {
        ctx.onMode(next);
        ctx.setNotice(`权限：${MODE_LABELS[next]}`);
      } else {
        ctx.setNotice("用法：/mode default | plan | auto");
      }
      return true;
    }
    case "/effort": {
      const low = arg.toLowerCase();
      const next: ReasoningEffort | undefined = low === "auto" || low === "default" ? "auto"
        : low === "off" || low === "none" ? "off"
          : low === "low" ? "low"
            : low === "high" ? "high"
              : low === "max" ? "max" : undefined;
      if (next) {
        ctx.onEffort(next);
        ctx.setNotice(`思考深度：${EFFORT_LABELS[next]}`);
      } else {
        ctx.setNotice("用法：/effort auto | off | low | high | max");
      }
      return true;
    }
    case "/model": {
      if (!arg) {
        ctx.setNotice(`当前：${ctx.activeProfile?.name ?? "未配置"}`);
        return true;
      }
      const matched = ctx.profiles.find((p) =>
        p.name.toLowerCase().includes(arg.toLowerCase()) || p.model_id.toLowerCase().includes(arg.toLowerCase()));
      if (matched) {
        ctx.setChosenProfile(matched.id);
        ctx.setNotice(`已切换：${matched.name}`);
      } else {
        ctx.setNotice(`未找到模型「${arg}」。`);
      }
      return true;
    }
    case "/memory":
      (ctx.onOpenMemory ?? ctx.onToggleTools)();
      return true;
    case "/tools":
    case "/plugins":
      ctx.onToggleTools();
      return true;
    case "/undo": {
      const anchor = ctx.session.latest_turn_snapshot_ref;
      const undone = Boolean((anchor as (TurnSnapshotRef & { undone?: boolean }) | null)?.undone);
      const blocked = Boolean(anchor && ctx.undoBlocked === anchor.snapshot_id);
      if (ctx.running || ctx.operation) {
        ctx.setNotice("当前操作进行中，请稍候再撤回。");
      } else if (blocked) {
        ctx.setNotice("本次修改已撤回或已在外部修改，请前往「版本 → 配置快照」恢复。");
      } else if (anchor && ctx.session.can_undo && !anchor.interrupted_by_external_write && !undone) {
        await ctx.undo(anchor);
      } else {
        ctx.setNotice("暂无可撤回修改。");
      }
      return true;
    }
    default:
      return false;
  }
}
