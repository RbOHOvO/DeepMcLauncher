//! 首页启动底栏、账号快速切换入口、直达版本管理与桌面启动命令。
import { preloadOnIntent } from "@/components/preloadable";
import { AccountPopover } from "./shellOverlays";
import { memo, Suspense, useCallback, useEffect, useRef, useState } from "react";
import { toDmcError } from "@/api/dmc";
import type { InstanceRecord, McLaunchStageEvent } from "@/api/types";
import { useAppActions, useAppSelector } from "@/state/store";
import { useInstallingInstanceIds } from "@/pages/downloads/installTracker";
import { launchGame, launchStatus } from "@/pages/versions/runHistory";
import { withPrewarmData } from "@/state/idle";
import { accountChannelSub, resolveActiveAccount } from "./accountHelpers";
import { instanceNumber } from "./HomePoster";
import { warmPage } from "./workspaceRoutes";
import { PixelFace } from "./PixelFace";

function LaunchProgress({ stage, status, instanceName }: {
  stage?: McLaunchStageEvent; status: string; instanceName: string;
}) {
  const pct = stage?.progress ?? 10;
  const litPips = Math.max(1, Math.min(16, Math.round((pct / 100) * 16)));
  const completedPips = pct === 100 ? litPips : litPips - 1;
  return <div className="launch-progress">
    <div className="progress-grid launch-prog" style={{ height: 92 }}>
      <div className="track" role="progressbar" aria-label="启动进度" aria-valuenow={pct}>
        <div className="fill" style={{ width: `${pct}%` }} />
      </div>
      <div className="progress-bottom">
        <div className="launch-meta"><p id="launch-status" role="status">{stage?.label_zh ?? status}</p>
          <p id="launch-tip">{stage?.stage === "window_ready" ? `「${instanceName}」游戏窗口已就绪` : `正在拉起「${instanceName}」游戏进程`}</p>
        </div>
        <div className="launch-right-ctl"><div className="launch-pips prog-squares" aria-hidden="true">
          {Array.from({ length: 16 }, (_, index) => <i key={index}
            className={`launch-pip${index < completedPips ? " pass" : index < litPips ? " now" : ""}`} />)}
        </div></div>
      </div>
      <span className="percent" aria-hidden="true">{pct}%</span>
    </div>
  </div>;
}

interface HomeDockProps {
  active: boolean;
  instance: InstanceRecord | undefined;
  position: number;
  inert: boolean;
}

