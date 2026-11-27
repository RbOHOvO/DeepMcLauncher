/** 助手侧边栏：项目选择、浮层菜单、归档折叠、缓存/步数计量条与模型配置页脚（对齐 v26）。 */
import { useState, type FormEvent } from "react";
import { SwSelect, type SwOption } from "@/components/SwSelect";
import { sessionTitle, summaryKey } from "./sessionActions";
import type { SessionLabel, SessionSummary } from "./sessionTypes";

export interface AssistantMetrics {
  cachePct: number | null;
  memPct: number;
  steps: number;
  modelLabel: string;
}

interface Props {
  project: string;
  projects: SwOption<string>[];
  sessions: SessionSummary[];
  labels: Record<string, SessionLabel>;
  activeKey?: string;
  busy: boolean;
  metrics: AssistantMetrics;
  hideConfigure?: boolean;
  onProject: (value: string) => void;
  onOpen: (summary: SessionSummary) => void;
  onCreate: () => void;
  onLabel: (key: string, patch: SessionLabel) => void;
  onExport: (summary: SessionSummary) => void;
  onConfigure: () => void;
}

function MeterTicks({ lit, memory }: { lit: number; memory?: boolean }) {
  return <div className={`ticks${memory ? " memory" : ""}`} aria-hidden="true">
    {Array.from({ length: 10 }, (_, idx) => <i key={idx} className={idx < lit ? "lit" : undefined} />)}
  </div>;
}

export function SessionSidebar({
  project, projects, sessions, labels, activeKey, busy, metrics, hideConfigure,
  onProject, onOpen, onCreate, onLabel, onExport, onConfigure,
}: Props) {
  const [query, setQuery] = useState("");
  const [showArchived, setShowArchived] = useState(false);
  const [menu, setMenu] = useState("");
  const [renaming, setRenaming] = useState("");

  const q = query.trim().toLowerCase();
  const activeList = sessions
    .filter((s) => !labels[summaryKey(s)]?.archived && sessionTitle(s, labels[summaryKey(s)]).toLowerCase().includes(q))
    .sort((a, b) => Number(Boolean(labels[summaryKey(b)]?.pinned)) - Number(Boolean(labels[summaryKey(a)]?.pinned))
      || b.modified_at - a.modified_at);
  const archivedList = sessions.filter((s) => Boolean(labels[summaryKey(s)]?.archived));

  function rename(event: FormEvent<HTMLFormElement>, id: string) {
    event.preventDefault();
    const title = String(new FormData(event.currentTarget).get("title") ?? "").trim();
    if (title) onLabel(id, { title });
    setRenaming("");
  }

  return <aside className="side a-side">
    <button type="button" className="btn wide" disabled={busy} onClick={onCreate}>＋ 新建会话</button>
    <div className="a-proj-picker"><span className="micro">项目（版本）选择</span><div className="a-proj-sel">
      <SwSelect options={projects} value={project} disabled={busy} active label="项目选择"
        onChange={(value) => { setMenu(""); setRenaming(""); onProject(value); }} />
    </div></div>
    <input type="search" className="a-sess-search" aria-label="搜索会话" placeholder="搜索会话标题…"
      value={query} onChange={(event) => setQuery(event.target.value)} />
    <div className="a-sess-head">
      <span className="micro">会话列表</span>
      <span className="micro">{activeList.length} 活跃{archivedList.length ? ` · ${archivedList.length} 归档` : ""}</span>
    </div>
    <div className="scroll a-sess-list">
      {activeList.length === 0 && <p className="blank">没有匹配的会话。</p>}
      {activeList.map((summary) => {
        const key = summaryKey(summary);
        const label = labels[key];
        const title = sessionTitle(summary, label);
        const isMenu = menu === key;
        return <div key={key} className={`a-sess-row${activeKey === key ? " sel" : ""}${isMenu ? " menu-open" : ""}`}>
          {renaming === key ? <form className="a-rename-wrap" onSubmit={(event) => rename(event, key)}>
            <input name="title" aria-label="会话名称" defaultValue={title} maxLength={80} required autoFocus
              onKeyDown={(event) => { if (event.key === "Escape") setRenaming(""); }} />
            <button type="submit" className="btn">保存</button>
          </form> : <>
            <button className="a-sess-item" type="button" disabled={busy} aria-current={activeKey === key ? "true" : undefined}
              onClick={() => { setMenu(""); onOpen(summary); }}>
              <span className="a-sess-title">
                {label?.pinned && <svg className="a-pin-ico" viewBox="0 0 12 12" aria-label="已置顶">
                  <path fill="currentColor" d="M3 1h6v1.8L7.5 4.2v2.4L9.5 8v1.2H6.6V11.5H5.4V9.2H2.5V8l2-1.4V4.2L3 2.8Z" />
                </svg>}
                <b>{title}</b>
              </span>
              <small>
                <span>{summary.forked_from ? "分叉会话" : new Date(summary.modified_at).toLocaleDateString("zh-CN")}</span>
                <span>{summary.event_count} 条记录</span>
              </small>
            </button>
            <button type="button" className="a-sess-more" aria-label={`${title}的会话操作`}
              aria-expanded={isMenu} onClick={() => setMenu(isMenu ? "" : key)}>···</button>
            {isMenu && <div className="a-sess-menu" role="menu">
              <button type="button" onClick={() => { onLabel(key, { pinned: !label?.pinned }); setMenu(""); }}>
                {label?.pinned ? "取消置顶" : "置顶会话"}</button>
              <button type="button" onClick={() => { setRenaming(key); setMenu(""); }}>重命名</button>
              <button type="button" disabled={busy} onClick={() => { onExport(summary); setMenu(""); }}>导出 Markdown</button>
              <button type="button" onClick={() => { onLabel(key, { archived: true }); setMenu(""); }}>归档会话</button>
            </div>}
          </>}
        </div>;
      })}
      {archivedList.length > 0 && <>
        <button type="button" className="a-arch-toggle" aria-expanded={showArchived}
          onClick={() => setShowArchived((prev) => !prev)}>
          <span>已归档会话（{archivedList.length}）</span><span>{showArchived ? "▾" : "▸"}</span>
        </button>
        {showArchived && archivedList.map((summary) => {
          const key = summaryKey(summary);
          const title = sessionTitle(summary, labels[key]);
          return <div className="a-arch-row" key={key}>
            <span title={title}>{title}</span>
            <button type="button" onClick={() => onLabel(key, { archived: false })}>恢复</button>
          </div>;
        })}
      </>}
    </div>
    <div className="meters">
      <div className="meterline"><span>缓存命中</span><b className="mono">{metrics.cachePct === null ? "—" : `${metrics.cachePct}%`}</b></div>
      <MeterTicks lit={metrics.cachePct === null ? 0 : Math.round(metrics.cachePct / 10)} />
      <div className="meterline"><span>记忆</span><b className="mono">{metrics.memPct}%</b></div>
      <MeterTicks lit={Math.max(metrics.memPct > 0 ? 1 : 0, Math.round(metrics.memPct / 10))} memory />
      <div className="meterline divider"><span>诊断步数</span><b className="mono">{metrics.steps} / 60 步</b></div>
    </div>
    <footer className="a-foot">
      <span className="mono" title={metrics.modelLabel}>模型 · {metrics.modelLabel}</span>
      {!hideConfigure && <button type="button" className="btn" onClick={onConfigure}>配置 →</button>}
    </footer>
  </aside>;
}
