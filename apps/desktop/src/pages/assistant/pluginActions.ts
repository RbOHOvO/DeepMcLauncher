/** 封装 AI 插件中心（MCP / Skills / 内置工具）指令与 0ms 共享缓存同步。 */
import { dmcCall, toDmcError } from "@/api/dmc";
import { aiPluginsKey, peekCached, setCached } from "@/state/dataCache";
import type {
  McpServerView, McpTestOutcome, McpTransportInput, PluginsSnapshot, SecretEntryInput, SkillRecord,
} from "./pluginTypes";
import type { SessionScope } from "./sessionTypes";

export function fetchPlugins(): Promise<PluginsSnapshot> {
  return dmcCall<PluginsSnapshot>("ai.plugins_get");
}

function patchPluginsCache(updater: (prev: PluginsSnapshot) => PluginsSnapshot) {
  const current = peekCached<PluginsSnapshot>(aiPluginsKey());
  if (!current) return;
  setCached(aiPluginsKey(), updater(current));
}

async function upsertPlugin<T>(command: string, input: Record<string, unknown>, label: string): Promise<T> {
  try {
    return await dmcCall<T>(command, input);
  } catch (failure) {
    const error = toDmcError(failure);
    if (input.create_only && error.code === "CONFLICT") {
      throw { ...error, message: `${label} ID 已占用，请换一个 ID，或从列表打开现有配置进行编辑。` };
    }
    throw error;
  }
}

function sortByName<T extends { name: string; id: string }>(items: T[]): T[] {
  return [...items].sort((a, b) => a.name.localeCompare(b.name, "zh-CN") || a.id.localeCompare(b.id));
}

export async function upsertMcpServer(input: {
  id?: string;
  create_only: boolean;
  name: string;
  description: string;
  enabled: boolean;
  transport: McpTransportInput;
  read_only: boolean;
  secret_entries?: SecretEntryInput[];
}): Promise<McpServerView> {
  const saved = await upsertPlugin<McpServerView>("ai.mcp_upsert", input, "MCP 服务器");
  patchPluginsCache((prev) => ({
    ...prev,
    mcp_servers: sortByName([
      ...prev.mcp_servers.filter((item) => item.id !== saved.id),
      saved,
    ]),
  }));
  return saved;
}

export async function toggleMcpServer(id: string, enabled: boolean): Promise<McpServerView> {
  const saved = await dmcCall<McpServerView>("ai.mcp_toggle", { id, enabled });
  patchPluginsCache((prev) => ({
    ...prev,
    mcp_servers: prev.mcp_servers.map((item) => (item.id === saved.id ? saved : item)),
  }));
  return saved;
}

export async function deleteMcpServer(id: string): Promise<void> {
  await dmcCall<{ id: string; deleted: boolean }>("ai.mcp_delete", { id });
  patchPluginsCache((prev) => ({
    ...prev,
    mcp_servers: prev.mcp_servers.filter((item) => item.id !== id),
  }));
}

export async function testMcpServer(input: {
  id?: string;
  transport?: McpTransportInput;
  secret_entries?: SecretEntryInput[];
}): Promise<McpTestOutcome> {
  const res = await dmcCall<McpTestOutcome>("ai.mcp_test", input);
  if (res.server) {
    const updated = res.server;
    patchPluginsCache((prev) => ({
      ...prev,
      mcp_servers: prev.mcp_servers.map((item) => (item.id === updated.id ? updated : item)),
    }));
  }
  return res;
}

export async function upsertSkill(input: {
  create_only: boolean;
  raw_skill_md?: string;
  id?: string;
  name?: string;
  description?: string;
  enabled: boolean;
  scope: SessionScope;
  triggers?: string[];
  instructions?: string;
}): Promise<SkillRecord> {
  const saved = await upsertPlugin<SkillRecord>("ai.skill_upsert", input, "技能");
  patchPluginsCache((prev) => ({
    ...prev,
    skills: sortByName([
      ...prev.skills.filter((item) => item.id !== saved.id),
      saved,
    ]),
  }));
  return saved;
}

