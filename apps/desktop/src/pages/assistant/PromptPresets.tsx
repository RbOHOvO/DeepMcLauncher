/** 提供内置斜杠提示词、一键填入和本机自定义预设。 */
import { useState, type FormEvent } from "react";

interface Preset { name: string; command: string; prompt: string }
const builtin: Preset[] = [
  { name: "崩报排查", command: "/crash", prompt: "请读取最近的崩溃日志，分析崩溃原因并给出排查步骤。" },
  { name: "模组冲突体检", command: "/conflict", prompt: "请体检当前版本的模组和嵌套依赖，列出冲突及各自的处理方案。" },
  { name: "帧率与内存优化", command: "/perf", prompt: "请检查当前版本的 Java、内存与优化模组配置，给出帧率优化建议。" },
  { name: "整合包构筑", command: "/pack", prompt: "请拟定整合包蓝图，列出 Minecraft 版本、加载器、关键模组和验证方式。" },
  { name: "升级迁移", command: "/migrate", prompt: "请拟定升级迁移方案，检查模组兼容性、存档保护和回退路径。" },
];
const presetKey = "dmc.assistant.presets.v1";

function readCustom(): Preset[] {
  try {
    const items: unknown = JSON.parse(localStorage.getItem(presetKey) ?? "[]");
    if (!Array.isArray(items)) return [];
    return items.filter((item: unknown): item is Preset => typeof item === "object" && item !== null
      && "name" in item && typeof item.name === "string" && "command" in item && typeof item.command === "string"
      && "prompt" in item && typeof item.prompt === "string");
  } catch { return []; }
}

export function expandPreset(text: string) {
  const [command, ...rest] = text.split(/\s+/);
  const preset = [...builtin, ...readCustom()].find((item) => item.command === command.toLowerCase());
  return preset ? [preset.prompt, rest.join(" ")].filter(Boolean).join("\n\n") : text;
}

export function PromptPresets({ disabled, onChoose }: { disabled: boolean; onChoose: (value: string) => void }) {
  const [custom, setCustom] = useState(readCustom);
  const [editing, setEditing] = useState(false);
  const [error, setError] = useState("");
  const presets = [...builtin, ...custom];

  function save(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const data = new FormData(event.currentTarget);
    const name = String(data.get("name") ?? "").trim();
    const command = String(data.get("command") ?? "").trim().toLowerCase();
    const prompt = String(data.get("prompt") ?? "").trim();
    if (!name || !prompt || !/^\/[a-z0-9_-]+$/.test(command) || presets.some((item) => item.command === command)) {
      setError("请输入名称、提示词和未使用的斜杠指令。");
      return;
    }
    const next = [...custom, { name, command, prompt }];
    try { localStorage.setItem(presetKey, JSON.stringify(next)); }
    catch { setError("无法保存预设，请检查本地存储。"); return; }
    setCustom(next);
    setEditing(false);
    setError("");
  }

  return <>
    {editing && <form className="a-preset-editor" onSubmit={save}>
      <div className="a-preset-editor-row">
        <input required name="name" maxLength={40} aria-label="预设名称" placeholder="预设名称" />
        <input required name="command" maxLength={32} aria-label="预设指令" placeholder="/custom" />
      </div>
      <textarea required name="prompt" maxLength={2000} aria-label="预设提示词" placeholder="填写本地提示词模板" />
      <div className="bar"><small role="status">{error}</small>
        <button type="submit" className="btn" disabled={disabled}>保存预设</button></div>
    </form>}
    <div className="a-preset-bar" aria-label="提示词预设">
      <span className="micro">预设</span>
      {presets.map(({ name, command, prompt }) => <button key={command} type="button" className="a-preset-chip"
        title={prompt} disabled={disabled} onClick={() => onChoose(prompt)}>{name} <code>{command}</code></button>)}
      <button type="button" className="a-preset-chip" onClick={() => setEditing(!editing)} aria-expanded={editing}
        disabled={disabled}>{editing ? "收起编辑" : "＋ 自定义预设"}</button>
    </div>
  </>;
}
