/** 沙盒内的版本笔记与配置编辑器，按文件保留未提交草稿。 */
import { useState } from "react";
import { dmcCall, toDmcError } from "@/api/dmc";
import type { InstanceRecord } from "@/api/types";
import { SwSelect } from "@/components/SwSelect";
import { setCached, workspaceListKey, workspaceReadKey } from "@/state/dataCache";
import { useAppActions } from "@/state/store";
import { textDigest } from "@/utils/textDigest";
import { FileStatus } from "./FileStatus";
import { useOperation, useQuery } from "./operations";

const project = ".dmc/PROJECT.md";
const textLimit = 2 * 1024 * 1024;
interface Entry { rel_path: string; is_dir: boolean }
interface Draft { original: string | null; text: string }
const drafts = new Map<string, Draft>();

async function readText(id: string, path: string): Promise<string | null> {
  try {
    // 最短的一行占一个字节，因此此行数上限足以读完后端允许的整个文件。
    return await dmcCall<string>("workspace.read", {
      instance_id: id, rel_path: path, offset_line: 0, limit_lines: textLimit, max_bytes: textLimit,
    });
  } catch (failure) {
    if (path === project && toDmcError(failure).code === "NOT_FOUND") return null;
    throw failure;
  }
}

export default function NotesTab({ instance }: { instance: InstanceRecord }) {
  const [folder, setFolder] = useState("config");
  const [file, setFile] = useState(project);
  const entries = useQuery(async () => {
    try {
      return await dmcCall<Entry[]>("workspace.list", { instance_id: instance.id, rel_path: folder });
    } catch (failure) {
      if (toDmcError(failure).code === "NOT_FOUND") return [];
      throw failure;
    }
  }, workspaceListKey(instance.id, folder));
  const items = [
    { value: project, label: "版本笔记 · PROJECT.md" },
    ...(folder !== "config" ? [{ value: "..", label: "↑ 上级目录" }] : []),
    ...(entries.data ?? []).map((entry) => ({
      value: entry.rel_path, label: entry.rel_path.slice(folder.length + 1) + (entry.is_dir ? "/" : ""),
    })),
  ];
  if (!items.some((entry) => entry.value === file)) items.push({ value: file, label: file });

  function select(path: string) {
    if (path === "..") setFolder(folder.slice(0, folder.lastIndexOf("/")));
    else if (entries.data?.find((entry) => entry.rel_path === path)?.is_dir) setFolder(path);
    else setFile(path);
  }

  return <>
    <div className="section-bar"><div><h3>版本笔记</h3>
      <span className="micro">随手记下整合包玩法、服务器地址或配置文件，仅保存在本机</span></div>
      <SwSelect label="选择笔记或配置文件" value={file} options={items} onChange={select} variant="inline" />
    </div>
    <FileStatus error={entries.error} />
    <FileEditor key={file} id={instance.id} path={file} />
    <div className="tail micro"><span>存档目录与版本主配置在此处为只读。</span></div>
  </>;
}

function FileEditor({ id, path }: { id: string; path: string }) {
  const key = JSON.stringify([id, path]);
  const readKey = workspaceReadKey(id, path);
  const query = useQuery(() => readText(id, path), readKey);
  const [draft, setDraft] = useState(() => drafts.get(key));
  const { busy, error, run } = useOperation();
  const { pushToast, refreshAll } = useAppActions();
  const original = query.data;
  const conflict = draft && original !== undefined && original !== draft.original;
  const masked = original != null && /<REDACTED:|<USER_HOME>/i.test(original);
  const readOnly = Boolean(busy) || original === undefined || Boolean(query.error) || masked;
  const value = draft?.text ?? original ?? "";

  function edit(text: string) {
    if (original === undefined) return;
    const base = draft ? draft.original : original;
    if (text === (base ?? "")) {
      drafts.delete(key);
      setDraft(undefined);
    } else {
      const next = { text, original: base };
      drafts.set(key, next);
      setDraft(next);
    }
  }

  function save() {
    if (!draft || readOnly || conflict) return;
    void run("正在保存文件…", async () => {
      const expected = draft.original === null
        ? { expected_absent: true }
        : { expected_sha256: await textDigest(draft.original) };
      try {
        await dmcCall("workspace.write", { instance_id: id, rel_path: path, text: draft.text, ...expected });
      } catch (failure) {
        const { code } = toDmcError(failure);
        if (code !== "CLONE_BASE_CONFLICT" && code !== "CONFLICT") throw failure;
        query.reload();
        throw { code, message: "文件已在外部更改，草稿已保留。", retryable: false };
      }
      setCached(readKey, draft.text);
      const latest = drafts.get(key);
      const pending = latest && latest !== draft ? { ...latest, original: draft.text } : undefined;
      if (pending) drafts.set(key, pending);
      else drafts.delete(key);
      setDraft(pending);
      await refreshAll();
      pushToast({ tone: "success", message: `已保存 ${path}` });
    });
  }

  return <div className="scroll">
    <div className="settingrow"><label htmlFor="project-doc"><b>{path}</b>
      <small>{draft ? "草稿待保存" : original === null ? "首次保存时创建笔记" : "UTF-8 文本"}</small></label>
      <div className="tools">
        {draft && <button type="button" className="btn" disabled={Boolean(busy)} onClick={() => {
          drafts.delete(key);
          setDraft(undefined);
        }}>舍弃草稿</button>}
        <button type="button" className="btn" disabled={!draft || readOnly || Boolean(conflict)} onClick={save}>保存笔记</button>
      </div>
    </div>
    <FileStatus busy={busy || (query.loading ? "正在读取文件…" : "")} error={error || query.error} />
    {masked && <p className="notice">部分内容已脱敏。此文件以只读方式预览，以保护原始值。</p>}
    {conflict && <p className="notice bad" role="alert">磁盘文件已有更新。请复制需要保留的草稿后，舍弃草稿并重新编辑。</p>}
    <textarea id="project-doc" className="codebox" rows={14} spellCheck={false} style={{ width: "100%" }}
      aria-label={path} value={value} readOnly={readOnly || Boolean(conflict)} onChange={(event) => edit(event.target.value)} />
  </div>;
}
