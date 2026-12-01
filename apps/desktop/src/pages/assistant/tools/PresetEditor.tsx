/** 根据玩家打开时的修订号编辑自定义工作流及内置预设的启用状态。 */
import { useState } from "react";
import { SwSelect } from "@/components/SwSelect";
import { toDmcError } from "@/api/dmc";
import { deletePreset, savePreset, togglePreset, usePresets } from "../presetActions";
import type { PresetInput } from "../sessionTypes";
import { scopeLabels } from "../slashCommands";

const scopeOptions = (["all", "instance", "global"] as const).map((value) => ({ value, label: scopeLabels[value] }));
type Draft = { revision: number; input: PresetInput };

export function PresetEditor() {
  const { data, error, retry } = usePresets();
  const [draft, setDraft] = useState<Draft>();
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState("");
  async function mutate(action: () => Promise<unknown>) {
    setBusy(true);
    setNotice("");
    try { await action(); setDraft(undefined); }
    catch (failure) { setNotice(toDmcError(failure).message); }
    finally { setBusy(false); }
  }

  function edit(input: PresetInput) {
    if (!data) return;
    const { id, name, cmd, scope, system_template } = input;
    setDraft({ revision: data.revision, input: { id, name, cmd, scope, system_template } });
    setNotice("");
  }
  function patch(change: Partial<PresetInput>) {
    setDraft((old) => old && ({ ...old, input: { ...old.input, ...change } }));
  }
  const changed = draft && draft.revision !== data?.revision;
  return <section className="pl-pane pl-workflow-presets" aria-label="工作流预设">
    {error && <p role="alert">{error} <button className="btn" onClick={retry}>重试</button></p>}
    {notice && <p className="notice amber" role="status">{notice}</p>}
    {!data && !error && <p role="status">正在读取预设…</p>}
    {data && <div className="pl-list scroll">
      {draft ? <form className="pl-editor" onSubmit={(e) => {
        e.preventDefault();
        if (changed || busy) return;
        const { input, revision } = draft;
        const cmd = input.cmd.trim();
        const id = input.id || "user." + cmd.toLowerCase();
        if (!input.id && data.presets.some((p) => p.id === id)) {
          setNotice("此预设标识已存在，请更换指令。"); return;
        }
        void mutate(() => savePreset(revision, { ...input, id, cmd, name: input.name.trim() }));
      }}>
        <strong>{draft.input.id ? "编辑预设" : "新建预设"}</strong>
        <label className="pl-field">名称<input required value={draft.input.name}
          onChange={(e) => patch({ name: e.target.value })} /></label>
        <div className="pl-form-grid">
          <label className="pl-field">斜杠指令<input required maxLength={32} pattern="[a-zA-Z0-9][a-zA-Z0-9_\-]*"
            placeholder="如 shader" value={draft.input.cmd} onChange={(e) => patch({ cmd: e.target.value })} /></label>
          <div className="pl-field"><span>适用范围</span>
            <SwSelect label="适用范围" options={scopeOptions} value={draft.input.scope ?? "all"}
              disabled={busy} onChange={(scope) => patch({ scope })} />
          </div>
        </div>
        <label className="pl-field">工作流指令<textarea required rows={3} value={draft.input.system_template}
          onChange={(e) => patch({ system_template: e.target.value })} /></label>
        {changed && <p role="status">列表已更新，请返回列表后重新编辑。</p>}
        <div className="tools">
          <button type="button" className="btn" disabled={busy} onClick={() => { setDraft(undefined); setNotice(""); }}>返回列表</button>
          <button className="cta" disabled={busy || changed}>保存预设</button>
        </div>
      </form> : <>
        <div className="pl-toolbar"><strong>工作流预设</strong><button className="btn" disabled={busy}
          onClick={() => edit({ id: "", cmd: "", name: "", system_template: "", scope: "all" })}>新建预设</button></div>
        {data.presets.map((p) => <article key={p.id} className="pl-card">
          <div className="pl-card-head">
            <div className="pl-card-title"><code>/{p.cmd}</code><strong>{p.name}</strong><small>{scopeLabels[p.scope]}</small></div>
            <div className="pl-card-acts">
              {p.builtin ? <button type="button" className={'pl-switch' + (p.enabled ? ' on' : '')}
                aria-label={'启用 /' + p.cmd} aria-pressed={p.enabled} disabled={busy}
                onClick={() => void mutate(() => togglePreset(data.revision, p.id, !p.enabled))}>
                {p.enabled ? "已启用" : "已停用"}</button> : <>
                <button className="btn pl-mini" disabled={busy} onClick={() => edit(p)}>编辑</button>
                <button className="btn pl-mini" disabled={busy}
                  onClick={() => void mutate(() => deletePreset(data.revision, p.id))}>删除</button>
              </>}
            </div>
          </div>
          <p className="pl-card-desc">{p.system_template}</p>
        </article>)}
      </>}
    </div>}
  </section>;
}
