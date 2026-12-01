//! 编辑绑定到读取版本与原文指纹的全局记忆和版本笔记。
import { useCallback, useEffect, useRef, useState } from "react";
import { toDmcError } from "@/api/dmc";
import type { InstanceRecord } from "@/api/types";
import { SwSelect } from "@/components/SwSelect";
import { invalidatePrefix, syncAfterInstanceMutation, workspaceReadKey } from "@/state/dataCache";
import { useAppActions } from "@/state/store";
import { getMemory, setMemory } from "../sessionActions";
import type { MemorySnapshot } from "../sessionTypes";

type Scope = "global" | "instance";
interface NoteDraft {
  instanceId: string | null;
  sha256: string | null; // null 表示读取时文件不存在。
  original: string;
  text: string;
  truncated: boolean;
  containsRedactions: boolean;
  totalBytes: number;
  maxBytes: number;
}

function readDraft(scope: Scope, data: MemorySnapshot): NoteDraft {
  const text = scope === "global" ? data.global_memory : data.instance_notes ?? "";
  return {
    text, original: text, instanceId: data.instance_id,
    sha256: data[`${scope}_sha256`],
    truncated: data[`${scope}_truncated`],
    containsRedactions: data[`${scope}_contains_redactions`],
    totalBytes: data[`${scope}_total_bytes`],
    maxBytes: data[`${scope}_max_bytes`],
  };
}

function protectedPreview(draft: NoteDraft) {
  return draft.truncated || draft.containsRedactions;
}

function NoteEditor({ scope, draft, saving, loading, onEdit, onSave }: {
  scope: Scope; draft?: NoteDraft; saving: Scope | null; loading: boolean;
  onEdit: (text: string) => void; onSave: (content: string) => void;
}) {
  const global = scope === "global";
  const label = global ? "全局记忆" : "版本笔记";
  const dirty = draft && draft.text.trim() !== draft.original.trim();
  const locked = draft && protectedPreview(draft);
  const disabled = !draft || loading || saving === scope;
  return <>
    {locked && <p className="notice">
      {label}{draft.truncated ? `超出 ${draft.maxBytes / 1024} KiB 预览上限` : "包含脱敏占位符"}，已设为只读以保护原文。
      {global ? "请在本机编辑 ai_memory.md。" : "请前往「版本 → 笔记」查看完整文件。"}
    </p>}
    <textarea className="pl-mem-area" aria-label={label} rows={global ? 7 : 6} disabled={disabled} readOnly={locked}
      placeholder={global
        ? "例：\n- 设备为 Apple Silicon Mac，优先原生 ARM Java 与 Sodium 优化方案\n- 偏好 Fabric / NeoForge，默认给整合包分配 6GB 内存\n- 检索整合包时优先考虑带中文汉化资源的版本"
        : "例：\n# 整合包维护规则\n- 锁定 Iris 1.7.x 与 Sodium 0.5.x 匹配，暂不升 0.6\n- 每次加新模组前先建隔离副本试启动"}
      value={draft?.text ?? ""} onChange={(event) => onEdit(event.currentTarget.value)} />
    <div className="pl-editor-foot">
      <span className="pl-card-hint">{dirty ? "有未保存更改" : (draft ? "已同步" : "")}</span>
      <div className="pl-editor-right">
        <button type="button" className="btn pl-mini" disabled={disabled || locked || !!saving || !draft?.text.trim()}
          onClick={() => onSave("")}>清空</button>
        <button type="button" className="cta pl-mini" disabled={disabled || locked || !!saving || !dirty}
          onClick={() => draft && onSave(draft.text)}>{saving === scope ? "保存中…" : `保存${label}`}</button>
      </div>
    </div>
  </>;
}

