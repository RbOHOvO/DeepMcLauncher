/** 编辑技能的作用范围、表单字段或 SKILL.md 原文。 */
import type { FormEvent } from "react";
import { SwSelect, type SwOption } from "@/components/SwSelect";
import { switchEditorMode, type SkillEditorState } from "./skillEditorDraft";

interface SkillEditorFormProps {
  editor: SkillEditorState;
  scopeOptions: SwOption<string>[];
  formError: string;
  saving: boolean;
  onChange: (draft: SkillEditorState) => void;
  onSave: (event: FormEvent) => void;
  onCancel: () => void;
}

export function SkillEditorForm({ editor, scopeOptions, formError, saving, onChange, onSave, onCancel }: SkillEditorFormProps) {
  return <form className="pl-editor" onSubmit={onSave}>
    <div className="pl-editor-head">
      <strong>{editor.editingId ? `编辑 Skill · ${editor.editingId}` : "新建 Skill 技能"}</strong>
      <div className="pl-seg" role="radiogroup" aria-label="编辑模式">
        <button type="button" role="radio" aria-checked={editor.mode === "form"}
          className={editor.mode === "form" ? "sel" : ""}
          onClick={() => onChange(switchEditorMode(editor, "form"))}>表单编辑</button>
        <button type="button" role="radio" aria-checked={editor.mode === "markdown"}
          className={editor.mode === "markdown" ? "sel" : ""}
          onClick={() => onChange(switchEditorMode(editor, "markdown"))}>SKILL.md 原文</button>
      </div>
    </div>

    <div className="pl-form-grid">
      <div className="pl-field span-2">
        <span>适用范围</span>
        <SwSelect options={scopeOptions} value={editor.scopeValue} label="Skill 适用范围"
          onChange={(v) => onChange({ ...editor, scopeValue: v })} />
      </div>

      {editor.mode === "markdown" ? (
        <label className="pl-field span-2">
          <span>粘贴标准 SKILL.md（支持 YAML Frontmatter：`id` / `name` / `description` / `triggers`）</span>
          <textarea required rows={9} className="mono" value={editor.rawMd}
            onChange={(e) => onChange({ ...editor, rawMd: e.currentTarget.value })} />
        </label>
      ) : (
        <>
          <label className="pl-field">
            <span>技能名称</span>
            <input required maxLength={80} placeholder="例如：崩溃深度排错" value={editor.name}
              onChange={(e) => onChange({ ...editor, name: e.currentTarget.value })} />
          </label>
          <label className="pl-field">
            <span>标识 ID（可选）</span>
            <input maxLength={48} disabled={Boolean(editor.editingId)} className="mono"
              placeholder="留空按名称生成，如 crash-triage" value={editor.id}
              onChange={(e) => onChange({ ...editor, id: e.currentTarget.value })} />
          </label>
          <label className="pl-field">
            <span>一句话说明</span>
            <input maxLength={160} placeholder="告知助手何时采用此技能" value={editor.description}
              onChange={(e) => onChange({ ...editor, description: e.currentTarget.value })} />
          </label>
          <label className="pl-field">
            <span>触发关键词（逗号分隔）</span>
            <input placeholder="崩溃, Mixin, 冲突" value={editor.triggersText}
              onChange={(e) => onChange({ ...editor, triggersText: e.currentTarget.value })} />
          </label>
          <label className="pl-field span-2">
            <span>技能指令（支持 Markdown）</span>
            <textarea required rows={7} className="mono" placeholder="写明执行步骤、工具调用偏好与输出格式…"
              value={editor.instructions}
              onChange={(e) => onChange({ ...editor, instructions: e.currentTarget.value })} />
          </label>
        </>
      )}
    </div>

    {formError && <p className="notice bad pl-msg" role="alert">{formError}</p>}

    <div className="pl-editor-foot">
      <span className="micro">单条上限 16 KiB · 自动脱敏</span>
      <div className="pl-editor-right">
        <button type="button" className="btn pl-btn" onClick={onCancel}>取消</button>
        <button type="submit" className="cta pl-btn" disabled={saving}>
          {saving ? "保存中…" : "保存 Skill"}
        </button>
      </div>
    </div>
  </form>;
}
