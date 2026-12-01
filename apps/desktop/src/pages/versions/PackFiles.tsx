//! 按品类列出已安装的资源包或光影包。
import { dmcCall, toDmcError } from "@/api/dmc";
import { workspaceListKey } from "@/state/dataCache";
import { useQuery } from "./operations";

const PACK_ICON: Record<"shader" | "resourcepack", string> = {
  shader: '<svg viewBox="0 0 20 20" aria-hidden="true"><circle cx="10" cy="10" r="3.6" fill="currentColor"/><path fill="currentColor" d="M9.1 1.5h1.8v3.2H9.1ZM9.1 15.3h1.8v3.2H9.1ZM1.5 9.1h3.2v1.8H1.5ZM15.3 9.1h3.2v1.8h-3.2ZM3.4 4.7l1.3-1.3 2.2 2.2-1.3 1.3ZM13.1 14.4l1.3-1.3 2.2 2.2-1.3 1.3ZM15.3 3.4l1.3 1.3-2.2 2.2-1.3-1.3ZM5.6 13.1l1.3 1.3-2.2 2.2-1.3-1.3Z"/></svg>',
  resourcepack: '<svg viewBox="0 0 20 20" aria-hidden="true"><path fill="currentColor" d="M2 2h7.2v7.2H2ZM10.8 2H18v7.2h-7.2ZM2 10.8h7.2V18H2Z"/><rect x="11.6" y="11.6" width="5.6" height="5.6" fill="none" stroke="currentColor" stroke-width="1.8"/></svg>',
};

const PACK_LABELS = { resourcepack: "资源包", shader: "光影包" } as const;

export default function PackFiles({ id, category, keyword }: {
  id: string;
  category: "shader" | "resourcepack";
  keyword: string;
}) {
  const dir = category === "shader" ? "shaderpacks" : "resourcepacks";
  const label = PACK_LABELS[category];
  const files = useQuery(async () => {
    try {
      return await dmcCall<{ rel_path: string; is_dir: boolean }[]>("workspace.list",
        { instance_id: id, rel_path: dir });
    } catch (failure) {
      if (toDmcError(failure).code === "NOT_FOUND") return [];
      throw failure;
    }
  }, workspaceListKey(id, dir));
  const entries = files.data ?? [];
  const q = keyword.trim().toLowerCase();
  const filtered = q ? entries.filter((e) => e.rel_path.toLowerCase().includes(q)) : entries;
  return <>
    <div className="scroll">
      {files.loading && <p role="status" className="blank">正在读取文件…</p>}
      {files.error && <p className="notice bad" role="alert">{files.error}</p>}
      {filtered.map((entry) => <div className="res-pack-item" key={entry.rel_path}>
        <span className="res-pack-ico" aria-hidden="true" dangerouslySetInnerHTML={{ __html: PACK_ICON[category] }} />
        <div className="res-title">
          <b><span className="res-name">{entry.rel_path.slice(dir.length + 1)}</span></b>
          <small>{entry.is_dir ? "文件夹" : "压缩包"}</small>
        </div>
      </div>)}
      {!files.loading && !files.error && filtered.length === 0 && <p className="blank">
        {entries.length ? `未找到匹配「${keyword.trim()}」的${label}。` : `当前版本还没有已安装的${label}。`}
      </p>}
    </div>
    <div className="tail micro">
      <span>{q ? `匹配 ${filtered.length} / ` : ""}共 {entries.length} 个{label}</span>
      <span>拖入 .zip 可直接添加到 {dir}/</span>
    </div>
  </>;
}
