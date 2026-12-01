/** 转换技能表单、SKILL.md 原文与保存参数，切换编辑模式时保留草稿。 */
import { exportSkillMd, formatSkillMdDraft, parseSkillMdDraft } from "../pluginActions";
import type { SkillRecord } from "../pluginTypes";
import type { SessionScope } from "../sessionTypes";

export interface SkillEditorState {
  mode: "form" | "markdown";
  editingId?: string;
  id: string;
  name: string;
  description: string;
  enabled: boolean;
  scopeValue: string;
  triggersText: string;
  instructions: string;
  rawMd: string;
}

export const GLOBAL_SCOPE = "global";
const encodeScope = (scope: SessionScope) =>
  scope.kind === "instance" ? `instance:${scope.instance_id}` : GLOBAL_SCOPE;
const decodeScope = (value: string): SessionScope =>
  value.startsWith("instance:")
    ? { kind: "instance", instance_id: value.slice("instance:".length) }
    : { kind: "global" };

const DEFAULT_RAW_SKILL_MD =
  "---\nid: my-skill\nname: 自定义排查规范\ndescription: 一句话描述适用场景\ntriggers: [排错, 日志]\n---\n\n1. 先读取关键日志再下结论。\n";

function splitTriggers(text: string): string[] {
  return text.split(/[,，\n]/).map((t) => t.trim()).filter(Boolean);
}

export function switchEditorMode(editor: SkillEditorState, nextMode: "form" | "markdown"): SkillEditorState {
  if (editor.mode === nextMode) return editor;
  if (nextMode === "markdown") {
    const hasFormContent = Boolean(
      editor.editingId || editor.id.trim() || editor.name.trim() || editor.description.trim()
      || editor.triggersText.trim() || editor.instructions.trim(),
    );
    const rawMd = hasFormContent
      ? formatSkillMdDraft({
        id: editor.editingId ?? editor.id,
        name: editor.name,
        description: editor.description,
        triggers: splitTriggers(editor.triggersText),
        instructions: editor.instructions,
      })
      : (editor.rawMd || DEFAULT_RAW_SKILL_MD);
    return { ...editor, mode: "markdown", rawMd };
  }
  const parsed = parseSkillMdDraft(editor.rawMd);
  return {
    ...editor,
    mode: "form",
    id: editor.editingId ?? parsed.id,
    name: parsed.name,
    description: parsed.description,
    triggersText: parsed.triggers.join(", "),
    instructions: parsed.instructions,
  };
}

export function blankEditor(mode: "form" | "markdown"): SkillEditorState {
  const initialRaw = mode === "markdown" ? DEFAULT_RAW_SKILL_MD : "";
  const parsed = mode === "markdown" ? parseSkillMdDraft(initialRaw) : undefined;
  return {
    mode,
    id: parsed?.id ?? "",
    name: parsed?.name ?? "",
    description: parsed?.description ?? "",
    enabled: true,
    scopeValue: GLOBAL_SCOPE,
    triggersText: parsed ? parsed.triggers.join(", ") : "",
    instructions: parsed?.instructions ?? "",
    rawMd: initialRaw,
  };
}

export function editorFromSkill(skill: SkillRecord): SkillEditorState {
  return {
    mode: "form",
    editingId: skill.id,
    id: skill.id,
    name: skill.name,
    description: skill.description,
    enabled: skill.enabled,
    scopeValue: encodeScope(skill.scope),
    triggersText: skill.triggers.join(", "),
    instructions: skill.instructions,
    rawMd: exportSkillMd(skill),
  };
}

export function skillSaveInput(editor: SkillEditorState) {
  const scope = decodeScope(editor.scopeValue);
  if (editor.mode === "markdown") {
    return {
      create_only: !editor.editingId,
      raw_skill_md: editor.rawMd,
      id: editor.editingId,
      enabled: editor.enabled,
      scope,
    };
  }
  return {
    create_only: !editor.editingId,
    id: editor.editingId ?? (editor.id.trim() || undefined),
    name: editor.name.trim(),
    description: editor.description.trim(),
    enabled: editor.enabled,
    scope,
    triggers: splitTriggers(editor.triggersText),
    instructions: editor.instructions,
  };
}
