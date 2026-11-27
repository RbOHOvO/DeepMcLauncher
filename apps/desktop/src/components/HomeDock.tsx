/** 首页启动底栏、账号快速切换入口、直达版本管理与桌面启动命令。 */
import { useEffect, useRef, useState } from "react";
import { cancelCommandCalls, toDmcError } from "@/api/dmc";
import type { InstanceRecord, TaskProgressItem } from "@/api/types";
import { useAppStore } from "@/state/store";
import { openTaskQueue } from "@/pages/downloads/navigation";
import { cancelCoreInstall } from "@/pages/downloads/installTracker";
import { launchGame } from "@/pages/versions/runHistory";
import { launchStatus } from "@/pages/versions/operations";
import { accountChannelSub, resolveActiveAccount } from "./accountHelpers";
import { AccountPopover } from "./AccountPopover";
import { instanceNumber } from "./HomePoster";
import { PixelFace } from "./PixelFace";

function LaunchProgress({ task, status, openQueue, onCancel }: {
  task?: TaskProgressItem; status: string; openQueue: () => void; onCancel?: () => void;
}) {
  const fraction = task && (task.total_bytes > 0 ? task.completed_bytes / task.total_bytes
    : task.total_files > 0 ? task.completed_files / task.total_files : undefined);
  const percent = fraction === undefined ? undefined : Math.min(100, Math.max(0, Math.floor(fraction * 100)));
  const passed = Math.floor((percent ?? 0) * 16 / 100);
  return <div className="launch-progress">
    <div className="progress-grid launch-prog" style={{ height: 92 }}>
      <div className="track" role="progressbar" aria-label="准备进度" aria-valuemin={0}
        aria-valuemax={100} aria-valuenow={percent}><div className="fill" style={{ width: `${percent ?? 0}%` }} /></div>
      <div className="progress-bottom">
        <div className="launch-meta"><p id="launch-status" role="status">{status}</p>
          <p id="launch-tip">{task ? `${task.completed_files} / ${task.total_files} 个文件 · ${(task.speed_bytes_per_sec / 1e6).toFixed(2)} MB/s` : "正在等待启动结果"}</p>
        </div>
        <div className="launch-right-ctl"><div className="launch-pips prog-squares" aria-hidden="true">
          {Array.from({ length: 16 }, (_, index) => <i key={index} title={`进度 ${(index + 1) * 100 / 16}%`}
            className={`launch-pip${index < passed ? " pass" : index === passed ? " now" : ""}`} />)}
        </div>{task && <button type="button" className="btn" onClick={openQueue}>任务队列</button>}
        {onCancel && <button type="button" id="cancel" onClick={onCancel}>取消</button>}</div>
      </div>
      <span className="percent" aria-hidden="true">{percent === undefined ? "—%" : `${percent}%`}</span>
    </div>
  </div>;
}

interface HomeDockProps {
  active: boolean;
  instance: InstanceRecord | undefined;
  position: number;
  inert: boolean;
}

