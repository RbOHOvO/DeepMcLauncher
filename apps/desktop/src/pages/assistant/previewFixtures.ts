/** 浏览器预览用的默认模型与工作区静态夹具。 */
import { previewModInspection } from "@/api/mockData";
import type { AiProfileSafeView, InstanceRecord } from "@/api/types";
import { SKILL_PRESETS, type McpServerView, type SkillRecord } from "./pluginTypes";
import type { SessionScope, SessionOpen, ToolDescriptor, Usage } from "./sessionTypes";

export const initialPreviewProfiles: [string, AiProfileSafeView][] = [
  ["preview", {
    id: "preview", name: "DeepSeek V4.1 Flash", role: "primary", model_id: "deepseek-flash",
    base_url: "https://api.deepseek.com/v1", reasoning_replay_policy: "preserve_across_turns_with_tools",
    context_window: 1_048_576, is_active: true, has_api_key: true,
  }],
  ["preview_local", {
    id: "preview_local", name: "Ollama 本地", role: "primary", model_id: "qwen3:8b",
    base_url: "http://localhost:11434/v1", reasoning_replay_policy: "auto",
    context_window: 32_768, is_active: false, has_api_key: false,
  }],
];

export const previewUsage: Usage = {
  total_tokens: 1840, prompt_tokens: 1420, completion_tokens: 420,
  cached_tokens: null, prompt_cache_hit_tokens: 1180, prompt_cache_miss_tokens: 240,
};

export const previewWorkspaceFiles = [
  "options.txt", "config/sodium-options.json", "config/iris.properties", "config/create-client.toml",
  "logs/latest.log", ".dmc/PROJECT.md",
];

const PREVIEW_TOOL_DEFS: readonly [string, string, "read_only" | "mutating"][] = [
  ["artifact.read", "分页读取当前会话的已脱敏工具产物", "read_only"],
  ["content.install", "从 Modrinth / CurseForge 一键安装整合包（自动建版补核心）、模组、资源包、光影包或数据包", "mutating"],
  ["content.list_versions", "列出 Modrinth / CurseForge 项目的兼容发布版本与文件 ID", "read_only"],
  ["content.search", "查询 Modrinth / CurseForge 市场和中文词典，核验模组、整合包、光影、资源包与数据包", "read_only"],
  ["crash.analyze", "分析本次运行的崩溃根因与嫌疑模组", "read_only"],
  ["goal.update", "追加目标和当前进度卡", "read_only"],
  ["instance.apply_clone", "提交选定的副本变更，等待界面确认", "mutating"],
  ["instance.clone", "创建默认禁用钩子且不带正式存档的隔离副本", "mutating"],
  ["instance.create", "创建新的独立游戏版本（含钩子脚本时强制 L2 确认）", "mutating"],
  ["instance.diff_clone", "比较副本与正式版本的模组和配置变更", "read_only"],
  ["instance.discard_clone", "清理用完的隔离副本", "mutating"],
  ["instance.get", "读取单个版本的完整配置（不含敏感凭据）", "read_only"],
  ["instance.list", "列出正式版本及游戏核心", "read_only"],
  ["instance.update", "更新版本配置（名称/分组/收藏/内存/窗口/Java/加载器；改钩子或自定义 Java 强制确认）", "mutating"],
  ["jar.inspect", "体检模组、套娃 JAR、前置缺失和加载顺序", "read_only"],
  ["launcher.invoke", "在统一安全门禁下调用 launcher.schema 允许的任意启动器指令", "mutating"],
  ["launcher.schema", "列出或查询所有受安全策略允许的启动器内置指令与精确参数 Schema", "read_only"],
  ["log.read", "读取一段已脱敏的游戏运行日志", "read_only"],
  ["mc.change_loader", "为已安装版本安装、切换或升级模组加载器（或退回原版）并补齐依赖", "mutating"],
  ["mc.install_instance", "下载并校验版本缺失的核心、依赖库、加载器与资源文件至共享池", "mutating"],
  ["mc.launch", "启动游戏，排错时使用隔离测试副本", "mutating"],
  ["mc.list_loader_versions", "查询指定 Minecraft 版本的可用模组加载器版本列表", "read_only"],
  ["mc.list_versions", "拉取 Minecraft 官方/镜像版本目录清单", "read_only"],
  ["mc.preflight", "离线检查版本配置、Java、模组与日志证据", "read_only"],
  ["mc.stop", "停止指定的游戏运行", "mutating"],
  ["mc.verify_instance", "全量 SHA-1 校验并自动修复版本核心、依赖库、加载器与资源文件", "mutating"],
  ["memory.save", "保存跨会话长期偏好记忆（ai_memory.md）或单版本笔记（.dmc/PROJECT.md）", "mutating"],
  ["mod.bisect", "在隔离副本中按依赖组二分排查模组", "mutating"],
  ["mod.install", "安装已核实兼容的 Modrinth / CurseForge 模组版本", "mutating"],
  ["mod.list", "列出模组和启停状态", "read_only"],
  ["mod.remove", "移除指定模组，正式版本的旧件进入回收区", "mutating"],
  ["mod.toggle", "启用或停用一个模组", "mutating"],
  ["web.fetch", "抓取并抽取指定公开网页的正文文本（已脱敏，自动拦截内网地址）", "read_only"],
  ["web.search", "检索公开网络上的 Minecraft 排错资料、模组文档与社区解决方案", "read_only"],
  ["workspace.edit", "在沙盒内替换唯一精确匹配的一段文本", "mutating"],
  ["workspace.read", "分页读取沙盒内文本", "read_only"],
  ["workspace.search", "在沙盒内搜索文本", "read_only"],
];

