//! 组合锁定画布、首页、零等待常驻工作区、分层空闲预热及审批引导层。
import { AccountPopover, CrashDiagnosisCard, CloseGuardModal, FirstRunWizard, L3ApprovalModal } from "@/components/shellOverlays";
import { Suspense, useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { isTauriRuntime } from "@/api/dmc";
import { BrandRail } from "@/components/BrandRail";
import { ContextMenuProvider } from "@/components/ContextMenu";
import { GlobalPackDrop } from "@/components/GlobalPackDrop";
import { HomeDock } from "@/components/HomeDock";
import { HomePoster } from "@/components/HomePoster";
import { PageSlot } from "@/components/PageSlot";
import { routes, warmPanels, type SubPage } from "@/components/workspaceRoutes";
import { ToastBar } from "@/components/ToastBar";
import { WindowChrome } from "@/components/WindowChrome";
import { scheduleIdle, withPrewarmData } from "@/state/idle";
import { shallowEqual, useAppSelector } from "@/state/store";

const subPages: readonly SubPage[] = ["versions", "downloads", "settings", "assistant"];
const WIZARD_KEY = "deepminecraft.first-run.v1";

function wizardWasDismissed() {
  try { return localStorage.getItem(WIZARD_KEY) === "done"; }
  catch { return false; }
}

function useSheetSize() {
  const sheet = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const element = sheet.current;
    if (!element) return;
    let frame = 0;
    const apply = () => {
      frame = 0;
      const scale = Math.min(window.innerWidth / 1672, window.innerHeight / 941);
      if (!scale) return;
      element.removeAttribute("data-scale-mode");
      element.style.zoom = "";
      element.style.left = `${Math.round((window.innerWidth - 1672 * scale) / 2)}px`;
      element.style.top = `${Math.round((window.innerHeight - 941 * scale) / 2)}px`;
      element.style.transform = `scale(${scale})`;
    };
    const onResize = () => {
      if (frame) return;
      frame = window.requestAnimationFrame(apply);
    };
    apply();
    window.addEventListener("resize", onResize);
    return () => {
      window.removeEventListener("resize", onResize);
      if (frame) window.cancelAnimationFrame(frame);
    };
  }, []);
  return sheet;
}

export default function App() {
  const { page, pageTick, visitedPages, instances, selectedInstanceId, initialized, approving,
    hasAccounts, hasConfig, mirrors, aiEnabled, closeGuard, hasCrashAlert } = useAppSelector((s) => ({
    page: s.page, pageTick: s.pageTick, visitedPages: s.visitedPages, instances: s.instances,
    selectedInstanceId: s.selectedInstanceId, initialized: s.initialized, approving: s.pendingL3.length > 0,
    hasAccounts: s.accounts.accounts.length > 0, hasConfig: !!s.config, mirrors: s.config?.mirrors,
    aiEnabled: s.capabilities.features.ai_workbench, closeGuard: s.closeGuard, hasCrashAlert: Boolean(s.crashAlert),
  }), shallowEqual);
  const sheet = useSheetSize();
  const position = instances.findIndex(({ id }) => id === selectedInstanceId);
  const instance = instances[position];
  const [dismissed, setDismissed] = useState(wizardWasDismissed);
  const mcVersion = instance?.game.mc_version;
  const hasAnyMirror = Boolean((mirrors?.bmclapi.enabled ?? true) || (mirrors?.mojang.enabled ?? true));
  const showWizard = isTauriRuntime() && initialized && hasConfig && !dismissed
    && !instances.length && !hasAccounts;
  const inert = approving || showWizard;

  useEffect(() => {
    const element = sheet.current;
    if (!element) return;
    const syncVisibility = () => {
      if (document.hidden) element.setAttribute("data-window-hidden", "true");
      else element.removeAttribute("data-window-hidden");
    };
    syncVisibility();
    document.addEventListener("visibilitychange", syncVisibility);
    return () => {
      document.removeEventListener("visibilitychange", syncVisibility);
      element.removeAttribute("data-window-hidden");
    };
  }, [sheet]);

  useEffect(() => {
    if (!initialized || showWizard) return;
    return withPrewarmData(({ prewarmLauncherData }) => prewarmLauncherData({
      selectedInstance: selectedInstanceId && mcVersion ? { id: selectedInstanceId, game: { mc_version: mcVersion } } : undefined,
      aiEnabled, hasAnyMirror,
    }));
  }, [initialized, showWizard, selectedInstanceId, mcVersion, aiEnabled, hasAnyMirror]);

  useEffect(() => {
    if (!initialized || showWizard) return;
    const routesAndOverlays = scheduleIdle(() => {
      for (const sub of subPages) {
        if (sub !== "assistant" || aiEnabled) void routes[sub].preload();
      }
      for (const overlay of [AccountPopover, L3ApprovalModal, CrashDiagnosisCard, CloseGuardModal]) {
        void overlay.preload();
      }
    }, 50);
    const libraryAndMarket = scheduleIdle(() => {
      warmPanels("versions");
      warmPanels("downloads");
    }, 180);
    const settingsAndAssistant = scheduleIdle(() => {
      warmPanels("settings");
      if (aiEnabled) warmPanels("assistant");
    }, 320);
    return () => {
      routesAndOverlays();
      libraryAndMarket();
      settingsAndAssistant();
    };
  }, [initialized, showWizard, aiEnabled]);

  useEffect(() => {
    if (!initialized && !dismissed && isTauriRuntime() && !instances.length && !hasAccounts) {
      return scheduleIdle(FirstRunWizard.preload, 50);
    }
  }, [initialized, dismissed, instances.length, hasAccounts]);

  useEffect(() => {
    if (!initialized || !selectedInstanceId) return;
    return withPrewarmData(({ prewarmInstanceWorkspace }) => prewarmInstanceWorkspace(selectedInstanceId));
  }, [initialized, selectedInstanceId]);

  const closeWizard = useCallback(() => {
    setDismissed(true);
    try { localStorage.setItem(WIZARD_KEY, "done"); } catch { /* 引导在当前窗口仍已关闭。 */ }
  }, []);

  return (
    <div id="sheet" ref={sheet} data-page-tick={pageTick} data-mode={page === "home" ? "home" : "sub"}>
      <ContextMenuProvider>
        <BrandRail inert={inert} />
        <main className="stage" inert={inert}>
          <HomePoster active={page === "home"} instance={instance} position={position} />
          {subPages
            .filter((sub) => visitedPages.includes(sub))
            .map((sub) => <PageSlot key={sub} page={sub} active={page === sub} />)}
        </main>
        <HomeDock active={page === "home"} instance={instance} position={position} inert={inert || page !== "home"} />
        <GlobalPackDrop />
        <Suspense fallback={null}>
          {showWizard && <FirstRunWizard.Component onClose={closeWizard} inert={approving} />}
        </Suspense>
        <Suspense fallback={null}>{hasCrashAlert && <CrashDiagnosisCard.Component inert={inert} />}</Suspense>
        <ToastBar />
        <Suspense fallback={null}>{approving && <L3ApprovalModal.Component />}</Suspense>
        <WindowChrome />
        <Suspense fallback={null}>{closeGuard && <CloseGuardModal.Component request={closeGuard} />}</Suspense>
      </ContextMenuProvider>
    </div>
  );
}
