/** 将底层工具名、执行状态、参数结果、Token 与时间戳转换为人类易读的中文表达。 */
import type { AiStreamDeltaEvent } from "@/api/types";
import { formatRelativeTime as formatRelativeTimeShared } from "@/utils/format";

type ToolStatus = Extract<AiStreamDeltaEvent, { kind: "tool_result" }>["status"];

const TOOL_TITLES: Record<string, string> = {
  "instance.list": "列出所有版本",
  "instance.get": "读取版本配置",
  "instance.create": "创建新版本",
  "instance.update": "更新版本配置",
  "instance.clone": "创建隔离测试副本",
  "instance.diff_clone": "对比副本差异",
  "instance.apply_clone": "应用副本改动",
  "instance.discard_clone": "清理隔离副本",
  "jar.inspect": "模组依赖体检",
  "crash.analyze": "崩溃根因分析",
  "content.search": "检索模组与整合包",
  "content.list_versions": "查询远端发布版本",
  "content.install": "安装整合包或资源",
  "mod.list": "列出已装模组",
  "mod.install": "安装模组与前置",
  "mod.toggle": "切换模组启停",
  "mod.remove": "移除模组至回收区",
  "mc.list_versions": "查询 MC 版本目录",
  "mc.list_loader_versions": "查询加载器版本",
  "mc.install_instance": "补齐游戏核心与资源",
  "mc.change_loader": "切换模组加载器",
  "mc.verify_instance": "校验并修复游戏核心",
  "mc.launch": "启动游戏试运行",
  "mc.stop": "停止游戏进程",
  "log.read": "读取游戏日志",
  "workspace.read": "读取工作区文件",
  "workspace.edit": "编辑工作区文件",
  "workspace.search": "搜索工作区文本",
  "artifact.read": "读取输出产物",
  "goal.update": "更新任务进度",
  "launcher.schema": "查询启动器指令说明",
  "launcher.invoke": "执行启动器指令",
  "web.search": "联网搜索网页",
  "web.fetch": "读取网页正文",
  "memory.save": "保存长期记忆",
};

const FIELD_LABELS: Record<string, string> = {
  mods: "模组数",
  missing_deps: "缺失前置",
  conflicts: "冲突数",
  warnings: "警告",
  errors: "错误",
  ok: "结果",
  mode: "模式",
  count: "数量",
  total: "总计",
  files: "文件",
  instance_id: "版本",
  path: "路径",
  rel_path: "文件",
  query: "关键词",
  name: "名称",
  status: "状态",
  lines: "行数",
};

export function humanToolName(raw: string): { title: string; command: string } {
  if (raw.startsWith("mcp.")) {
    const rest = raw.slice(4);
    const dot = rest.indexOf(".");
    const label = dot > 0 ? `MCP · ${rest.slice(0, dot)} / ${rest.slice(dot + 1)}` : `MCP · ${rest}`;
    return { title: label, command: raw };
  }
  if (raw.startsWith("mcp__")) {
    const parts = raw.slice(5).split("__");
    const cmd = `mcp.${parts.join(".")}`;
    return { title: `MCP · ${parts.join(" / ")}`, command: cmd };
  }
  const normalized = raw.includes("__") ? raw.replace("__", ".") : raw;
  return {
    title: TOOL_TITLES[normalized] ?? normalized,
    command: normalized,
  };
}

export function humanToolStatus(status?: ToolStatus): {
  label: string;
  tone: "ok" | "bad" | "warn" | "muted" | "running";
} {
  switch (status) {
    case "OK": return { label: "已完成", tone: "ok" };
    case "ERROR": return { label: "执行失败", tone: "bad" };
    case "INTERRUPTED": return { label: "已中断", tone: "warn" };
    case "APPROVAL_DENIED": return { label: "已拒绝", tone: "warn" };
    case "APPROVAL_TIMEOUT": return { label: "审批超时", tone: "warn" };
    case "CANCELLED": return { label: "已取消", tone: "muted" };
    default: return { label: "执行中…", tone: "running" };
  }
}

export function summarizeToolArgs(args: unknown): string {
  if (!args || typeof args !== "object" || Array.isArray(args)) return "";
  const rec = args as Record<string, unknown>;
  const priority = ["rel_path", "path", "file", "query", "mod_id", "name", "tool", "server_id", "instance_id"];
  for (const key of priority) {
    const val = rec[key];
    if (typeof val === "string" && val.trim()) {
      const label = key === "instance_id" ? `版本 ${val.trim()}` : val.trim();
      return label.length > 56 ? `${label.slice(0, 55)}…` : label;
    }
  }
  const first = Object.entries(rec).find(([, v]) => typeof v === "string" || typeof v === "number");
  if (!first) return "";
  const text = `${FIELD_LABELS[first[0]] ?? first[0]}: ${String(first[1])}`;
  return text.length > 56 ? `${text.slice(0, 55)}…` : text;
}

export function summarizeToolResult(content: unknown): string {
  if (content == null) return "";
  if (typeof content === "string") {
    const clean = content.replace(/\s+/g, " ").trim();
    return clean.length > 72 ? `${clean.slice(0, 71)}…` : clean;
  }
  if (typeof content === "object" && !Array.isArray(content)) {
    const entries = Object.entries(content as Record<string, unknown>);
    const parts: string[] = [];
    for (const [k, v] of entries) {
      if (typeof v === "number" || typeof v === "boolean" || (typeof v === "string" && v.length <= 28)) {
        const label = FIELD_LABELS[k] ?? k;
        const val = typeof v === "boolean" ? (v ? "正常" : "否") : String(v);
        parts.push(`${label} ${val}`);
      }
      if (parts.length >= 3) break;
    }
    return parts.join(" · ");
  }
  return "";
}

export function formatDuration(ms?: number): string {
  if (ms == null || ms <= 0) return "";
  if (ms < 100) return "< 0.1 秒";
  if (ms < 60_000) return `${(ms / 1000).toFixed(ms < 10_000 ? 1 : 0)} 秒`;
  const mins = Math.floor(ms / 60_000);
  const secs = Math.round((ms % 60_000) / 1000);
  return secs > 0 ? `${mins} 分 ${secs} 秒` : `${mins} 分钟`;
}

export function formatTokens(count: number): string {
  if (count >= 10_000) return `${(count / 1000).toFixed(0)}k`;
  if (count >= 1_000) return `${(count / 1000).toFixed(1)}k`;
  return String(count);
}

export function formatContextWindow(tokens: number): string {
  if (tokens >= 1_000_000) {
    const m = tokens >= 1_047_000 && tokens <= 1_049_000 ? 1 : tokens / 1_000_000;
    return `${Number.isInteger(m) ? m : m.toFixed(1).replace(/\.0$/, "")}M`;
  }
  if (tokens >= 1024 && tokens % 1024 === 0) return `${tokens / 1024}K`;
  if (tokens >= 1000 && tokens % 1000 === 0) return `${tokens / 1000}K`;
  return formatTokens(tokens);
}

export function formatRelativeTime(ts: number): string {
  return formatRelativeTimeShared(ts, "calendar");
}