export const previewTools: ToolDescriptor[] = PREVIEW_TOOL_DEFS.map(([command, description, access_mode]) => ({
  command,
  tool_name: command.replace(".", "__"),
  description,
  access_mode,
}));

export const initialPreviewMcpServers: McpServerView[] = [
  {
    id: "context7",
    name: "Context7 模组文档",
    description: "检索 Fabric / NeoForge / 常用模组 API 最新官方文档片段",
    enabled: true,
    transport: { kind: "http", url: "https://mcp.context7.com/mcp", header_keys: ["CONTEXT7_API_KEY"] },
    read_only: true,
    discovered_tools: [
      {
        name: "resolve_library_id",
        description: "按名称解析模组或开发库对应的文档标识",
        input_schema: { type: "object", properties: { libraryName: { type: "string" } }, required: ["libraryName"] },
        read_only: true,
      },
      {
        name: "get_library_docs",
        description: "拉取指定版本 API 的精简参考文档",
        input_schema: { type: "object", properties: { libraryId: { type: "string" }, topic: { type: "string" } }, required: ["libraryId"] },
        read_only: true,
      },
    ],
    last_status: "connected",
    last_error: null,
    last_tested_at: Date.now() - 120_000,
    updated_at: Date.now() - 120_000,
    secret_keys: ["CONTEXT7_API_KEY"],
    has_secrets: true,
  },
];

export const initialPreviewSkills: SkillRecord[] = SKILL_PRESETS.slice(0, 1).map((p) => ({
  ...p,
  enabled: true,
  scope: { kind: "global" },
  updated_at: Date.now() - 180_000,
}));

export function buildPreviewSnapshot(scope: SessionScope, instances: InstanceRecord[]) {
  const host = { os: "macos", chip: "aarch64", memory_mib: 16384 };
  if (scope.kind === "instance") {
    const inst = instances.find((item) => item.id === scope.instance_id);
    const { summary, outer_jars, anomalies } = previewModInspection(scope.instance_id);
    const enabled = outer_jars.filter((jar) => jar.enabled).map((jar) => jar.source.file_name);
    const disabled_jars = outer_jars.filter((jar) => !jar.enabled).map((jar) => jar.source.file_name);
    return {
      host,
      initial_instance: inst ? {
        id: inst.id, name: inst.name, group: inst.group, mutation_rev: inst.mutation_rev,
        game: inst.game,
        runtime: {
          java_mode: inst.runtime.java_mode, memory_mode: inst.runtime.memory_mode,
          max_memory_mb: inst.runtime.max_memory_mb, window_width: inst.runtime.window_width,
          window_height: inst.runtime.window_height, fullscreen: inst.runtime.fullscreen,
        },
      } : null,
      instance_overview: {
        inspection: {
          summary: { ...summary, disabled_count: disabled_jars.length },
          compact_view: [
            `已启用模组 ${enabled.join("、") || "无"}`,
            ...anomalies.map(({ target_mod_id }) => `缺少前置 ${target_mod_id}`),
          ].join("\n"),
          disabled_jars,
        },
        workspace: {
          saves: { count: 2, names: ["主世界 · 工业纪元", "红石试验场"] },
          resourcepacks: { count: 1, names: ["Stay_True.zip"] },
          shaderpacks: { count: 1, names: ["ComplementaryReimagined.zip"] },
          config_files: { count: 3, names: ["create-client.toml", "iris.properties", "sodium-options.json"] },
          latest_log: { exists: true, size_bytes: 18432 },
          recent_crashes: [],
          snapshots_count: 1,
        },
      },
    };
  }
  return {
    host,
    installed_instances: {
      total_count: instances.length,
      instances: instances.map((item) => ({
        id: item.id, name: item.name, mc_version: item.game.mc_version,
        loader: item.game.loader, loader_version: item.game.loader_version,
      })),
    },
  };
}

