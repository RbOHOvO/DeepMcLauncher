/** 按版本筛选、搜索和管理会话，连接工具抽屉与底部统计。 */
import { warmPanels } from "@/components/workspaceRoutes";
import { preloadOnIntent } from "@/components/preloadable";
import { useEffect, useMemo, useRef, useState, type FormEvent } from "react";
import { isContextMenuKey, useContextMenu } from "@/components/ContextMenu";
import { SwSelect, type SwOption } from "@/components/SwSelect";
import { SessionMetrics } from "./SessionMetrics";
import { ArchiveGlyph, MoreGlyph, PinGlyph, RestoreGlyph, SidebarToggleGlyph, ToolGlyph } from "./SidebarIcons";
import { buildSessionMenu } from "./assistantMenus";
import type { SessionTelemetry } from "./chatRecords";
import { formatRelativeTime } from "./humanFormat";
import { searchSessions, sessionTitle, summaryKey } from "./sessionActions";
import type { SessionLabel, SessionSearchHit, SessionSummary } from "./sessionTypes";
import { liveInputFor } from "./turnStream";

interface Props {
  scopeValue: string;
  scopes: SwOption<string>[];
  sessions: SessionSummary[];
  labels: Record<string, SessionLabel>;
  activeKey?: string;
  drafting: boolean;
  runningKeys: ReadonlySet<string>;
  pendingSessionIds: ReadonlySet<string>;
  busy: boolean;
  toolsOpen: boolean;
  pluginBadge: string;
  telemetry: SessionTelemetry;
  searchFocusSignal?: number;
  onScope: (value: string) => void;
  onOpen: (summary: SessionSummary) => void;
  onOpenSearchHit: (hit: SessionSearchHit) => void;
  onCreate: () => void;
  onToggleSidebar: () => void;
  onToggleTools: () => void;
  onLabel: (key: string, patch: SessionLabel) => void;
  onForkSummary: (summary: SessionSummary) => void;
  onExportSummary: (summary: SessionSummary) => void;
  onDelete: (summary: SessionSummary) => void;
  onConfigure: () => void;
}