export const HomeDock = memo(function HomeDock({ active, instance, position, inert }: HomeDockProps) {
  const initialized = useAppSelector((s) => s.initialized);
  const accountList = useAppSelector((s) => s.accounts);
  const instanceCount = useAppSelector((s) => s.instances.length);
  const aiAvailable = useAppSelector((s) => s.capabilities.features.ai_workbench);
  const stage = useAppSelector((s) => instance ? s.launchStages[instance.id] : undefined);
  const starting = useAppSelector((s) => s.runningInstances.some((run) => run.instance_id === instance?.id && run.state === "STARTING"));
  const activeRun = useAppSelector((s) => s.runningInstances.find((run) => run.instance_id === instance?.id && run.state === "RUNNING"));
  const { navigate, openVersionTab, openVersionAssistant, pushToast } = useAppActions();
  const { accounts, default_account_id } = accountList;
  const { active: account, status } = resolveActiveAccount(accounts, default_account_id, instance);
  const missingBinding = status === "bound_missing";
  const accountLabel = account?.username ?? (initialized ? (accounts.length ? "选择账号" : "添加账号") : "\u00A0");
  const accountSub = account ? accountChannelSub(account) : (initialized ? accountChannelSub(account) : "\u00A0");
  // Keep a visited popover mounted so closing it preserves in-flight login work.
  const [accountOpen, setAccountOpen] = useState<boolean | null>(null);
  const [launchingIds, setLaunchingIds] = useState<ReadonlySet<string>>(() => new Set());
  const accountButton = useRef<HTMLButtonElement>(null);
  const panel = useRef<HTMLElement>(null);
  const number = instance ? instanceNumber(instance, position) : (initialized ? "00" : "\u00A0");
  const countLabel = instance
    ? `${String(position + 1).padStart(2, "0")}/${String(instanceCount).padStart(2, "0")}`
    : (initialized ? "00/00" : "\u00A0");

  const installingIds = useInstallingInstanceIds();
  const installingThis = Boolean(instance && installingIds.has(instance.id));
  const launching = Boolean(instance && launchingIds.has(instance.id));
  // 就绪事件由 store 短暂保留，进度条随该事件清除而退出。
  const busy = launching || starting || Boolean(stage);
  const launchLabel = activeRun ? "该版本正在运行，点击查看运行日志"
    : installingThis ? "该版本正在安装中，可切换其他版本启动" : "启动游戏";

  const closeAccountPanel = useCallback(() => {
    setAccountOpen(false);
    accountButton.current?.focus();
  }, []);

  useEffect(() => {
    if (!active && accountOpen) setAccountOpen(false);
  }, [active, accountOpen]);

  useEffect(() => {
    if (!accountOpen) return;
    const dismiss = (event: PointerEvent) => {
      if (event.target instanceof Node && !panel.current?.contains(event.target)
        && !accountButton.current?.contains(event.target)) setAccountOpen(false);
    };
    document.addEventListener("pointerdown", dismiss);
    return () => document.removeEventListener("pointerdown", dismiss);
  }, [accountOpen]);

  function openVersionsFromHome() {
    if (accountOpen) setAccountOpen(false);
    try { sessionStorage.setItem("dmc.versions.fromHome", "1"); } catch { /* 仍可切入版本页。 */ }
    navigate("versions");
  }

  async function handleLaunchClick() {
    if (!instance || busy) return;
    const instanceId = instance.id;
    if (activeRun) {
      openVersionTab(instanceId, 5, activeRun.run_id);
      return;
    }
    if (installingThis) return;
    if (missingBinding) {
      setAccountOpen(true);
      pushToast({ tone: "info", message: "当前版本绑定的账号已被移除，请先重新选择账号" });
      return;
    }
    setLaunchingIds((prev) => new Set(prev).add(instanceId));
    try {
      await launchGame(instance);
    } catch (failure) {
      pushToast({ tone: "error", message: "启动游戏失败", error: toDmcError(failure) });
    } finally {
      setLaunchingIds((prev) => {
        const next = new Set(prev);
        next.delete(instanceId);
        return next;
      });
    }
  }

  return (
    <>
      <footer className={`dock${busy ? " busy" : ""}`} aria-label="启动控制台" aria-hidden={!active} inert={inert}>
        <button type="button" className={missingBinding ? "account account-missing" : "account"}
          data-pop="account" aria-haspopup="dialog" aria-controls="panel"
          aria-expanded={!!accountOpen} ref={accountButton} title="切换或添加游戏账号"
          {...preloadOnIntent(AccountPopover.preload)}
          onClick={() => setAccountOpen((prev) => !prev)}>
          <PixelFace className="avatar" id="player-face" identity={account?.uuid} skinUrl={account?.skin_url} />
          <span className="account-text">
            <b id="account-name">{missingBinding ? "绑定账号已移除" : accountLabel}</b>
            <small id="account-type">{missingBinding ? "点击重新选择" : accountSub}</small>
          </span>
        </button>
        <i className="dock-rule" aria-hidden="true" />
        <div inert={busy} className={`dock-actions${aiAvailable ? "" : " no-assistant"}`}>
          <button type="button" className="dock-action quick" title="进入版本管理与选择界面"
            {...preloadOnIntent(() => {
              warmPage("versions");
              if (instance) withPrewarmData((data) => data.prewarmInstanceWorkspace(instance.id));
            })}
            onClick={openVersionsFromHome}>
            <span className="action-mark"><span id="quick-id">{number}</span></span>
            <span className="action-label" id="quick-label">
              {instance ? `${instance.name} · ${instance.game.mc_version}` : (initialized ? "选择或安装版本" : "\u00A0")}
            </span>
            <span className="quick-index" aria-hidden="true">
              <span id="quick-count">{countLabel}</span>
              <svg viewBox="0 0 9 16" fill="none" stroke="currentColor" strokeWidth="1.7"><path d="M2 3 7 8 2 13" /></svg>
            </span>
          </button>
          {aiAvailable && <button type="button" className="dock-action config" disabled={!instance}
            title="进入当前版本专属的助手项目空间"
            {...preloadOnIntent(() => {
              warmPage("assistant");
              withPrewarmData((data) => data.prewarmAssistantPage(instance?.id));
            })}
            onClick={() => { if (instance) openVersionAssistant(instance.id); }}>
            <svg aria-hidden="true" viewBox="0 0 34 34"><path fill="currentColor" fillRule="evenodd"
              d="M17 0 34 17 17 34 0 17ZM11 12H24L21 15.5H8ZM13 18.5H22L19 22H10Z" /></svg>
            <span className="action-label">版本助手</span>
          </button>}
          <button type="button" className="dock-action launch" id="launch"
            disabled={!instance || busy || (!activeRun && installingThis)}
            aria-label={launchLabel} title={launchLabel} onClick={() => void handleLaunchClick()}>
            {activeRun ? <span>运行中</span> : installingThis ? <span className="launch-installing">正在安装…</span> : <>
              <svg className="play" viewBox="0 0 34 39" shapeRendering="geometricPrecision" aria-hidden="true">
                <polygon points="0,0 34,19.5 0,39" fill="currentColor" />
              </svg>
              <svg className="launch-word" viewBox="0 0 172 44" aria-hidden="true">
                <text x="0" y="22" textLength="172" lengthAdjust="spacingAndGlyphs">LAUNCH</text>
              </svg>
            </>}
          </button>
        </div>
        {busy && instance && <LaunchProgress stage={stage} status={launchStatus(instance)} instanceName={instance.name} />}
      </footer>
      <Suspense fallback={null}>
        {accountOpen !== null && <AccountPopover.Component instance={instance} open={active && accountOpen} inert={inert}
          panelRef={panel} onClose={closeAccountPanel} />}
      </Suspense>
    </>
  );
});
