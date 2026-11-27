/** 读取项目会话，维护本地标签，并导出脱敏日记中的 Markdown 对话。 */
import { dmcCall } from "@/api/dmc";
import type { SessionLabel, SessionOpen, SessionScope, SessionSummary } from "./sessionTypes";
import { sessionKey } from "./sessionTypes";

const labelsKey = "dmc.assistant.session-labels.v1";
export const launcherSessionPrefix = "launcher_";

export function readLabels(): Record<string, SessionLabel> {
  try {
    const value: unknown = JSON.parse(localStorage.getItem(labelsKey) ?? "{}");
    if (typeof value !== "object" || value === null) return {};
    return Object.fromEntries(Object.entries(value).flatMap(([key, entry]: [string, unknown]) => {
      if (typeof entry !== "object" || entry === null) return [];
      const label: SessionLabel = {
        title: "title" in entry && typeof entry.title === "string" ? entry.title : undefined,
        pinned: "pinned" in entry && entry.pinned === true,
        archived: "archived" in entry && entry.archived === true,
      };
      return [[key, label]];
    }));
  } catch { return {}; }
}

export function writeLabels(labels: Record<string, SessionLabel>) {
  try { localStorage.setItem(labelsKey, JSON.stringify(labels)); } catch { /* 当前页面仍保留标签。 */ }
}

export function summaryKey(summary: SessionSummary) {
  return sessionKey(summary.scope, summary.session_id);
}

export function sessionTitle(summary: SessionSummary, label?: SessionLabel) {
  return label?.title ?? summary.last_user_preview?.trim() ?? "新会话";
}

export function openSession(scope: SessionScope, session_id?: string) {
  return dmcCall<SessionOpen>("ai.session_open", { scope, session_id });
}

export async function listSessions(scopes: SessionScope[]) {
  const results = await Promise.allSettled(scopes.map((scope) =>
    dmcCall<{ sessions: SessionSummary[] }>("ai.session_list", { scope })));
  return {
    sessions: results.flatMap((result) => result.status === "fulfilled" ? result.value.sessions : []),
    error: results.find((result) => result.status === "rejected")?.reason as unknown,
  };
}

export function exportMarkdown(session: SessionOpen, title: string) {
  const body = session.events.flatMap((event) => {
    switch (event.type) {
      case "user_input": return [`## 玩家\n\n${event.text}`];
      case "assistant_text": return event.text ? [`## DeepMinecraft 助手\n\n${event.text}`] : [];
      case "assistant_reasoning": return event.reasoning_content ? [`### 思考链\n\n${event.reasoning_content}`] : [];
      case "tool_call": return [`- 工具 \`${event.tool_name}\``];
      case "tool_result": return [`- 结账 \`${event.status}\`${event.artifact_id ? ` · 产物 \`${event.artifact_id}\`` : ""}`];
      default: return [];
    }
  });
  const url = URL.createObjectURL(new Blob([[`# ${title.replace(/[\r\n]+/g, " ")}`, ...body].join("\n\n")], {
    type: "text/markdown;charset=utf-8",
  }));
  const link = document.createElement("a");
  link.href = url;
  link.download = `${title.replace(/[\\/:*?"<>|\r\n]/g, "-").slice(0, 75) || "DeepMinecraft 会话"}.md`;
  document.body.append(link);
  link.click();
  link.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}
