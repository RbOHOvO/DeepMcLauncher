/** AI 插件中心（MCP 服务器 + Skills 技能 + 内置工具）契约与官方预设模板。 */
import type { SessionScope, ToolDescriptor } from "./sessionTypes";

export type McpTransport =
  | { kind: "http"; url: string; header_keys: string[] }
  | { kind: "stdio"; command: string; args: string[]; env_keys: string[] };

export type McpTransportInput =
  | { kind: "http"; url: string }
  | { kind: "stdio"; command: string; args: string[] };

export interface McpToolSpec {
  name: string;
  description: string;
  input_schema: unknown;
  read_only: boolean;
}

export interface McpServerView {
  id: string;
  name: string;
  description: string;
  enabled: boolean;
  transport: McpTransport;
  read_only: boolean;
  discovered_tools: McpToolSpec[];
  last_status: "connected" | "error" | null;
  last_error: string | null;
  last_tested_at: number | null;
  updated_at: number;
  secret_keys: string[];
  has_secrets: boolean;
}

export interface McpTestOutcome {
  ok: boolean;
  latency_ms: number;
  server_name: string | null;
  protocol_version: string | null;
  tools: McpToolSpec[];
  message: string;
  server?: McpServerView | null;
}

export interface SecretEntryInput {
  key: string;
  value?: string | null;
}

export interface SkillRecord {
  id: string;
  name: string;
  description: string;
  enabled: boolean;
  scope: SessionScope;
  triggers: string[];
  instructions: string;
  updated_at: number;
}

export interface PluginsSnapshot {
  builtin_tools: ToolDescriptor[];
  mcp_servers: McpServerView[];
  skills: SkillRecord[];
}

export interface SkillPreset {
  id: string;
  name: string;
  description: string;
  triggers: string[];
  instructions: string;
}

export interface McpPreset {
  label: string;
  id: string;
  name: string;
  description: string;
  read_only: boolean;
  transport: McpTransportInput;
  secretKeys: string[];
}

export const MCP_PRESETS: readonly McpPreset[] = [
  {
    label: "Context7 文档",
    id: "context7",
    name: "Context7 开发文档",
    description: "查询 Fabric / NeoForge / 模组 API 的最新官方文档片段",
    read_only: true,
    transport: { kind: "http", url: "https://mcp.context7.com/mcp" },
    secretKeys: ["CONTEXT7_API_KEY"],
  },
  {
    label: "本地 Stdio MCP",
    id: "local-mcp",
    name: "本地 Stdio 工具服务",
    description: "通过 npx / uvx 启动本机 MCP 服务（环境变量加密存储）",
    read_only: false,
    transport: { kind: "stdio", command: "npx", args: ["-y", "@modelcontextprotocol/server-everything"] },
    secretKeys: [],
  },
];

export const SKILL_PRESETS: readonly SkillPreset[] = [
  {
    id: "mc-crash-triage",
    name: "崩溃深度排错",
    description: "按日志证据链定位 Mixin / 依赖冲突，先在隔离副本试启动再应用修改",
    triggers: ["崩溃", "闪退", "crash", "Mixin"],
    instructions: [
      "排错遵循严格证据链：",
      "1. 优先调用 `crash.analyze` 与 `jar.inspect` 核实缺失前置、版本冲突与崩溃堆栈，禁止凭猜测禁模组。",
      "2. 需要改配置或开关模组时，优先创建隔离副本（`instance.clone`）并在副本内执行修改与试启动（`mc.launch`）。",
      "3. 确认副本试跑稳定后，再通过 `instance.apply_clone` 提请玩家勾选应用。",
      "4. 输出结论时直接列出：根因模组、关键堆栈线索、验证结果。",
    ].join("\n"),
  },
  {
    id: "mc-perf-tuning",
    name: "帧率与光影调优",
    description: "结合已装 Sodium / Iris / Lithium 等优化模组与硬件摘要给出精准调参方案",
    triggers: ["卡顿", "掉帧", "FPS", "光影", "优化"],
    instructions: [
      "优化游戏性能时遵循以下步骤：",
      "1. 先检查 `jar.inspect` 与 `config/` 下的渲染与内存配置（如 `options.txt`、`sodium-options.json`、`iris.properties`）。",
      "2. 避免同时安装相互冲突的渲染引擎（如 OptiFine 与 Sodium/Embeddium）。",
      "3. 根据宿主机内存给出合理的 JVM 上限建议（通常 4–8 GiB，避免过大导致 GC 停顿）。",
      "4. 给出按收益排序的具体修改项，等待确认后再执行 `workspace.edit`。",
    ].join("\n"),
  },
  {
    id: "mc-pack-audit",
    name: "整合包瘦身与审计",
    description: "识别重复功能模组、残余禁用件与潜在兼容隐患，输出精简清单",
    triggers: ["瘦身", "精简", "整合包", "重复模组", "审计"],
    instructions: [
      "审计模组列表时：",
      "1. 调用 `mod.list` 与 `jar.inspect` 全面盘点已启用与已停用 JAR，特别留意内嵌 Jar-in-Jar 冲突。",
      "2. 将模组按「核心前置 / 性能优化 / 内容玩法 / 客户端视觉」分组，标出重复或冗余项。",
      "3. 清理旧模组前确认未破坏前置依赖，所有正式版本移除均走可回滚回收区流程。",
    ].join("\n"),
  },
];
