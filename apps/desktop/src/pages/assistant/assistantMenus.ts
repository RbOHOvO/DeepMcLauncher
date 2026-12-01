/** 助手精简右键菜单构建器（会话、工作区、消息轮次、输入框与 Markdown 导出）。 */
import { openInstanceSubdir, toDmcError } from "@/api/dmc";
import type { ContextMenuEntry } from "@/components/ContextMenu";
import type { ChatTurn } from "./chatRecords";
import type { SessionOpen, SessionScope, SessionSummary } from "./sessionTypes";

export async function copyToClipboard(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    return false;
  }
}

export function exportSessionMarkdown(session: SessionOpen, title: string) {
  const body = session.events.flatMap((event) => {
    switch (event.type) {
      case "user_input": return [`## 玩家\n\n${event.text}`];
      case "assistant_text": return event.text ? [`## 助手\n\n${event.text}`] : [];
      case "assistant_reasoning": return event.reasoning_content ? [`### 思考\n\n${event.reasoning_content}`] : [];
      case "tool_call": return [`- 工具 \`${event.tool_name}\``];
      case "tool_result": return [`- 结果 \`${event.status}\`${event.artifact_id ? ` · 产物 \`${event.artifact_id}\`` : ""}`];
      default: return [];
    }
  });
  const md = [`# ${title.replace(/[\r\n]+/g, " ")}`, ...body].join("\n\n");
  const url = URL.createObjectURL(new Blob([md], { type: "text/markdown;charset=utf-8" }));
  const link = document.createElement("a");
  link.href = url;
  link.download = `${title.replace(/[\\/:*?"<>|\r\n]/g, "-").slice(0, 75) || "DeepMinecraft 会话"}.md`;
  document.body.append(link);
  link.click();
  link.remove();
  window.setTimeout(() => URL.revokeObjectURL(url), 1000);
}

export function buildSessionMenu(opts: {
  summary: SessionSummary;
  title: string;
  isActive: boolean;
  pinned: boolean;
  archived: boolean;
  busy: boolean;
  sessionRunning?: boolean;
  onOpen: () => void;
  onRename?: () => void;
  onTogglePin?: () => void;
  onToggleArchive: () => void;
  onForkLatest: () => void;
  onExport: () => void;
  onDelete: () => void;
}): ContextMenuEntry[] {
  const locked = opts.busy || Boolean(opts.sessionRunning);
  return [
    { kind: "header", label: opts.archived ? `${opts.title} · 已归档` : opts.title },
    { id: "open", label: opts.isActive ? "当前会话" : "打开", disabled: opts.isActive || opts.busy, onSelect: opts.onOpen },
    ...(!opts.archived && opts.onRename ? [
      { id: "rename", label: "重命名", shortcut: "F2", disabled: opts.busy, onSelect: opts.onRename },
    ] : []),
    ...(!opts.archived && opts.onTogglePin ? [
      { id: "pin", label: opts.pinned ? "取消置顶" : "置顶", disabled: opts.busy, onSelect: opts.onTogglePin },
    ] : []),
    { id: "fork", label: "从末尾分叉", shortcut: "↳", disabled: locked || opts.summary.event_count < 2, onSelect: opts.onForkLatest },
    { id: "export", label: "导出 Markdown", shortcut: ".md", disabled: locked, onSelect: opts.onExport },
    { kind: "separator" },
    {
      id: "archive",
      label: opts.archived ? "取消归档" : "归档",
      disabled: opts.busy,
      onSelect: opts.onToggleArchive,
    },
    { id: "delete", label: "删除", danger: true, disabled: locked, onSelect: opts.onDelete },
  ];
}

export function buildWorkspaceMenu(opts: {
  scope: SessionScope;
  scopeLabel: string;
  running: boolean;
  canCompact: boolean;
  archived: boolean;
  onNewSession: () => void;
  onCompact: () => void;
  onToggleArchive: () => void;
  onToggleTools?: () => void;
  onOpenVersions?: () => void;
  onConfigure: () => void;
  onToast: (msg: string) => void;
}): ContextMenuEntry[] {
  const instId = opts.scope.kind === "instance" ? opts.scope.instance_id : undefined;
  const openDir = (kind: "root" | "mods" | "logs", label: string) => async () => {
    if (!instId) return;
    try { await openInstanceSubdir(instId, kind); }
    catch (err) { opts.onToast(`打开${label}失败：${toDmcError(err).message}`); }
  };
  return [
    { kind: "header", label: opts.scopeLabel },
    { id: "new", label: "新建会话", shortcut: "/new", onSelect: opts.onNewSession },
    ...(opts.onToggleTools ? [
      { id: "tools", label: "内置工具", shortcut: "/tools", onSelect: opts.onToggleTools },
    ] : []),
    { id: "compact", label: "压缩上下文", shortcut: "/compact", disabled: opts.running || !opts.canCompact, onSelect: opts.onCompact },
    { id: "archive", label: opts.archived ? "取消归档" : "归档当前会话", disabled: opts.running, onSelect: opts.onToggleArchive },
    ...(instId ? [
      { kind: "separator" as const },
      { id: "dir_root", label: "打开版本目录", onSelect: openDir("root", "版本目录") },
      { id: "dir_mods", label: "打开 mods 目录", onSelect: openDir("mods", "mods 目录") },
      { id: "dir_logs", label: "打开 logs 目录", onSelect: openDir("logs", "logs 目录") },
      ...(opts.onOpenVersions ? [{ id: "go_ver", label: "前往版本管理", onSelect: opts.onOpenVersions }] : []),
    ] : []),
    { kind: "separator" },
    { id: "cfg", label: "模型设置…", onSelect: opts.onConfigure },
  ];
}

export function buildTurnMenu(opts: {
  turn: ChatTurn;
  isLive: boolean;
  running: boolean;
  selectedText: string;
  canUndo: boolean;
  onQuote: (text: string) => void;
  onEdit?: () => void;
  onRetry?: () => void;
  onFork?: () => void;
  onUndo?: () => void;
  onArtifact?: (id: string) => void;
  onToast: (msg: string) => void;
}): ContextMenuEntry[] {
  const replyText = opts.turn.blocks
    .filter((b) => b.kind === "text")
    .map((b) => b.text)
    .join("\n\n").trim();
  const userText = opts.turn.blocks
    .filter((b) => b.kind === "user")
    .map((b) => b.text)
    .join("\n").trim();
  const fullText = replyText || userText;
  const toolArtifact = opts.turn.blocks.find((b) => b.kind === "tool" && b.artifactId);
  const artifactId = toolArtifact?.kind === "tool" ? toolArtifact.artifactId : null;

  return [
    ...(opts.selectedText ? [{
      id: "copy_sel", label: "复制选中文本", shortcut: "⌘C",
      onSelect: async () => { if (await copyToClipboard(opts.selectedText)) opts.onToast("已复制选中文本"); },
    }] : []),
    {
      id: "copy_turn", label: replyText ? "复制回复" : "复制消息", disabled: !fullText,
      onSelect: async () => { if (fullText && await copyToClipboard(fullText)) opts.onToast("已复制"); },
    },
    {
      id: "quote", label: "引用", disabled: !fullText,
      onSelect: () => opts.onQuote(`> ${fullText.slice(0, 260).replace(/\n/g, "\n> ")}\n\n`),
    },
    ...(artifactId && opts.onArtifact ? [{
      id: "artifact", label: "查看输出产物", onSelect: () => opts.onArtifact!(artifactId),
    }] : []),
    ...(!opts.isLive && (opts.onEdit || opts.onRetry || opts.onFork) ? [
      { kind: "separator" as const },
      ...(opts.onEdit ? [{ id: "edit_turn", label: "编辑并重发", disabled: opts.running, onSelect: opts.onEdit }] : []),
      ...(opts.onRetry ? [{ id: "retry_turn", label: "重试 / 重新生成", disabled: opts.running, onSelect: opts.onRetry }] : []),
      ...(opts.onFork ? [{ id: "fork_turn", label: "从此处分叉", shortcut: "/fork", disabled: opts.running, onSelect: opts.onFork }] : []),
    ] : []),
    ...(opts.canUndo && opts.onUndo ? [{
      id: "undo", label: "↩ 撤回修改", shortcut: "/undo", disabled: opts.running, onSelect: opts.onUndo,
    }] : []),
  ];
}

export function buildComposerMenu(opts: {
  textarea: HTMLTextAreaElement;
  draft: string;
  hasInstanceScope: boolean;
  onDraft: (next: string) => void;
  onInsertToken: (token: string) => void;
  onToast: (msg: string) => void;
}): ContextMenuEntry[] {
  const { textarea, draft } = opts;
  const start = textarea.selectionStart ?? 0;
  const end = textarea.selectionEnd ?? start;
  const selected = draft.slice(start, end);
  return [
    {
      id: "paste", label: "粘贴", shortcut: "⌘V",
      onSelect: async () => {
        try {
          const text = await navigator.clipboard.readText();
          if (!text) return;
          opts.onDraft(`${draft.slice(0, start)}${text}${draft.slice(end)}`);
        } catch {
          opts.onToast("无法读取剪贴板");
        }
      },
    },
    ...(selected ? [
      {
        id: "copy", label: "复制", shortcut: "⌘C",
        onSelect: async () => { if (await copyToClipboard(selected)) opts.onToast("已复制"); },
      },
      {
        id: "cut", label: "剪切", shortcut: "⌘X",
        onSelect: async () => {
          if (await copyToClipboard(selected)) opts.onDraft(`${draft.slice(0, start)}${draft.slice(end)}`);
        },
      },
    ] : []),
    {
      id: "select_all", label: "全选", shortcut: "⌘A", disabled: !draft,
      onSelect: () => { textarea.focus(); textarea.select(); },
    },
    { kind: "separator" },
    { id: "slash", label: "输入 / 命令", shortcut: "/", onSelect: () => opts.onInsertToken("/") },
    ...(opts.hasInstanceScope ? [
      { id: "at_file", label: "引用 @ 文件", shortcut: "@", onSelect: () => opts.onInsertToken("@") },
    ] : []),
    { id: "clear", label: "清空", disabled: !draft, onSelect: () => opts.onDraft("") },
  ];
}
