/** MCP 服务器新增/编辑内联表单：支持 Streamable HTTP/SSE 与本地 Stdio、加密凭据与即时连通探测。 */
import { useState, type FormEvent } from "react";
import { toDmcError } from "@/api/dmc";
import { testMcpServer, upsertMcpServer } from "../pluginActions";
import { LOCAL_PROGRAM_NOTICE, probeLabel, READ_ONLY_NOTICE } from "../mcpTrust";
import type { McpPreset, McpServerView, McpTestOutcome, McpTransportInput } from "../pluginTypes";

export interface SecretRow {
  key: string;
  value: string;
  saved: boolean;
}

export interface McpEditorState {
  editingId?: string;
  id: string;
  name: string;
  description: string;
  enabled: boolean;
  kind: "http" | "stdio";
  url: string;
  command: string;
  argsText: string;
  readOnly: boolean;
  secrets: SecretRow[];
}

export function emptyMcpEditor(): McpEditorState {
  return {
    id: "",
    name: "",
    description: "",
    enabled: true,
    kind: "http",
    url: "",
    command: "",
    argsText: "",
    readOnly: false,
    secrets: [],
  };
}

export function mcpEditorFromServer(server: McpServerView): McpEditorState {
  const t = server.transport;
  return {
    editingId: server.id,
    id: server.id,
    name: server.name,
    description: server.description,
    enabled: server.enabled,
    kind: t.kind,
    url: t.kind === "http" ? t.url : "",
    command: t.kind === "stdio" ? t.command : "",
    argsText: t.kind === "stdio" ? t.args.join("\n") : "",
    readOnly: server.read_only,
    secrets: server.secret_keys.map((key) => ({ key, value: "", saved: true })),
  };
}

export function mcpEditorFromPreset(preset: McpPreset): McpEditorState {
  const t = preset.transport;
  return {
    id: preset.id,
    name: preset.name,
    description: preset.description,
    enabled: true,
    kind: t.kind,
    url: t.kind === "http" ? t.url : "",
    command: t.kind === "stdio" ? t.command : "",
    argsText: t.kind === "stdio" ? t.args.join("\n") : "",
    readOnly: preset.read_only,
    secrets: preset.secretKeys.map((key) => ({ key, value: "", saved: false })),
  };
}

function buildTransport(ed: McpEditorState): McpTransportInput {
  if (ed.kind === "http") return { kind: "http", url: ed.url.trim() };
  return {
    kind: "stdio",
    command: ed.command.trim(),
    args: ed.argsText.split(/\r?\n/).map((line) => line.trim()).filter(Boolean),
  };
}

