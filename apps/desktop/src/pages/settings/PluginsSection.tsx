//! 面向玩家的内置模块与插件状态清单（对齐锁定稿 stPluginView，隐藏底层调试插槽）。
import { memo } from "react";
import { dmcCall } from "@/api/dmc";
import { invalidateDownloadMirrorCaches } from "@/pages/downloads/query";
import { useAppActions, useAppSelector } from "@/state/store";
import { useSettingsAction } from "./settingsActions";

export default memo(function PluginsSection() {
  const cfg = useAppSelector((s) => s.config);
  const { refreshAll } = useAppActions();
  const { run, busy, status } = useSettingsAction();
  const aiOn = cfg?.ai_enabled ?? false;
  const bmclOn = cfg?.mirrors.bmclapi.enabled ?? false;
  const dohOn = cfg?.network.doh_enabled ?? false;

  const lockIcon = <span className="st-lock">
    <svg viewBox="0 0 20 20" aria-hidden="true">
      <path fill="none" stroke="currentColor" strokeWidth="1.6" d="M6 8V6a4 4 0 018 0v2M4 8h12v10H4zM10 12v3" />
    </svg>
    核心必选
  </span>;

  const modules = [
    {
      id: "dmc-core", name: "启动器核心", desc: "版本下载、账号登录、Java 匹配与崩溃日志排查。",
      active: true, locked: true, onToggle: undefined,
    },
    {
      id: "dmc-ai", name: "AI 助手", desc: "辅助排查启动报错、分析模组冲突与配置建议。",
      active: aiOn, locked: false,
      onToggle: () => void run(async () => {
        await dmcCall("config.update", { ai_enabled: !aiOn });
        await refreshAll();
      }),
    },
    {
      id: "mirror.bmclapi", name: "BMCLAPI 镜像", desc: "加速下载游戏文件，关闭后立即切回官方源。",
      active: bmclOn, locked: false,
      onToggle: () => void run(async () => {
        await dmcCall("config.set_mirror_enabled", { mirror_id: "bmclapi", enabled: !bmclOn });
        invalidateDownloadMirrorCaches();
        await refreshAll();
      }),
    },
    {
      id: "net.doh", name: "DoH 域名解析", desc: "使用 HTTPS 解析域名，减少网络劫持和连不上登录服的情况。",
      active: dohOn, locked: false,
      onToggle: cfg ? () => void run(async () => {
        await dmcCall("config.update", { network: { doh_enabled: !dohOn } });
        invalidateDownloadMirrorCaches();
        await refreshAll();
      }) : undefined,
    },
    {
      id: "dmc-cli-bridge", name: "本机命令行接口", desc: "仅在本机监听，供 dmc 命令行连接当前窗口。",
      active: true, locked: true, onToggle: undefined,
    },
  ];

  return <>
    <div className="st-lead"><h2>已安装模块</h2><span>{modules.length} 项</span></div>
    {modules.map((mod) => <div className="st-plugin" key={mod.id}>
      <div><b>{mod.name}</b><small>{mod.id}</small></div>
      <p>{mod.desc}</p>
      <code className={`st-chip ${mod.active ? "st-active" : ""}`}>{mod.active ? "ACTIVE" : "DISABLED"}</code>
      {mod.locked ? lockIcon : <button type="button" role="switch" className="toggle" aria-label={mod.name}
        aria-checked={mod.active} disabled={busy || !cfg} onClick={mod.onToggle}><span>ON</span><span>OFF</span></button>}
    </div>)}
    {status && <p role="status" className="st-status">{status}</p>}
  </>;
});
