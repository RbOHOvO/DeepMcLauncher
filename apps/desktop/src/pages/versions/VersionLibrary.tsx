/** 版本目录的检索、图标、速选与对标 dsh 的工作区右键菜单。 */
import { memo, useMemo, useState } from "react";
import { dmcCall, openInstanceSubdir, toDmcError } from "@/api/dmc";
import type { CreateShortcutResult, InstanceRecord } from "@/api/types";
import { isContextMenuKey, useContextMenu } from "@/components/ContextMenu";
import { instanceNumber } from "@/components/HomePoster";
import { copyToClipboard } from "@/pages/assistant/assistantMenus";
import { useInstallingInstanceIds } from "@/pages/downloads/installTracker";
import { prewarmInstanceWorkspace } from "@/state/prewarm";
import { shallowEqual, useAppActions, useAppSelector } from "@/state/store";
import { VersionIcon } from "./VersionIcon";

export const VersionLibrary = memo(function VersionLibrary({
  onOpenSettingsPanel,
}: {
  onOpenSettingsPanel?: (instanceId: string, panel: "loader" | "export") => void;
}) {
  const { aiEnabled, instances, runningInstances, selectedInstanceId, initialized } = useAppSelector((s) => ({
    aiEnabled: s.capabilities.features.ai_workbench,
    instances: s.instances,
    runningInstances: s.runningInstances,
    selectedInstanceId: s.selectedInstanceId,
    initialized: s.initialized,
  }), shallowEqual);
  const { navigate, setSelectedInstanceId, pushToast } = useAppActions();
  const { openMenu } = useContextMenu();
  const installingIds = useInstallingInstanceIds();
  const [search, setSearch] = useState("");
  const query = search.trim().toLowerCase();
  const cards = useMemo(
    () => instances
      .map((item, index) => ({ item, number: instanceNumber(item, index) }))
      .filter(({ item, number }) => [item.name, item.game.loader, item.group, item.game.mc_version, item.id, number]
        .some((part) => part.toLowerCase().includes(query)))
      .sort((a, b) => Number(b.item.starred) - Number(a.item.starred)),
    [instances, query],
  );
  const runStateByInstance = useMemo(() => {
    const map = new Map<string, "RUNNING" | "STARTING">();
    for (const run of runningInstances) {
      if (run.state === "RUNNING" || !map.has(run.instance_id)) {
        map.set(run.instance_id, run.state);
      }
    }
    return map;
  }, [runningInstances]);

  function openVersionMenu(event: React.MouseEvent | React.KeyboardEvent, item: InstanceRecord, number: string) {
    const openDir = (kind: "root" | "mods" | "logs", label: string) => async () => {
      try { await openInstanceSubdir(item.id, kind); }
      catch (err) { pushToast({ tone: "error", message: `打开${label}失败`, error: toDmcError(err) }); }
    };
    openMenu(event, [
      { kind: "header", label: `${number} ${item.name} · ${item.game.mc_version}` },
      { id: "select", label: "切换到此版本", disabled: item.id === selectedInstanceId, onSelect: () => setSelectedInstanceId(item.id) },
      ...(aiEnabled ? [{
        id: "assistant", label: "在助手中打开此版本", onSelect: () => {
          setSelectedInstanceId(item.id);
          navigate("assistant");
        },
      }] : []),
      ...(onOpenSettingsPanel ? [
        { kind: "separator" as const },
        { id: "change_loader", label: item.game.loader === "vanilla" ? "补装模组加载器…" : "更改 / 升级加载器…",
          onSelect: () => onOpenSettingsPanel(item.id, "loader") },
        { id: "export_pack", label: "导出整合包…",
          onSelect: () => onOpenSettingsPanel(item.id, "export") },
      ] : []),
      {
        id: "create_shortcut", label: "创建桌面快捷方式", onSelect: async () => {
          try {
            const res = await dmcCall<CreateShortcutResult>("instance.create_shortcut", { instance_id: item.id });
            pushToast({ tone: "success", message: `已创建桌面快捷方式：${res.shortcut_path}` });
          } catch (err) {
            const dmcErr = toDmcError(err);
            if (dmcErr.code === "APPROVAL_DENIED" || dmcErr.code === "APPROVAL_TIMEOUT") {
              pushToast({ tone: "info", message: "已取消创建桌面快捷方式" });
            } else {
              pushToast({ tone: "error", message: "创建桌面快捷方式失败", error: dmcErr });
            }
          }
        },
      },
      { kind: "separator" },
      { id: "dir_root", label: "打开版本目录", onSelect: openDir("root", "版本目录") },
      { id: "dir_mods", label: "打开 mods 目录", onSelect: openDir("mods", "mods 目录") },
      { id: "dir_logs", label: "打开 logs 目录", onSelect: openDir("logs", "logs 目录") },
      { kind: "separator" },
      {
        id: "copy_name", label: "复制版本名称", onSelect: async () => {
          if (await copyToClipboard(item.name)) pushToast({ tone: "info", message: `已复制：${item.name}` });
        },
      },
    ]);
  }

  return <aside className="side" aria-label="版本库">
    <input type="search" aria-label="搜索版本" placeholder="搜索版本名称、编号或分组"
      value={search} onChange={(event) => setSearch(event.target.value)} />
    <button type="button" className="btn wide" onClick={() => navigate("downloads")}>+ 安装新版本</button>
    <div className="scroll fillcol version-catalog">
      {cards.map(({ item, number }) => {
        const runState = runStateByInstance.get(item.id);
        const installing = installingIds.has(item.id);
        const current = item.id === selectedInstanceId;
        return <button type="button" key={item.id} className={`catalog-entry${current ? " sel" : ""}`}
          aria-pressed={current} onClick={() => setSelectedInstanceId(item.id)}
          onMouseEnter={() => prewarmInstanceWorkspace(item.id)}
          onFocus={() => prewarmInstanceWorkspace(item.id)}
          onContextMenu={(e) => openVersionMenu(e, item, number)}
          onKeyDown={(e) => { if (isContextMenuKey(e)) openVersionMenu(e, item, number); }}>
          <VersionIcon instance={item} size={36} />
          <span className="version-caption">
            <b>
              <span className="ver-id-tag">{number}</span>
              <span>{item.name}</span>
              {item.starred && <span className="v-fav-star" aria-label="已收藏"> ★</span>}
            </b>
            <small className="mono">
              {item.game.mc_version} <span className="badge">{item.game.loader}</span>
              {installing ? <span className="amber">　<i className="dot" />正在安装</span>
                : runState && <span className="good">　<i className="dot" />{runState === "RUNNING" ? "运行中" : "正在启动"}</span>}
            </small>
          </span>
        </button>;
      })}
      {initialized && !cards.length && <p className="blank">{instances.length ? "没有找到匹配的版本" : "版本库为空"}</p>}
    </div>
  </aside>;
});
