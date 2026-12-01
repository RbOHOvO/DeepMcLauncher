/** 使用可信会话读取 Rust 产物页，按实际返回行数推进游标。 */
import { useEffect, useState } from "react";
import { dmcCallSession, isTauriRuntime, toDmcError } from "@/api/dmc";

export interface ArtifactPage {
  artifact_id: string;
  offset_line: number;
  limit_lines: number;
  total_lines: number;
  has_more: boolean;
  lines: string[];
}

export function ArtifactReader({ sessionId, artifactId, onClose }: {
  sessionId: string;
  artifactId: string;
  onClose: () => void;
}) {
  const [offsets, setOffsets] = useState([0]);
  const [page, setPage] = useState<ArtifactPage>();
  const [error, setError] = useState("");
  const offset = offsets[offsets.length - 1];

  useEffect(() => {
    let alive = true;
    setError("");
    const request = isTauriRuntime()
      ? dmcCallSession<ArtifactPage>("artifact.read", sessionId, { artifact_id: artifactId, offset_line: offset, limit_lines: 80 })
      : import("@/api/mock").then(({ mockReadArtifact }) => mockReadArtifact(sessionId, artifactId, offset, 80));
    void request
      .then((data) => { if (alive) setPage(data); })
      .catch((failure: unknown) => { if (alive) setError(toDmcError(failure).message); });
    return () => { alive = false; };
  }, [sessionId, artifactId, offset]);

  const current = page?.offset_line === offset ? page : undefined;
  return <section className="diffbox a-artifact" aria-label="工具产物">
    <header className="diff-head bar"><strong>工具产物</strong><button type="button" className="btn" onClick={onClose}>关闭</button></header>
    <p role="status" className="micro">{error || (current ? `第 ${offsets.length} 页 · 共 ${current.total_lines} 行` : "正在读取产物…")}</p>
    {current && <pre tabIndex={0}>{current.lines.join("\n")}</pre>}
    <div className="a-inline-actions">
      <button type="button" className="btn" disabled={offsets.length === 1}
        onClick={() => setOffsets(offsets.slice(0, -1))}>上一页</button>
      <button type="button" className="btn" disabled={!current?.has_more || current.lines.length === 0}
        onClick={() => { if (current) setOffsets([...offsets, offset + current.lines.length]); }}>下一页</button>
    </div>
  </section>;
}
