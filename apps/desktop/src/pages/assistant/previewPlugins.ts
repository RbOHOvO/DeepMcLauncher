/** 浏览器预览用的 AI 插件中心（MCP 服务器 + Skills 技能）模拟运行时。 */
import { previewError } from "@/api/mockData";
import type { McpServerView, McpToolSpec, SkillRecord } from "./pluginTypes";
import { initialPreviewMcpServers, initialPreviewSkills, previewTools } from "./previewFixtures";
import type { SessionScope } from "./sessionTypes";

type Params = Record<string, unknown>;

const mcpStore = new Map<string, McpServerView>(
  initialPreviewMcpServers.map((s) => [s.id, structuredClone(s)]),
);
const skillStore = new Map<string, SkillRecord>(
  initialPreviewSkills.map((s) => [s.id, structuredClone(s)]),
);

function slugify(raw: string): string {
  const s = raw.trim().toLowerCase().replace(/[^a-z0-9_-]+/g, "-").replace(/^-+|-+$/g, "");
  return s || `item-${Date.now().toString(36)}`;
}

function sortByName<T extends { name: string; id: string }>(items: T[]): T[] {
  return [...items].sort((a, b) => a.name.localeCompare(b.name, "zh-CN") || a.id.localeCompare(b.id));
}

function parseSkillMdPreview(raw: string) {
  const clean = raw.replace(/\r\n/g, "\n").trim();
  const match = /^---\n([\s\S]*?)\n---\n?([\s\S]*)$/.exec(clean);
  const meta: Record<string, string> = {};
  let body = clean;
  if (match) {
    body = match[2].trim();
    for (const line of match[1].split("\n")) {
      const idx = line.indexOf(":");
      if (idx > 0) meta[line.slice(0, idx).trim().toLowerCase()] = line.slice(idx + 1).trim().replace(/^["']|["']$/g, "");
    }
  }
  const triggers = (meta.triggers ?? "")
    .replace(/^\[|\]$/g, "")
    .split(/[,，]/)
    .map((s) => s.trim().replace(/^["']|["']$/g, ""))
    .filter(Boolean);
  return {
    id: meta.id || slugify(meta.name || "custom-skill"),
    name: meta.name || "自定义技能",
    description: meta.description || "",
    triggers,
    instructions: body || clean,
  };
}

/** 处理浏览器预览模式下的全部 8 条插件中心命令；非插件命令返回 undefined。 */
export function tryPreviewPluginCall(command: string, p: Params): unknown | undefined {
  switch (command) {
    case "ai.plugins_get":
      return {
        builtin_tools: previewTools,
        mcp_servers: sortByName([...mcpStore.values()]),
        skills: sortByName([...skillStore.values()]),
      };
    case "ai.mcp_upsert": {
      const name = String(p.name ?? "").trim();
      if (!name) throw previewError("INVALID_PARAMS", "MCP 服务器名称不能为空。");
      const id = slugify(typeof p.id === "string" && p.id.trim() ? p.id : name);
      const prev = mcpStore.get(id);
      if (p.create_only === true && prev) throw previewError("CONFLICT", "MCP 服务器 ID 已存在。");
      const rawEntries = Array.isArray(p.secret_entries) ? p.secret_entries : undefined;
      const secretKeys = rawEntries
        ? rawEntries
          .map((item) => (item && typeof item === "object" && "key" in item ? String((item as { key: unknown }).key).trim() : ""))
          .filter(Boolean)
        : (prev?.secret_keys ?? []);
      const rawT = p.transport as { kind?: string; url?: string; command?: string; args?: string[] } | undefined;
      if (!rawT || (rawT.kind !== "http" && rawT.kind !== "stdio")) {
        throw previewError("INVALID_PARAMS", "请选择 HTTP 或 Stdio 传输方式。");
      }
      const transport = rawT.kind === "http"
        ? { kind: "http" as const, url: String(rawT.url ?? "").trim(), header_keys: secretKeys }
        : {
          kind: "stdio" as const,
          command: String(rawT.command ?? "").trim(),
          args: Array.isArray(rawT.args) ? rawT.args.map(String) : [],
          env_keys: secretKeys,
        };
      const saved: McpServerView = {
        id,
        name,
        description: String(p.description ?? "").trim(),
        enabled: p.enabled !== false,
        transport,
        read_only: p.read_only === true,
        discovered_tools: prev?.discovered_tools ?? [],
        last_status: prev?.last_status ?? null,
        last_error: null,
        last_tested_at: prev?.last_tested_at ?? null,
        updated_at: Date.now(),
        secret_keys: secretKeys,
        has_secrets: secretKeys.length > 0,
      };
      mcpStore.set(id, saved);
      return structuredClone(saved);
    }
    case "ai.mcp_delete": {
      const id = String(p.id ?? "");
      return { id, deleted: mcpStore.delete(id) };
    }
    case "ai.mcp_toggle": {
      const id = String(p.id ?? "");
      const item = mcpStore.get(id);
      if (!item) throw previewError("NOT_FOUND", `未找到 MCP 服务器「${id}」。`);
      item.enabled = Boolean(p.enabled);
      item.updated_at = Date.now();
      return structuredClone(item);
    }
    case "ai.mcp_test": {
      const id = typeof p.id === "string" ? p.id : "";
      const saved = id ? mcpStore.get(id) : undefined;
      const tools: McpToolSpec[] = saved?.discovered_tools.length
        ? saved.discovered_tools
        : [
          { name: "resolve_library", description: "解析模组或开发库文档标识", input_schema: { type: "object", properties: { name: { type: "string" } } }, read_only: true },
          { name: "query_docs", description: "检索最新 API 与变更说明", input_schema: { type: "object", properties: { query: { type: "string" } } }, read_only: true },
        ];
      if (saved) {
        saved.discovered_tools = tools;
        saved.last_status = "connected";
        saved.last_error = null;
        saved.last_tested_at = Date.now();
        saved.updated_at = Date.now();
      }
      return {
        ok: true,
        latency_ms: 42,
        server_name: saved?.name ?? "MCP Preview",
        protocol_version: "2025-03-26",
        tools,
        message: `已连接 ${saved?.name ?? "MCP 服务"}，同步 ${tools.length} 个工具（42 ms）`,
        server: saved ? structuredClone(saved) : null,
      };
    }
    case "ai.skill_upsert": {
      const rawMd = typeof p.raw_skill_md === "string" && p.raw_skill_md.trim() ? p.raw_skill_md : undefined;
      const parsed = rawMd ? parseSkillMdPreview(rawMd) : undefined;
      const name = (typeof p.name === "string" && p.name.trim()) ? p.name.trim() : (parsed?.name ?? "");
      const instructions = parsed?.instructions ?? String(p.instructions ?? "").trim();
      if (!name || !instructions) throw previewError("INVALID_PARAMS", "Skill 名称与指令正文不能为空。");
      const id = slugify(typeof p.id === "string" && p.id.trim() ? p.id : (parsed?.id ?? name));
      const scope = (p.scope && typeof p.scope === "object" ? p.scope : { kind: "global" }) as SessionScope;
      if (p.create_only === true && skillStore.has(id)) throw previewError("CONFLICT", "技能 ID 已存在。");
      const saved: SkillRecord = {
        id,
        name,
        description: (typeof p.description === "string" && p.description.trim())
          ? p.description.trim() : (parsed?.description ?? ""),
        enabled: p.enabled !== false,
        scope,
        triggers: Array.isArray(p.triggers) ? p.triggers.map(String) : (parsed?.triggers ?? []),
        instructions,
        updated_at: Date.now(),
      };
      skillStore.set(id, saved);
      return structuredClone(saved);
    }
    case "ai.skill_delete": {
      const id = String(p.id ?? "");
      return { id, deleted: skillStore.delete(id) };
    }
    case "ai.skill_toggle": {
      const id = String(p.id ?? "");
      const item = skillStore.get(id);
      if (!item) throw previewError("NOT_FOUND", `未找到 Skill「${id}」。`);
      item.enabled = Boolean(p.enabled);
      item.updated_at = Date.now();
      return structuredClone(item);
    }
    default:
      return undefined;
  }
}