export function SessionSidebar({
  scopeValue, scopes, sessions, labels, activeKey, drafting, runningKeys, pendingSessionIds, busy, toolsOpen, pluginBadge, telemetry, searchFocusSignal,
  onScope, onOpen, onOpenSearchHit, onCreate, onToggleSidebar, onToggleTools, onLabel, onForkSummary,
  onExportSummary, onDelete, onConfigure,
}: Props) {
  const { openMenu } = useContextMenu();
  const searchRef = useRef<HTMLInputElement>(null);
  const [query, setQuery] = useState("");
  const [searchHits, setSearchHits] = useState<SessionSearchHit[]>([]);
  const [searching, setSearching] = useState(false);
  const [tab, setTab] = useState<"active" | "archived">("active");
  const [confirmDeleteKey, setConfirmDeleteKey] = useState("");
  const [renaming, setRenaming] = useState("");

  useEffect(() => {
    if (searchFocusSignal) {
      searchRef.current?.focus();
      searchRef.current?.select();
    }
  }, [searchFocusSignal]);

  const q = query.trim().toLowerCase();
  useEffect(() => {
    if (q.length < 2) {
      setSearchHits([]);
      setSearching(false);
      return;
    }
    let alive = true;
    setSearching(true);
    const timer = window.setTimeout(() => {
      void searchSessions(query.trim(), undefined, 16).then((hits) => {
        if (alive) setSearchHits(hits);
      }).catch(() => {
        if (alive) setSearchHits([]);
      }).finally(() => {
        if (alive) setSearching(false);
      });
    }, 220);
    return () => { alive = false; window.clearTimeout(timer); };
  }, [q, query]);

  const { allActive, allArchived } = useMemo(() => {
    const allActive: SessionSummary[] = [];
    const allArchived: SessionSummary[] = [];
    for (const session of sessions) {
      const group = labels[summaryKey(session)]?.archived ? allArchived : allActive;
      group.push(session);
    }
    allActive.sort((a, b) =>
      Number(Boolean(labels[summaryKey(b)]?.pinned)) - Number(Boolean(labels[summaryKey(a)]?.pinned))
      || b.modified_at - a.modified_at);
    allArchived.sort((a, b) => b.modified_at - a.modified_at);
    return { allActive, allArchived };
  }, [sessions, labels]);
  const activeTab = allArchived.length ? tab : "active";
  const list = activeTab === "active" ? allActive : allArchived;
  const visible = useMemo(() => q
    ? list.filter((s) => sessionTitle(s, labels[summaryKey(s)]).toLowerCase().includes(q))
    : list, [q, list, labels]);

  function submitRename(event: FormEvent<HTMLFormElement>, key: string) {
    event.preventDefault();
    const next = String(new FormData(event.currentTarget).get("title") ?? "").trim();
    if (next) onLabel(key, { title: next });
    setRenaming("");
  }

  function openSessionContext(event: React.MouseEvent | React.KeyboardEvent, summary: SessionSummary) {
    const key = summaryKey(summary);
    const label = labels[key];
    const archived = Boolean(label?.archived);
    const pinned = Boolean(label?.pinned);
    const sessionRunning = runningKeys.has(key) || pendingSessionIds.has(summary.session_id);
    openMenu(event, buildSessionMenu({
      summary, title: sessionTitle(summary, label), isActive: activeKey === key, pinned, archived,
      busy, sessionRunning,
      onOpen: () => onOpen(summary),
      onRename: archived ? undefined : () => { setConfirmDeleteKey(""); setRenaming(key); },
      onTogglePin: archived ? undefined : () => onLabel(key, { pinned: !pinned }),
      onToggleArchive: () => {
        setConfirmDeleteKey("");
        onLabel(key, { archived: !archived, ...(archived ? {} : { pinned: false }) });
      },
      onForkLatest: () => onForkSummary(summary),
      onExport: () => onExportSummary(summary),
      onDelete: () => setConfirmDeleteKey(key),
    }));
  }

  return <aside className="side a-side" onContextMenu={(e) => {
    openMenu(e, [
      { id: "new", label: "新建会话", shortcut: "/new", disabled: busy, onSelect: onCreate },
      { id: "tools", label: `插件与工具（${pluginBadge}）`, shortcut: "/plugins", onSelect: onToggleTools },
      { id: "collapse", label: "收起侧栏", shortcut: "⌘B", onSelect: onToggleSidebar },
      ...(allArchived.length > 0 ? [{
        id: "switch_tab",
        label: activeTab === "active" ? `查看已归档（${allArchived.length}）` : `返回活跃（${allActive.length}）`,
        onSelect: () => setTab((t) => t === "active" ? "archived" : "active"),
      }] : []),
      { kind: "separator" as const },
      { id: "cfg", label: "模型设置…", onSelect: onConfigure },
    ]);
  }}>
    <div className="a-side-top">
      <button type="button" className={`btn wide${drafting && !toolsOpen ? " is-draft" : ""}`}
        aria-pressed={drafting && !toolsOpen} disabled={busy}
        onClick={() => { setTab("active"); onCreate(); }}>＋ 新建会话</button>
      <button type="button" className="btn a-side-toggle" aria-label="收起侧栏" title="收起侧栏（⌘B / Ctrl+B）"
        onClick={onToggleSidebar}><SidebarToggleGlyph /></button>
    </div>
    <div className="a-proj-picker">
      <span className="micro">绑定版本</span>
      <div className="a-proj-sel">
        <SwSelect options={scopes} value={scopeValue} disabled={busy} active label="绑定版本"
          onChange={(v) => { setConfirmDeleteKey(""); setRenaming(""); setTab("active"); onScope(v); }} />
      </div>
    </div>
    <input ref={searchRef} type="search" className="a-sess-filter" aria-label="搜索会话与正文"
      placeholder="搜索会话与正文… (⌘K)"
      value={query} onChange={(e) => setQuery(e.currentTarget.value)}
      onKeyDown={(e) => { if (e.key === "Escape" && query) { e.preventDefault(); setQuery(""); } }} />
    {allArchived.length > 0 && (
      <div className="a-sess-tabs" role="tablist" aria-label="会话分类">
        <button type="button" role="tab" aria-selected={activeTab === "active"} className={activeTab === "active" ? "sel" : ""}
          onClick={() => { setTab("active"); setConfirmDeleteKey(""); }}>
          <span>活跃</span><span className="a-tab-cnt mono">{allActive.length}</span>
        </button>
        <button type="button" role="tab" aria-selected={activeTab === "archived"} className={activeTab === "archived" ? "sel" : ""}
          onClick={() => { setTab("archived"); setConfirmDeleteKey(""); }}>
          <ArchiveGlyph /><span>已归档</span><span className="a-tab-cnt mono has">{allArchived.length}</span>
        </button>
      </div>
    )}

    <div className="scroll a-sess-list">
      {q.length >= 2 && (searching || searchHits.length > 0) && (
        <div className="a-search-hits" role="region" aria-label="跨版本对话正文搜索结果">
          <div className="a-search-head">
            <span className="micro">全版本正文命中</span>
            <span className="micro mono">{searching ? "检索中…" : `${searchHits.length} 条`}</span>
          </div>
          {searchHits.map((hit) => (
            <button key={`hit:${hit.scope.kind}:${hit.scope.kind === "instance" ? hit.scope.instance_id : "g"}:${hit.session_id}`}
              type="button" className="a-search-hit" disabled={busy}
              onClick={() => { setQuery(""); onOpenSearchHit(hit); }}>
              <div className="a-search-hit-top">
                <span className="a-search-scope">{hit.scope_name}</span>
                <small className="mono">{hit.match_count} 处</small>
              </div>
              <span className="a-search-snip">{hit.snippet}</span>
            </button>
          ))}
        </div>
      )}
      {visible.length === 0 && !(q.length >= 2 && (searching || searchHits.length > 0)) && (
        <p className="blank">
          {q ? "没有匹配的会话" : activeTab === "archived" ? "暂无已归档会话" : "暂无会话"}
        </p>
      )}
      {visible.map((summary) => {
        const key = summaryKey(summary);
        const label = labels[key];
        const pinned = Boolean(label?.pinned);
        const archived = Boolean(label?.archived);
        const hasPending = pendingSessionIds.has(summary.session_id);
        const isRunning = runningKeys.has(key) || hasPending;
        const title = sessionTitle(summary, label, liveInputFor(key));
        const confirming = confirmDeleteKey === key;
        return <div key={key} className={`a-sess-row${activeKey === key ? " sel" : ""}${archived ? " is-arch" : ""}${isRunning ? " is-running" : ""}`}
          onContextMenu={(e) => openSessionContext(e, summary)}>
          {renaming === key ? (
            <form className="a-rename-wrap" onSubmit={(e) => submitRename(e, key)}>
              <input name="title" aria-label="会话名称" defaultValue={title} maxLength={80} required autoFocus
                onKeyDown={(e) => { if (e.key === "Escape") setRenaming(""); }} />
              <button type="submit" className="btn a-mini-btn">保存</button>
            </form>
          ) : confirming ? (
            <div className="a-sess-confirm" role="alert">
              <span title={title}>删除「{title}」？</span>
              <div className="a-sess-confirm-btns">
                <button type="button" className="a-arch-restore" onClick={() => setConfirmDeleteKey("")}>取消</button>
                <button type="button" className="a-sess-confirm-del" disabled={busy || isRunning}
                  onClick={() => { setConfirmDeleteKey(""); onDelete(summary); }}>删除</button>
              </div>
            </div>
          ) : (
            <div className="a-sess-card">
              <button className="a-sess-item" type="button" disabled={busy} aria-current={activeKey === key ? "true" : undefined}
                onClick={() => { setConfirmDeleteKey(""); onOpen(summary); }}
                onKeyDown={(e) => {
                  if (isContextMenuKey(e)) openSessionContext(e, summary);
                  else if (e.key === "F2" && !busy && !archived) { e.preventDefault(); setRenaming(key); }
                }}>
                <span className="a-sess-title">
                  {isRunning && <span className={`a-sess-run-dot${hasPending ? " warn" : ""}`} aria-label={hasPending ? "等待确认" : "进行中"} title={hasPending ? "等待确认" : "正在回复"} />}
                  {summary.forked_from && <span className="a-fork-mark" title="分支">↳</span>}
                  <b>{title}</b>
                </span>
              </button>
              <div className="a-sess-meta-bar">
                <small className="mono" title={new Date(summary.modified_at).toLocaleString("zh-CN")}>
                  {hasPending ? "待确认" : isRunning ? "进行中" : formatRelativeTime(summary.modified_at)}
                </small>
                <div className="a-sess-acts" role="group" aria-label={`会话「${title}」操作`}>
                  {archived ? (
                    <button type="button" className="a-sess-act restore" disabled={busy}
                      aria-label={`恢复 ${title}`} title="恢复"
                      onClick={() => onLabel(key, { archived: false })}><RestoreGlyph /></button>
                  ) : <>
                    <button type="button" className={`a-sess-act${pinned ? " on" : ""}`} disabled={busy}
                      aria-pressed={pinned} aria-label={pinned ? `取消置顶 ${title}` : `置顶 ${title}`}
                      title={pinned ? "取消置顶" : "置顶"}
                      onClick={() => onLabel(key, { pinned: !pinned })}><PinGlyph /></button>
                    <button type="button" className="a-sess-act" disabled={busy}
                      aria-label={`归档 ${title}`} title="归档"
                      onClick={() => onLabel(key, { archived: true, pinned: false })}><ArchiveGlyph /></button>
                  </>}
                  <button type="button" className="a-sess-act" disabled={busy}
                    aria-label={`更多 ${title}`} title="更多"
                    onClick={(e) => openSessionContext(e, summary)}><MoreGlyph /></button>
                </div>
              </div>
            </div>
          )}
        </div>;
      })}
    </div>

    <nav className="a-side-nav" aria-label="插件与工具入口">
      <button type="button" className={`a-side-nav-item single${toolsOpen ? " sel" : ""}`}
        {...preloadOnIntent(() => warmPanels("assistant"))}
        aria-expanded={toolsOpen} title="配置内置工具、MCP 服务器与 Skills 技能" onClick={onToggleTools}>
        <span className="a-nav-main">
          <ToolGlyph />
          <span>插件与工具</span>
        </span>
        <span className="a-nav-cnt mono">{pluginBadge}</span>
      </button>
    </nav>

    <SessionMetrics telemetry={telemetry} onConfigure={onConfigure} />
  </aside>;
}