export function previewFetchedModels(baseUrl: string) {
  const low = baseUrl.toLowerCase();
  if (/localhost|127\.0\.0\.1|ollama/.test(low)) {
    return [
      { id: "qwen3:8b", owned_by: "ollama", context_window: 32_768 },
      { id: "deepseek-r1:14b", owned_by: "ollama", context_window: 65_536 },
    ];
  }
  if (/openai\.com/.test(low)) {
    return [
      { id: "gpt-4.1", owned_by: "openai", context_window: 1_047_576 },
      { id: "gpt-4.1-mini", owned_by: "openai", context_window: 1_047_576 },
      { id: "o3", owned_by: "openai", context_window: 200_000 },
    ];
  }
  return [
    { id: "deepseek-flash", owned_by: "deepseek", context_window: 1_048_576 },
    { id: "deepseek-v4-pro", owned_by: "deepseek", context_window: 1_048_576 },
    { id: "deepseek-reasoner", owned_by: "deepseek", context_window: 131_072 },
    { id: "deepseek-chat", owned_by: "deepseek", context_window: 131_072 },
  ];
}

export function seedShowcase(showcase: SessionOpen) {
  const showcaseInspection = previewModInspection("01");
  const showcaseMissing = showcaseInspection.anomalies.map(({ target_mod_id }) => target_mod_id === "fabric-api" ? "Fabric API" : target_mod_id);
  showcase.events.push(
    { type: "user_input", turn_id: "t1", text: "检查一下当前版本的 Java 和模组依赖。", created_at: Date.now() - 60_000, attached_run_id: null },
    { type: "assistant_reasoning", turn_id: "t1", reasoning_content: "通过 jar.inspect 检查模组前置依赖，再核对 Java 21 兼容性。", duration_ms: 210, redacted: false, created_at: Date.now() - 59_000 },
    { type: "tool_call", turn_id: "t1", call_id: "c_init", call_index: 0, tool_name: "jar.inspect", arguments: { instance_id: "01" }, created_at: Date.now() - 58_000 },
    { type: "tool_result", turn_id: "t1", call_id: "c_init", call_index: 0, status: "OK", synthetic: false, content: showcaseInspection, artifact_id: null, created_at: Date.now() - 57_000 },
    {
      type: "assistant_text", turn_id: "t1", usage: previewUsage, created_at: Date.now() - 56_000,
      text: `- **Java**：已匹配 \`Java 21\`（满足 MC \`1.21.4\`）。\n- **模组**：${showcaseInspection.summary.active_mod_count} 个已启用模组，${showcaseMissing.length ? `发现 ${showcaseMissing.length} 项缺失前置（${showcaseMissing.join("、")}）` : "未发现缺失前置"}。`,
    },
  );
}

export function cleanSnippet(raw: string): string {
  return raw
    .split(/\r?\n/)
    .map((line) => line.trim().replace(/^#{1,6}\s+/, "").replace(/^>\s*/, "").replace(/^[-*+]\s+/, ""))
    .filter(Boolean)
    .join(" ")
    .replace(/\*\*|__|`/g, "")
    .replace(/\s+/g, " ")
    .trim();
}
