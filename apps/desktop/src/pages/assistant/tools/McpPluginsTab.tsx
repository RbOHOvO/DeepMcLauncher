/** 管理 MCP 服务列表、启停与工具同步。 */
import { useLayoutEffect, useRef, useState } from "react";
import { toDmcError } from "@/api/dmc";
import {
  emptyMcpEditor, McpEditorForm, mcpEditorFromPreset, mcpEditorFromServer, type McpEditorState,
} from "./McpEditorForm";
import { deleteMcpServer, testMcpServer, toggleMcpServer } from "../pluginActions";
import { LOCAL_PROGRAM_NOTICE, probeLabel, READ_ONLY_NOTICE } from "../mcpTrust";
import { MCP_PRESETS, type McpPreset, type McpServerView } from "../pluginTypes";

export function McpPluginsTab({
  servers, onToast,
}: {
  servers: McpServerView[];
  onToast: (msg: string) => void;
}) {
  const [query, setQuery] = useState("");
  const [editor, setEditor] = useState<{ key: string; state: McpEditorState } | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [confirmDelete, setConfirmDelete] = useState("");
  const listRef = useRef<HTMLDivElement>(null);

  // 编辑器和服务卡片共享局部滚动区，从下方卡片进入编辑时需把表单带回视野。
  useLayoutEffect(() => {
    if (editor && listRef.current) listRef.current.scrollTop = 0;
  }, [editor]);

  const q = query.trim().toLowerCase();
  const visible = servers.filter((s) => {
    if (!q) return true;
    const ep = s.transport.kind === "http" ? s.transport.url : `${s.transport.command} ${s.transport.args.join(" ")}`;
    return s.name.toLowerCase().includes(q)
      || s.id.toLowerCase().includes(q)
      || s.description.toLowerCase().includes(q)
      || ep.toLowerCase().includes(q);
  });

  function openNew(preset?: McpPreset) {
    setConfirmDelete("");
    setEditor({
      key: preset ? `preset:${preset.id}:${Date.now()}` : `new:${Date.now()}`,
      state: preset ? mcpEditorFromPreset(preset) : emptyMcpEditor(),
    });
  }

  function openEdit(server: McpServerView) {
    setConfirmDelete("");
    setEditor({ key: `edit:${server.id}:${server.updated_at}`, state: mcpEditorFromServer(server) });
  }

  async function handleTestSaved(server: McpServerView) {
    if (busyId) return;
    setBusyId(server.id);
    try {
      const res = await testMcpServer({ id: server.id });
      onToast(res.message);
    } catch (failure) {
      onToast(toDmcError(failure).message);
    } finally {
      setBusyId(null);
    }
  }

  async function handleToggle(server: McpServerView) {
    if (busyId) return;
    setBusyId(server.id);
    try {
      await toggleMcpServer(server.id, !server.enabled);
      onToast(!server.enabled ? `已启用「${server.name}」` : `已停用「${server.name}」`);
    } catch (failure) {
      onToast(toDmcError(failure).message);
    } finally {
      setBusyId(null);
    }
  }

  async function handleDelete(server: McpServerView) {
    if (busyId) return;
    setBusyId(server.id);
    try {
      await deleteMcpServer(server.id);
      setConfirmDelete("");
      onToast(`已移除 MCP「${server.name}」`);
    } catch (failure) {
      onToast(toDmcError(failure).message);
    } finally {
      setBusyId(null);
    }
  }

  return <div className="pl-pane">
    <div className="pl-toolbar">
      <input type="search" className="pl-search" aria-label="筛选 MCP 服务器" placeholder="搜索 MCP 名称、地址或命令…"
        value={query} onChange={(e) => setQuery(e.currentTarget.value)} />
      <div className="pl-toolbar-acts">
        {!editor && MCP_PRESETS.map((preset) => (
          <button key={preset.id} type="button" className="btn pl-btn" onClick={() => openNew(preset)}>
            ＋ {preset.label}
          </button>
        ))}
        <button type="button" className="cta pl-btn" onClick={() => openNew()}>＋ 添加 MCP</button>
      </div>
    </div>

    <div ref={listRef} className="pl-list scroll">
      <p className="pl-card-hint">
        新增或启用的 MCP 在新会话或分叉会话中生效，以保持当前会话前缀稳定。
        禁用服务或修改配置会立即阻断当前会话对该服务的调用。
      </p>
      {editor && (
        <McpEditorForm key={editor.key} initial={editor.state}
          onCancel={() => setEditor(null)}
          onSaved={(saved) => {
            setEditor(null);
            onToast(`已保存 MCP「${saved.name}」`);
          }}
        />
      )}
      {visible.length === 0 ? (
        <div className="pl-empty">
          <strong>{q ? "没有匹配的 MCP 服务器" : "尚未配置外部 MCP 服务器"}</strong>
          <p>添加 HTTP 或本地 Stdio 服务后，可检测连接并查看服务提供的工具。</p>
        </div>
      ) : (
        visible.map((server) => {
          const busy = busyId === server.id;
          const endpoint = server.transport.kind === "http"
            ? server.transport.url
            : `${server.transport.command}${server.transport.args.length ? ` ${server.transport.args.join(" ")}` : ""}`;
          const dotClass = server.last_status === "connected" ? "ok" : server.last_status === "error" ? "bad" : "";
          const statusLabel = server.last_status === "connected" ? "已连通"
            : server.last_status === "error" ? "上次探测失败" : "未探测";
          return <article key={server.id} className={`pl-card${server.enabled ? "" : " is-off"}`}>
            <div className="pl-card-head">
              <div className="pl-card-title">
                <span className={`a-dot ${dotClass}`} title={statusLabel} />
                <strong>{server.name}</strong>
                <code className="pl-id">{server.id}</code>
                <span className="st-chip mono">{server.transport.kind === "http" ? "HTTP" : "STDIO"}</span>
                <span className="st-chip">{server.read_only ? "声明只读" : "确认卡"}</span>
                {server.has_secrets && <span className="st-chip">已加密凭据 ×{server.secret_keys.length}</span>}
              </div>
              <div className="pl-card-acts">
                <button type="button" role="switch" aria-checked={server.enabled} disabled={busy}
                  className={`pl-switch${server.enabled ? " on" : ""}`}
                  onClick={() => void handleToggle(server)}>
                  {server.enabled ? "已启用" : "已停用"}
                </button>
                <button type="button" className="btn pl-mini" disabled={busy}
                  onClick={() => void handleTestSaved(server)}>
                  {busy ? "处理中…" : probeLabel(server.transport.kind)}
                </button>
                <button type="button" className="btn pl-mini" disabled={busy} onClick={() => openEdit(server)}>编辑</button>
                {confirmDelete === server.id ? (
                  <>
                    <button type="button" className="btn danger pl-mini" disabled={busy}
                      onClick={() => void handleDelete(server)}>确认删除</button>
                    <button type="button" className="btn pl-mini" onClick={() => setConfirmDelete("")}>取消</button>
                  </>
                ) : (
                  <button type="button" className="btn pl-mini" disabled={busy}
                    onClick={() => setConfirmDelete(server.id)}>删除</button>
                )}
              </div>
            </div>

            {server.description && <p className="pl-card-desc">{server.description}</p>}
            <div className="pl-endpoint mono" title={endpoint}>{endpoint}</div>
            {server.transport.kind === "stdio" && <p className="pl-card-hint">{LOCAL_PROGRAM_NOTICE}</p>}
            <p className="pl-card-hint">{READ_ONLY_NOTICE}</p>
            {server.last_error && <p className="pl-card-err">{server.last_error}</p>}

            {server.discovered_tools.length > 0 ? (
              <details className="pl-tools-fold">
                <summary>
                  <span>已同步工具</span>
                  <span className="mono">{server.discovered_tools.length} 项</span>
                </summary>
                <div className="pl-tools-grid">
                  {server.discovered_tools.map((tool) => (
                    <div key={tool.name} className="pl-tool-chip">
                      <div className="tools">
                        <code className="mono">{tool.name}</code>
                        <span className="st-chip">{server.read_only && tool.read_only ? "声明只读" : "外部"}</span>
                      </div>
                      {tool.description && <small>{tool.description}</small>}
                    </div>
                  ))}
                </div>
              </details>
            ) : (
              <div className="pl-card-hint">尚未同步工具清单，检测成功后将显示可用工具。</div>
            )}
          </article>;
        })
      )}
    </div>
  </div>;
}
