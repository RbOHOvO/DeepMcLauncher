/** 提供内置工具、MCP 服务、技能、预设和记忆的管理入口。 */
import { preloadOnIntent } from "@/components/preloadable";
import { McpPluginsTab, PresetEditor, MemoryNotesTab, SkillsPluginsTab } from "../chunks";
import { startTransition, useEffect, useRef, useState } from "react";
import type { InstanceRecord } from "@/api/types";
import { aiPluginsKey, useCachedQuery } from "@/state/dataCache";
import { SidebarToggleGlyph } from "../SidebarIcons";
import { fetchPlugins } from "../pluginActions";
import type { PluginsSnapshot } from "../pluginTypes";

export type PluginTab = "builtin" | "mcp" | "skills" | "memory" | "presets";
type AccessFilter = "all" | "read_only" | "mutating";

export function ToolsDrawer({
  sidebarCollapsed, instances, initialTab = "builtin", boundInstanceId, onToggleSidebar, onClose, onToast,
}: {
  sidebarCollapsed: boolean;
  instances: InstanceRecord[];
  initialTab?: PluginTab;
  boundInstanceId?: string;
  onToggleSidebar: () => void;
  onClose: () => void;
  onToast: (msg: string) => void;
}) {
  const panelRef = useRef<HTMLDivElement>(null);
  const [tab, setTab] = useState<PluginTab>(initialTab);
  useEffect(() => { startTransition(() => setTab(initialTab)); }, [initialTab]);
  function selectTab(next: PluginTab) {
    startTransition(() => setTab(next));
  }
  const [filter, setFilter] = useState("");
  const [accessFilter, setAccessFilter] = useState<AccessFilter>("all");
  const query = useCachedQuery<PluginsSnapshot>(aiPluginsKey(), fetchPlugins);

  const builtinTools = query.data?.builtin_tools ?? [];
  const mcpServers = query.data?.mcp_servers ?? [];
  const skills = query.data?.skills ?? [];

  const activeMcpServers = mcpServers.filter((s) => s.enabled);
  const activeMcpToolCount = activeMcpServers.reduce((sum, s) => sum + s.discovered_tools.length, 0);
  const activeSkillCount = skills.filter((s) => s.enabled).length;

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented) return;
      if (panelRef.current?.closest("[inert]")) return;
      const overlay = ".sw-select.open, .ctx-menu, .a-model-picker.open, .a-mode-picker.open, .a-ac-popup, #l3-modal";
      if (document.querySelector(overlay)) {
        return;
      }
      event.preventDefault();
      event.stopPropagation();
      onClose();
      requestAnimationFrame(() => {
        const trigger = document.querySelector<HTMLButtonElement>(".a-side-nav-item.single");
        if (trigger && !trigger.closest("[inert]")) trigger.focus();
      });
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [onClose]);

  const q = filter.trim().toLowerCase();
  const visibleBuiltin = builtinTools.filter((t) => {
    if (accessFilter !== "all" && t.access_mode !== accessFilter) return false;
    return !q || t.command.toLowerCase().includes(q) || t.description.toLowerCase().includes(q);
  });

  const activeMcpFlat = activeMcpServers.flatMap((srv) =>
    srv.discovered_tools.map((tool) => ({
      key: `${srv.id}:${tool.name}`,
      command: `mcp.${srv.id}.${tool.name}`,
      serverName: srv.name,
      description: tool.description || `${srv.name} 扩展工具`,
      readOnly: srv.read_only && tool.read_only,
    })),
  ).filter((t) => {
    if (accessFilter === "read_only" && !t.readOnly) return false;
    if (accessFilter === "mutating" && t.readOnly) return false;
    return !q || t.command.toLowerCase().includes(q) || t.description.toLowerCase().includes(q);
  });

  return <div ref={panelRef} className="a-main pl-workspace" role="region" aria-label="插件与工具">
    <header className="bindbar bar">
      <div className="tools">
        {sidebarCollapsed && (
          <button type="button" className="btn a-side-toggle sm" aria-label="展开侧栏"
            title="展开左侧栏（⌘B / Ctrl+B）" onClick={onToggleSidebar}><SidebarToggleGlyph /></button>
        )}
        <div className="a-binding">
          <div className="a-binding-top">
            <span className="a-scope-pill">插件</span>
            <strong>插件与工具</strong>
          </div>
          <span className="a-binding-sub mono">
            {builtinTools.length} 内置 · {activeMcpServers.length}/{mcpServers.length} MCP（{activeMcpToolCount} 工具）
            · {activeSkillCount}/{skills.length} Skill
          </span>
        </div>
      </div>
      <button type="button" className="btn a-mini-btn" onClick={onClose}>返回对话</button>
    </header>

    <div className="pl-subbar">
      <div className="pl-tabs" role="tablist" aria-label="插件分类">
        <button type="button" role="tab" aria-selected={tab === "builtin"}
          className={tab === "builtin" ? "sel" : ""} onClick={() => selectTab("builtin")}>
          <span>内置工具</span>
          <span className="pl-tab-cnt mono">{builtinTools.length}</span>
        </button>
        <button type="button" role="tab" aria-selected={tab === "mcp"}
          className={tab === "mcp" ? "sel" : ""} {...preloadOnIntent(McpPluginsTab.preload)}
          onClick={() => selectTab("mcp")}>
          <span>MCP 服务器</span>
          <span className={`pl-tab-cnt mono${activeMcpServers.length > 0 ? " has" : ""}`}>
            {activeMcpServers.length}/{mcpServers.length}
          </span>
        </button>
        <button type="button" role="tab" aria-selected={tab === "skills"}
          className={tab === "skills" ? "sel" : ""} {...preloadOnIntent(SkillsPluginsTab.preload)}
          onClick={() => selectTab("skills")}>
          <span>Skills 技能</span>
          <span className={`pl-tab-cnt mono${activeSkillCount > 0 ? " has" : ""}`}>
            {activeSkillCount}/{skills.length}
          </span>
        </button>
        <button type="button" role="tab" aria-selected={tab === "memory"}
          className={tab === "memory" ? "sel" : ""} {...preloadOnIntent(MemoryNotesTab.preload)}
          onClick={() => selectTab("memory")}>
          <span>记忆与笔记</span>
        </button>
        <button type="button" role="tab" aria-selected={tab === "presets"}
          className={tab === "presets" ? "sel" : ""} {...preloadOnIntent(PresetEditor.preload)}
          onClick={() => selectTab("presets")}>工作流预设</button>
      </div>
      <span className="pl-cache-hint">凭据本地加密</span>
    </div>

    {query.error && <p className="notice bad pl-msg" role="status">{query.error}</p>}

    {tab === "builtin" && (
      <div className="pl-pane">
        <div className="pl-toolbar">
          <input type="search" className="pl-search" aria-label="筛选工具" placeholder="筛选工具指令或说明…"
            value={filter} onChange={(e) => setFilter(e.currentTarget.value)} />
          <div className="pl-seg" role="group" aria-label="读写筛选">
            {([["all", "全部"], ["read_only", "只读"], ["mutating", "写入"]] as const).map(([key, label]) => (
              <button key={key} type="button" className={accessFilter === key ? "sel" : ""}
                onClick={() => setAccessFilter(key)}>{label}</button>
            ))}
          </div>
        </div>
        <div className="pl-list scroll">
          <div className="pl-builtin-grid">
            {visibleBuiltin.map((tool) => (
              <div key={tool.command} className="a-drawer-row">
                <div className="a-drawer-row-main">
                  <div className="tools">
                    <code>{tool.command}</code>
                    <span className="st-chip">{tool.access_mode === "read_only" ? "只读" : "写入"}</span>
                  </div>
                  <small>{tool.description}</small>
                </div>
              </div>
            ))}
          </div>
          {activeMcpFlat.length > 0 && (
            <section className="pl-mcp-section">
              <div className="pl-sec-head">
                <span className="micro">已挂载的外部 MCP 工具</span>
                <span className="micro mono">{activeMcpFlat.length} 项</span>
              </div>
              <div className="pl-builtin-grid">
                {activeMcpFlat.map((tool) => (
                  <div key={tool.key} className="a-drawer-row pl-mcp-bound">
                    <div className="a-drawer-row-main">
                      <div className="tools">
                        <code>{tool.command}</code>
                        <span className="st-chip">{tool.readOnly ? "声明只读" : "确认卡"}</span>
                      </div>
                      <small>[{tool.serverName}] {tool.description}</small>
                    </div>
                  </div>
                ))}
              </div>
            </section>
          )}
        </div>
      </div>
    )}

    {tab === "presets" && <PresetEditor.Component />}
    {tab === "mcp" && <McpPluginsTab.Component servers={mcpServers} onToast={onToast} />}
    {tab === "skills" && <SkillsPluginsTab.Component skills={skills} instances={instances} onToast={onToast} />}
    {tab === "memory" && <MemoryNotesTab.Component instances={instances} defaultInstanceId={boundInstanceId} onToast={onToast} />}
  </div>;
}
