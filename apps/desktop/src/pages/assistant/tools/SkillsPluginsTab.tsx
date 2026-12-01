/** 管理技能列表、推荐模板、启停状态和 SKILL.md 导入导出。 */
import { useMemo, useState, type FormEvent } from "react";
import { toDmcError } from "@/api/dmc";
import type { InstanceRecord } from "@/api/types";
import { SkillEditorForm } from "./SkillEditorForm";
import { blankEditor, editorFromSkill, GLOBAL_SCOPE, skillSaveInput, type SkillEditorState } from "./skillEditorDraft";
import { copyToClipboard } from "../assistantMenus";
import { deleteSkill, exportSkillMd, toggleSkill, upsertSkill } from "../pluginActions";
import { SKILL_PRESETS, type SkillPreset, type SkillRecord } from "../pluginTypes";
import type { SessionScope } from "../sessionTypes";

export function SkillsPluginsTab({
  skills, instances, onToast,
}: {
  skills: SkillRecord[];
  instances: InstanceRecord[];
  onToast: (msg: string) => void;
}) {
  const [query, setQuery] = useState("");
  const [editor, setEditor] = useState<SkillEditorState | null>(null);
  const [saving, setSaving] = useState(false);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [formError, setFormError] = useState("");
  const [confirmDelete, setConfirmDelete] = useState("");

  const scopeOptions = useMemo(() => [
    { value: GLOBAL_SCOPE, label: "全局生效（所有会话）" },
    ...instances.map((inst) => ({
      value: `instance:${inst.id}`,
      label: `仅限版本：${inst.name}（MC ${inst.game.mc_version}）`,
    })),
  ], [instances]);

  const installedIds = useMemo(() => new Set(skills.map((s) => s.id)), [skills]);
  const availablePresets = SKILL_PRESETS.filter((p) => !installedIds.has(p.id));

  const q = query.trim().toLowerCase();
  const visible = skills.filter((s) => {
    if (!q) return true;
    return s.name.toLowerCase().includes(q)
      || s.id.toLowerCase().includes(q)
      || s.description.toLowerCase().includes(q)
      || s.triggers.some((t) => t.toLowerCase().includes(q));
  });

  function scopeLabel(scope: SessionScope): string {
    if (scope.kind === "global") return "全局";
    const found = instances.find((i) => i.id === scope.instance_id);
    return found ? `版本 · ${found.name}` : `版本 · ${scope.instance_id}`;
  }

  async function installPreset(preset: SkillPreset) {
    if (busyId) return;
    setBusyId(preset.id);
    try {
      await upsertSkill({
        id: preset.id,
        create_only: true,
        name: preset.name,
        description: preset.description,
        enabled: true,
        scope: { kind: "global" },
        triggers: preset.triggers,
        instructions: preset.instructions,
      });
      onToast(`已添加技能「${preset.name}」`);
    } catch (failure) {
      onToast(toDmcError(failure).message);
    } finally {
      setBusyId(null);
    }
  }

  async function handleSave(event: FormEvent) {
    event.preventDefault();
    if (!editor || saving) return;
    setSaving(true);
    setFormError("");
    try {
      const saved = await upsertSkill(skillSaveInput(editor));
      setEditor(null);
      onToast(`已保存 Skill「${saved.name}」`);
    } catch (failure) {
      setFormError(toDmcError(failure).message);
    } finally {
      setSaving(false);
    }
  }

  async function handleToggle(skill: SkillRecord) {
    if (busyId) return;
    setBusyId(skill.id);
    try {
      await toggleSkill(skill.id, !skill.enabled);
      onToast(!skill.enabled ? `已启用「${skill.name}」` : `已停用「${skill.name}」`);
    } catch (failure) {
      onToast(toDmcError(failure).message);
    } finally {
      setBusyId(null);
    }
  }

  async function handleDelete(skill: SkillRecord) {
    if (busyId) return;
    setBusyId(skill.id);
    try {
      await deleteSkill(skill.id);
      setConfirmDelete("");
      onToast(`已删除 Skill「${skill.name}」`);
    } catch (failure) {
      onToast(toDmcError(failure).message);
    } finally {
      setBusyId(null);
    }
  }

  return <div className="pl-pane">
    <div className="pl-toolbar">
      <input type="search" className="pl-search" aria-label="筛选 Skills" placeholder="搜索 Skill 名称、标签或描述…"
        value={query} onChange={(e) => setQuery(e.currentTarget.value)} />
      <div className="pl-toolbar-acts">
        <button type="button" className="btn pl-btn" onClick={() => { setFormError(""); setEditor(blankEditor("markdown")); }}>
          导入 SKILL.md
        </button>
        <button type="button" className="cta pl-btn" onClick={() => { setFormError(""); setEditor(blankEditor("form")); }}>
          ＋ 新建 Skill
        </button>
      </div>
    </div>

    {!editor && availablePresets.length > 0 && (
      <div className="pl-presets" aria-label="推荐预设技能">
        <span className="micro">推荐模板</span>
        <div className="pl-preset-chips">
          {availablePresets.map((preset) => (
            <button key={preset.id} type="button" className="pl-preset-btn" disabled={busyId === preset.id}
              title={preset.description} onClick={() => void installPreset(preset)}>
              <span>＋ {preset.name}</span>
            </button>
          ))}
        </div>
      </div>
    )}

    {editor && <SkillEditorForm editor={editor} scopeOptions={scopeOptions} formError={formError} saving={saving}
      onChange={setEditor} onSave={handleSave} onCancel={() => setEditor(null)} />}

    <div className="pl-list scroll">
      {visible.length === 0 ? (
        <div className="pl-empty">
          <strong>{q ? "没有匹配的 Skill 技能" : "尚未添加 Skill 技能"}</strong>
          <p>技能可以保存常用的排错步骤或配置偏好。开启后，符合适用范围的新会话可以按需使用它。</p>
        </div>
      ) : (
        visible.map((skill) => {
          const busy = busyId === skill.id;
          return <article key={skill.id} className={`pl-card${skill.enabled ? "" : " is-off"}`}>
            <div className="pl-card-head">
              <div className="pl-card-title">
                <span className={`a-dot ${skill.enabled ? "ok" : ""}`} />
                <strong>{skill.name}</strong>
                <code className="pl-id">{skill.id}</code>
                <span className="st-chip">{scopeLabel(skill.scope)}</span>
              </div>
              <div className="pl-card-acts">
                <button type="button" role="switch" aria-checked={skill.enabled} disabled={busy}
                  className={`pl-switch${skill.enabled ? " on" : ""}`}
                  onClick={() => void handleToggle(skill)}>
                  {skill.enabled ? "已启用" : "已停用"}
                </button>
                <button type="button" className="btn pl-mini" onClick={async () => {
                  if (await copyToClipboard(exportSkillMd(skill))) onToast("已复制 SKILL.md");
                }}>导出 MD</button>
                <button type="button" className="btn pl-mini" disabled={busy}
                  onClick={() => { setFormError(""); setConfirmDelete(""); setEditor(editorFromSkill(skill)); }}>编辑</button>
                {confirmDelete === skill.id ? (
                  <>
                    <button type="button" className="btn danger pl-mini" disabled={busy}
                      onClick={() => void handleDelete(skill)}>确认删除</button>
                    <button type="button" className="btn pl-mini" onClick={() => setConfirmDelete("")}>取消</button>
                  </>
                ) : (
                  <button type="button" className="btn pl-mini" disabled={busy}
                    onClick={() => setConfirmDelete(skill.id)}>删除</button>
                )}
              </div>
            </div>

            {skill.description && <p className="pl-card-desc">{skill.description}</p>}
            {skill.triggers.length > 0 && (
              <div className="pl-triggers">
                {skill.triggers.map((tag) => <span key={tag} className="pl-tag">#{tag}</span>)}
              </div>
            )}
            <details className="pl-tools-fold">
              <summary>
                <span>指令正文</span>
                <span className="mono">{skill.instructions.length} 字</span>
              </summary>
              <pre className="pl-skill-pre">{skill.instructions}</pre>
            </details>
          </article>;
        })
      )}
    </div>
  </div>;
}