export async function toggleSkill(id: string, enabled: boolean): Promise<SkillRecord> {
  const saved = await dmcCall<SkillRecord>("ai.skill_toggle", { id, enabled });
  patchPluginsCache((prev) => ({
    ...prev,
    skills: prev.skills.map((item) => (item.id === saved.id ? saved : item)),
  }));
  return saved;
}

export async function deleteSkill(id: string): Promise<void> {
  await dmcCall<{ id: string; deleted: boolean }>("ai.skill_delete", { id });
  patchPluginsCache((prev) => ({
    ...prev,
    skills: prev.skills.filter((item) => item.id !== id),
  }));
}

function yamlValue(s: string): string {
  return /[:#"'[\],\n]/.test(s) ? JSON.stringify(s) : s;
}

export interface SkillMdDraft {
  id: string;
  name: string;
  description: string;
  triggers: string[];
  instructions: string;
}

function unquoteYaml(raw: string): string {
  const s = raw.trim();
  if (s.length >= 2 && s.startsWith('"') && s.endsWith('"')) {
    try { return String(JSON.parse(s)); } catch { return s.slice(1, -1); }
  }
  if (s.length >= 2 && s.startsWith("'") && s.endsWith("'")) return s.slice(1, -1);
  return s;
}

function parseInlineYamlList(val: string): string[] {
  const trimmed = val.trim();
  const inner = trimmed.startsWith("[") && trimmed.endsWith("]") ? trimmed.slice(1, -1) : trimmed;
  return inner.split(/[,，]/).map(unquoteYaml).filter(Boolean);
}

/** 将表单草稿序列化为标准 SKILL.md（用于表单与原文视图切换同步）。 */
export function formatSkillMdDraft(draft: SkillMdDraft): string {
  const lines = ["---"];
  if (draft.id.trim()) lines.push(`id: ${yamlValue(draft.id.trim())}`);
  if (draft.name.trim()) lines.push(`name: ${yamlValue(draft.name.trim())}`);
  if (draft.description.trim()) lines.push(`description: ${yamlValue(draft.description.trim())}`);
  if (draft.triggers.length > 0) {
    lines.push(`triggers: [${draft.triggers.map(yamlValue).join(", ")}]`);
  }
  lines.push("---", "");
  const body = draft.instructions.trim();
  if (body) lines.push(body);
  lines.push("");
  return lines.join("\n");
}

/** 解析 SKILL.md 的 YAML Frontmatter 与正文（用于原文与表单视图切换同步）。 */
export function parseSkillMdDraft(raw: string): SkillMdDraft {
  const normalized = raw.replace(/\r\n?/g, "\n").trim();
  let frontmatter: string | null = null;
  let body = normalized;
  if (normalized.startsWith("---\n")) {
    const rest = normalized.slice(4);
    const closeIdx = rest.indexOf("\n---");
    if (closeIdx !== -1) {
      frontmatter = rest.slice(0, closeIdx);
      const after = rest.slice(closeIdx + 4);
      body = after.startsWith("\n") ? after.slice(1) : after;
    }
  }
  let id = "";
  let name = "";
  let description = "";
  const triggers: string[] = [];
  if (frontmatter !== null) {
    let inTriggers = false;
    for (const line of frontmatter.split("\n")) {
      const l = line.trim();
      if (!l || l.startsWith("#")) continue;
      if (inTriggers) {
        if (l.startsWith("- ")) {
          const item = unquoteYaml(l.slice(2));
          if (item) triggers.push(item);
          continue;
        }
        inTriggers = false;
      }
      const colon = l.indexOf(":");
      if (colon === -1) continue;
      const key = l.slice(0, colon).trim().toLowerCase();
      const val = l.slice(colon + 1).trim();
      if (key === "id" || key === "slug") id = unquoteYaml(val);
      else if (key === "name" || key === "title") name = unquoteYaml(val);
      else if (key === "description" || key === "desc") description = unquoteYaml(val);
      else if (key === "triggers" || key === "tags") {
        if (!val) inTriggers = true;
        else triggers.push(...parseInlineYamlList(val));
      }
    }
  }
  return { id, name, description, triggers, instructions: body.trim() };
}

export function exportSkillMd(skill: SkillRecord): string {
  return formatSkillMdDraft({
    id: skill.id,
    name: skill.name,
    description: skill.description,
    triggers: skill.triggers,
    instructions: skill.instructions,
  });
}