export function MemoryNotesTab({
  instances, defaultInstanceId, onToast,
}: {
  instances: InstanceRecord[];
  defaultInstanceId?: string;
  onToast: (msg: string) => void;
}) {
  const { refreshAll } = useAppActions();
  const [selection, setSelection] = useState({ defaultInstanceId, id: defaultInstanceId });
  if (selection.defaultInstanceId !== defaultInstanceId) {
    setSelection({ defaultInstanceId, id: defaultInstanceId });
  }
  const selectedId = instances.find((instance) => instance.id === selection.id)?.id ?? instances[0]?.id ?? null;
  const [drafts, setDrafts] = useState<Partial<Record<Scope, NoteDraft>>>({});
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState<Scope | null>(null);
  const [error, setError] = useState("");
  const loadSeq = useRef(0);

  const load = useCallback(async (targetId: string | null, scope?: Scope) => {
    const seq = scope ? loadSeq.current : ++loadSeq.current;
    if (!scope) {
      setLoading(true);
      setError("");
      setDrafts({});
    }
    try {
      const data = await getMemory(targetId ?? undefined);
      if (loadSeq.current !== seq) return;
      if (data.instance_id !== targetId) throw new Error("读取结果与所选版本不符，请重新读取。");
      if (scope) {
        setDrafts((prev) => ({ ...prev, [scope]: readDraft(scope, data) }));
      } else {
        setDrafts({ global: readDraft("global", data), instance: readDraft("instance", data) });
      }
    } catch (err) {
      if (loadSeq.current === seq) setError(toDmcError(err).message);
    } finally {
      if (!scope && loadSeq.current === seq) setLoading(false);
    }
  }, []);

  useEffect(() => {
    void load(selectedId);
    return () => { loadSeq.current += 1; };
  }, [load, selectedId]);

  async function save(scope: Scope, content: string) {
    const draft = drafts[scope];
    if (saving || loading || !draft || protectedPreview(draft)) return;
    if (draft.instanceId !== selectedId) {
      await load(selectedId);
      return;
    }
    const seq = loadSeq.current;
    setSaving(scope);
    setError("");
    try {
      await setMemory(scope, content, draft.sha256, draft.instanceId);
      if (scope === "instance" && draft.instanceId) {
        invalidatePrefix(workspaceReadKey(draft.instanceId, ".dmc/PROJECT.md"));
        syncAfterInstanceMutation(draft.instanceId, { snapshots: true });
        await refreshAll();
      }
      if (loadSeq.current === seq) await load(draft.instanceId, scope);
      onToast(`已${content.trim() ? "保存" : "清空"}${scope === "global" ? "全局记忆" : "版本笔记"}`);
    } catch (err) {
      if (loadSeq.current === seq) setError(toDmcError(err).message);
    } finally {
      setSaving(null);
    }
  }

  return <div className="pl-pane">
    {error && <p className="notice bad pl-msg" role="status">{error}{" "}
      <button className="btn pl-mini" type="button" disabled={!!saving || loading}
        onClick={() => void load(selectedId)}>舍弃草稿并重新读取</button>
    </p>}
    <div className="pl-list scroll">
      <div className="pl-mem-grid">
        {(["global", "instance"] as const).map((scope) => {
          const global = scope === "global";
          const draft = drafts[scope]?.instanceId === selectedId ? drafts[scope] : undefined;
          return <section className="pl-card pl-mem-card" key={scope}>
            <div className="pl-card-head">
              <div className="pl-card-title">
                <strong>{global ? "全局偏好记忆" : "版本专属笔记"}</strong>
                <span className="pl-id">{global ? "ai_memory.md" : ".dmc/PROJECT.md"}</span>
              </div>
              <span className="micro mono">{draft ? `${draft.totalBytes} 字节 / ${draft.maxBytes / 1024} KiB` : "—"}</span>
            </div>
            <p className="pl-card-desc">{global
              ? <>记录你的设备配置、惯用加载器、常用优化模组与偏好；所有新会话开聊时自动注入，自动脱敏。AI 也可通过 <code>memory.save</code> 自动追加。</>
              : "仅在绑定该版本的新会话中自动注入，适合记录整合包目标、锁定版本不得升级的模组或已知排错结论。"}</p>
            {!global && !selectedId ? <div className="pl-empty">
              <strong>暂无已安装版本</strong>
              <p>创建或导入一个 Minecraft 版本后，即可在这里维护它的专属项目笔记。</p>
            </div> : <>
              {!global && <div className="pl-mem-picker">
                <SwSelect label="选择版本" value={selectedId ?? ""}
                  options={instances.map((inst) => ({ value: inst.id, label: `${inst.name} · MC ${inst.game.mc_version}` }))}
                  onChange={(id) => setSelection({ defaultInstanceId, id })} />
              </div>}
              <NoteEditor scope={scope} draft={draft} saving={saving} loading={loading}
                onEdit={(text) => {
                  if (draft && !protectedPreview(draft)) setDrafts((prev) => ({ ...prev, [scope]: { ...draft, text } }));
                }}
                onSave={(content) => void save(scope, content)} />
            </>}
          </section>;
        })}
      </div>
    </div>
  </div>;
}
