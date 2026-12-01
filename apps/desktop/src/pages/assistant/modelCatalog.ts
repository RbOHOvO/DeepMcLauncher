/** 预置模型档案与常见模型的最大上下文窗口映射（DeepSeek 默认 V4.1 Flash / deepseek-flash · 1M 上下文）。 */
import type { ReasoningReplayPolicy } from "@/api/types";

export interface ProviderPreset {
  key: string;
  defaultName: string;
  desc: string;
  base_url: string;
  model_id: string;
  context_window: number;
  reasoning_replay_policy: ReasoningReplayPolicy;
}

/** DeepSeek-V4.1-Flash 官方 1M 上下文精确长度（1,048,576 tokens）。 */
export const DEFAULT_CONTEXT_WINDOW = 1_048_576;

export const PROVIDER_PRESETS: readonly ProviderPreset[] = [
  {
    key: "DeepSeek",
    defaultName: "DeepSeek V4.1 Flash",
    desc: "V4.1 Flash（deepseek-flash）· 1M 上下文",
    base_url: "https://api.deepseek.com/v1",
    model_id: "deepseek-flash",
    context_window: 1_048_576,
    reasoning_replay_policy: "preserve_across_turns_with_tools",
  },
  {
    key: "OpenAI",
    defaultName: "OpenAI",
    desc: "OpenAI 兼容 · 1M 最大上下文",
    base_url: "https://api.openai.com/v1",
    model_id: "gpt-4.1",
    context_window: 1_047_576,
    reasoning_replay_policy: "auto",
  },
  {
    key: "Ollama",
    defaultName: "Ollama",
    desc: "本机模型 · 32K 原生最大上下文",
    base_url: "http://localhost:11434/v1",
    model_id: "qwen3:8b",
    context_window: 32_768,
    reasoning_replay_policy: "auto",
  },
];

const MODEL_MAX_CONTEXT: readonly [RegExp, number][] = [
  [/^deepseek-(?:flash|v4(?:\.\d+)?)/i, 1_048_576],
  [/^deepseek-(?:reasoner|chat|v3)/i, 131_072],
  [/deepseek-r1/i, 131_072],
  [/^gpt-4\.1/i, 1_047_576],
  [/^gpt-5/i, 400_000],
  [/^(?:o1|o3|o4|claude-)/i, 200_000],
  [/^gpt-4o/i, 128_000],
  [/^gemini-(?:2|3|1\.5-pro)/i, 1_048_576],
  [/qwen3-coder|qwen3-235b|kimi-k2/i, 262_144],
  [/qwen3/i, 32_768],
  [/qwen2\.5|llama3\.[123]|gemma3|glm-4|moonshot/i, 131_072],
];

/** 按模型标识推断其官方最大上下文窗口（Tokens），未命中时返回 null。 */
export function inferMaxContextWindow(modelId: string): number | null {
  const clean = modelId.trim().replace(/^[^/]+\//, "");
  if (!clean) return null;
  for (const [pattern, limit] of MODEL_MAX_CONTEXT) {
    if (pattern.test(clean)) return limit;
  }
  return null;
}