export function HomeDock({ active, instance, position, inert }: HomeDockProps) {
  const { state, navigate, pushToast } = useAppStore();
  const { accounts, default_account_id } = state.accounts;
  const { active: account } = resolveActiveAccount(accounts, default_account_id, instance);
  const [accountOpen, setAccountOpen] = useState(false);
  const [launching, setLaunching] = useState(false);
  const accountButton = useRef<HTMLButtonElement>(null);
  const panel = useRef<HTMLElement>(null);
  const number = instance ? instanceNumber(instance, position) : "00";
  const countLabel = instance
    ? `${String(position + 1).padStart(2, "0")}/${String(state.instances.length).padStart(2, "0")}`
    : "00/00";
  const aiAvailable = state.capabilities.features.ai_workbench;

  const task = [...state.tasks.values()].find((item) => item.status === "running");
  const starting = state.runningInstances.some((run) => run.instance_id === instance?.id && run.state === "STARTING");
  const busy = launching || !!task || starting;
  const status = launching && instance ? launchStatus(instance) : task
    ? task.label === "mc.install_instance" ? "安装游戏核心" : task.label : "正在启动游戏…";

  function closeAccountPanel() {
    setAccountOpen(false);
    accountButton.current?.focus();
  }

  useEffect(() => {
    if (!active) setAccountOpen(false);
  }, [active]);

  useEffect(() => {
    if (!accountOpen) return;
    panel.current?.focus({ preventScroll: true });
    const dismiss = (event: PointerEvent) => {
      if (event.target instanceof Node && !panel.current?.contains(event.target)
        && !accountButton.current?.contains(event.target)) setAccountOpen(false);
    };
    document.addEventListener("pointerdown", dismiss);
    return () => document.removeEventListener("pointerdown", dismiss);
  }, [accountOpen]);

  function openVersionsFromHome() {
    setAccountOpen(false);
    try { sessionStorage.setItem("dmc.versions.fromHome", "1"); } catch { /* 仍可切入版本页。 */ }
    navigate("versions");
  }

  async function launch() {
    if (!instance || launching) return;
    setLaunching(true);
    try {
      await launchGame(instance.id);
    } catch (failure) {
      pushToast({ tone: "error", message: "启动游戏失败", error: toDmcError(failure) });
    } finally {
      setLaunching(false);
    }
  }

  return (
    <>
      <footer className={`dock${busy ? " busy" : ""}`} aria-label="启动控制台" aria-hidden={!active} inert={inert}>
        <button type="button" className="account" data-pop="account" aria-haspopup="dialog" aria-controls="panel"
          aria-expanded={accountOpen} ref={accountButton} title="切换或添加游戏账号"
          onClick={() => setAccountOpen((prev) => !prev)}>
          <PixelFace className="avatar" id="player-face" identity={account?.uuid} skinUrl={account?.skin_url} />
          <span className="account-text"><b id="account-name">{account?.username ?? "添加账号"}</b>
            <small id="account-type">{accountChannelSub(account)}</small></span>
        </button>
        <i className="dock-rule" aria-hidden="true" />
        <div inert={busy} className={`dock-actions${aiAvailable ? "" : " no-assistant"}`}>
          <button type="button" className="dock-action quick" title="进入版本管理与选择界面"
            onClick={openVersionsFromHome}>
            <span className="action-mark"><span id="quick-id">{number}</span></span>
            <span className="action-label" id="quick-label">
              {instance ? `${instance.name} · ${instance.game.mc_version}` : "选择或安装版本"}
            </span>
            <span className="quick-index" aria-hidden="true">
              <span id="quick-count">{countLabel}</span>
              <svg viewBox="0 0 9 16" fill="none" stroke="currentColor" strokeWidth="1.7"><path d="M2 3 7 8 2 13" /></svg>
            </span>
          </button>
          {aiAvailable && <button type="button" className="dock-action config" disabled={!instance}
            title="进入当前版本专属的助手项目空间" onClick={() => navigate("assistant")}>
            <svg aria-hidden="true" viewBox="0 0 34 34"><path fill="currentColor" fillRule="evenodd"
              d="M17 0 34 17 17 34 0 17ZM11 12H24L21 15.5H8ZM13 18.5H22L19 22H10Z" /></svg>
            <span className="action-label">版本助手</span>
          </button>}
          <button type="button" className="dock-action launch" id="launch" disabled={!instance || launching}
            aria-label={launching ? "正在启动游戏" : "启动游戏"} title="启动游戏" onClick={() => void launch()}>
            <svg className="play" viewBox="0 0 34 39" shapeRendering="geometricPrecision" aria-hidden="true">
              <polygon points="0,0 34,19.5 0,39" fill="currentColor" />
            </svg>
            <svg className="launch-word" viewBox="0 0 172 44" aria-hidden="true">
              <text x="0" y="22" textLength="172" lengthAdjust="spacingAndGlyphs">LAUNCH</text>
            </svg>
          </button>
        </div>
        {busy && <LaunchProgress task={task} status={status}
          openQueue={() => { openTaskQueue(); navigate("downloads"); }}
          onCancel={task?.label === "mc.install_instance"
            ? () => { cancelCoreInstall(); void cancelCommandCalls("mc.install_instance"); }
            : undefined} />}
      </footer>
      <AccountPopover instance={instance} open={active && accountOpen} inert={inert} panelRef={panel}
        onClose={closeAccountPanel} />
    </>
  );
}