export function McpEditorForm({
  initial, onSaved, onCancel,
}: {
  initial: McpEditorState;
  onSaved: (server: McpServerView) => void;
  onCancel: () => void;
}) {
  const [editor, setEditor] = useState<McpEditorState>(initial);
  const [saving, setSaving] = useState(false);
  const [testing, setTesting] = useState(false);
  const [probe, setProbe] = useState<McpTestOutcome | null>(null);
  const [error, setError] = useState("");

  function secretPayload() {
    return editor.secrets
      .filter((row) => row.key.trim().length > 0)
      .map((row) => ({ key: row.key.trim(), value: row.value.trim() || null }));
  }

  async function handleSave(event: FormEvent) {
    event.preventDefault();
    if (saving) return;
    setSaving(true);
    setError("");
    try {
      const saved = await upsertMcpServer({
        create_only: !editor.editingId,
        id: editor.editingId ?? (editor.id.trim() || undefined),
        name: editor.name.trim(),
        description: editor.description.trim(),
        enabled: editor.enabled,
        transport: buildTransport(editor),
        read_only: editor.readOnly,
        secret_entries: secretPayload(),
      });
      onSaved(saved);
    } catch (failure) {
      setError(toDmcError(failure).message);
    } finally {
      setSaving(false);
    }
  }

  async function handleTest() {
    if (testing || saving) return;
    setTesting(true);
    setError("");
    setProbe(null);
    try {
      setProbe(await testMcpServer({
        id: editor.editingId,
        transport: buildTransport(editor),
        secret_entries: secretPayload(),
      }));
    } catch (failure) {
      setError(toDmcError(failure).message);
    } finally {
      setTesting(false);
    }
  }

  return <form className="pl-editor" onSubmit={(e) => void handleSave(e)}>
    <div className="pl-editor-head">
      <strong>{editor.editingId ? `编辑 MCP · ${editor.editingId}` : "新增 MCP 服务器"}</strong>
      <div className="pl-seg" role="radiogroup" aria-label="传输方式">
        <button type="button" role="radio" aria-checked={editor.kind === "http"}
          className={editor.kind === "http" ? "sel" : ""}
          onClick={() => setEditor({ ...editor, kind: "http" })}>Streamable HTTP / SSE</button>
        <button type="button" role="radio" aria-checked={editor.kind === "stdio"}
          className={editor.kind === "stdio" ? "sel" : ""}
          onClick={() => setEditor({ ...editor, kind: "stdio" })}>本地进程 Stdio</button>
      </div>
    </div>

    <div className="pl-form-grid">
      <label className="pl-field">
        <span>名称</span>
        <input required maxLength={80} placeholder="例如：Context7 文档" value={editor.name}
          onChange={(e) => setEditor({ ...editor, name: e.currentTarget.value })} />
      </label>
      <label className="pl-field">
        <span>标识 ID（可选）</span>
        <input maxLength={48} disabled={Boolean(editor.editingId)} placeholder="留空按名称生成，如 context7"
          className="mono" value={editor.id}
          onChange={(e) => setEditor({ ...editor, id: e.currentTarget.value })} />
      </label>
      <label className="pl-field span-2">
        <span>用途说明</span>
        <input maxLength={160} placeholder="一句话描述该 MCP 提供的工具能力" value={editor.description}
          onChange={(e) => setEditor({ ...editor, description: e.currentTarget.value })} />
      </label>

      {editor.kind === "http" ? (
        <label className="pl-field span-2">
          <span>服务地址（HTTP / HTTPS）</span>
          <input required type="url" className="mono" placeholder="https://mcp.example.com/mcp"
            value={editor.url} onChange={(e) => setEditor({ ...editor, url: e.currentTarget.value })} />
        </label>
      ) : (
        <>
          <label className="pl-field">
            <span>可执行命令</span>
            <input required className="mono" placeholder="npx / uvx / node / python3" value={editor.command}
              onChange={(e) => setEditor({ ...editor, command: e.currentTarget.value })} />
          </label>
          <label className="pl-field">
            <span>启动参数（每行一项，直接传参不经 Shell）</span>
            <textarea rows={2} className="mono" placeholder={"-y\n@modelcontextprotocol/server-filesystem"}
              value={editor.argsText}
              onChange={(e) => setEditor({ ...editor, argsText: e.currentTarget.value })} />
          </label>
          <p className="pl-field span-2 pl-card-hint">{LOCAL_PROGRAM_NOTICE}</p>
        </>
      )}
    </div>

    <div className="pl-secrets">
      <div className="pl-secrets-head">
        <span>{editor.kind === "http" ? "自定义请求头（加密存凭据箱）" : "环境变量（加密存凭据箱）"}</span>
        <button type="button" className="btn pl-mini"
          onClick={() => setEditor({ ...editor, secrets: [...editor.secrets, { key: "", value: "", saved: false }] })}>
          ＋ 添加项
        </button>
      </div>
      {editor.secrets.map((row, idx) => (
        <div key={idx} className="pl-secret-row">
          <input className="mono" placeholder={editor.kind === "http" ? "Authorization" : "API_KEY"}
            value={row.key} onChange={(e) => {
              const next = editor.secrets.map((item, i) => (i === idx ? { ...item, key: e.currentTarget.value } : item));
              setEditor({ ...editor, secrets: next });
            }} />
          <input type="password" className="mono" autoComplete="off"
            placeholder={row.saved ? "已加密保存，留空保持不变" : "输入值（不会明文落盘）"}
            value={row.value} onChange={(e) => {
              const next = editor.secrets.map((item, i) => (i === idx ? { ...item, value: e.currentTarget.value } : item));
              setEditor({ ...editor, secrets: next });
            }} />
          <button type="button" className="btn pl-mini" aria-label="删除项"
            onClick={() => setEditor({ ...editor, secrets: editor.secrets.filter((_, i) => i !== idx) })}>✕</button>
        </div>
      ))}
    </div>

    <label className="pl-check">
      <input type="checkbox" checked={editor.readOnly}
        onChange={(e) => setEditor({ ...editor, readOnly: e.currentTarget.checked })} />
      <span>标记为只读工具源，关闭时调用工具需确认。{READ_ONLY_NOTICE}</span>
    </label>

    {error && <p className="notice bad pl-msg" role="alert">{error}</p>}
    {probe && <p className={`pl-probe ${probe.ok ? "ok" : "bad"}`} role="status">{probe.message}</p>}

    <div className="pl-editor-foot">
      <button type="button" className="btn pl-btn" disabled={testing || saving} onClick={() => void handleTest()}>
        {testing ? "检测中…" : probeLabel(editor.kind)}
      </button>
      <div className="pl-editor-right">
        <button type="button" className="btn pl-btn" onClick={onCancel}>取消</button>
        <button type="submit" className="cta pl-btn" disabled={saving}>
          {saving ? "保存中…" : "保存配置"}
        </button>
      </div>
    </div>
  </form>;
}
