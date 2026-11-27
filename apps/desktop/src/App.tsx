/** 组合锁定画布、首页、常驻保活工作区、后台预热及审批引导层。 */
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { isTauriRuntime } from "@/api/dmc";
import { BrandRail } from "@/components/BrandRail";
import { FirstRunWizard } from "@/components/FirstRunWizard";
import { GlobalPackDrop } from "@/components/GlobalPackDrop";
import { HomeDock } from "@/components/HomeDock";
import { HomePoster } from "@/components/HomePoster";
import { L3ApprovalModal } from "@/components/L3ApprovalModal";
import { PageSlot } from "@/components/PageSlot";
import { ToastBar } from "@/components/ToastBar";
import { WindowChrome } from "@/components/WindowChrome";
import { prewarmInstanceWorkspace, prewarmLauncherData } from "@/state/prewarm";
import { useAppStore } from "@/state/store";
import type { NavPage } from "@/state/types";

type SubPage = Exclude<NavPage, "home">;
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
    const resize = () => {
      const scale = Math.min(window.innerWidth / 1672, window.innerHeight / 941);
      if (!scale) return;
      element.style.left = `${Math.round((window.innerWidth - 1672 * scale) / 2)}px`;
      element.style.top = `${Math.round((window.innerHeight - 941 * scale) / 2)}px`;
      element.style.transform = `scale(${scale})`;
    };
    resize();
    window.addEventListener("resize", resize);
    return () => window.removeEventListener("resize", resize);
  }, []);
  return sheet;
}

export default function App() {
  const { state } = useAppStore();
  const { page, config, instances, accounts, initialized, pendingL3 } = state;
  const sheet = useSheetSize();
  const position = instances.findIndex(({ id }) => id === state.selectedInstanceId);
  const instance = instances[position];
  const [dismissed, setDismissed] = useState(wizardWasDismissed);
  const [tick, setTick] = useState(false);
  const [visited, setVisited] = useState<SubPage[]>([]);
  const lastPage = useRef(page);
  const prefetched = useRef(false);
  const approving = pendingL3.length > 0;
  const showWizard = isTauriRuntime() && initialized && !!config && !dismissed
    && !instances.length && !accounts.accounts.length;
  const inert = approving || showWizard;

  useLayoutEffect(() => {
    if (page !== "home") {
      setVisited((prev) => prev.includes(page) ? prev : [...prev, page]);
    }
    if (lastPage.current === page) return;
    lastPage.current = page;
    setTick((previous) => !previous);
  }, [page]);

  useEffect(() => {
    if (!initialized || prefetched.current) return;
    prefetched.current = true;
    const mirrors = config?.mirrors;
    const hasAnyMirror = Boolean((mirrors?.bmclapi.enabled ?? true) || (mirrors?.mojang.enabled ?? true));
    prewarmLauncherData({
      selectedInstance: instance,
      aiEnabled: state.capabilities.features.ai_workbench,
      hasAnyMirror,
    });
  }, [initialized, instance, config?.mirrors, state.capabilities.features.ai_workbench]);

  useEffect(() => {
    if (!initialized || !state.selectedInstanceId) return;
    prewarmInstanceWorkspace(state.selectedInstanceId);
  }, [initialized, state.selectedInstanceId]);

  const closeWizard = useCallback(() => {
    setDismissed(true);
    try { localStorage.setItem(WIZARD_KEY, "done"); } catch { /* 引导在当前窗口仍已关闭。 */ }
  }, []);

  return (
    <div id="sheet" ref={sheet} data-mode={page === "home" ? "home" : "sub"}>
      <BrandRail inert={inert} />
      <main className="stage" inert={inert}>
        <HomePoster active={page === "home"} tick={tick} instance={instance} position={position} />
        {visited
          .filter((sub) => sub !== "assistant" || state.capabilities.features.ai_workbench)
          .map((sub) => <PageSlot key={sub} page={sub} active={page === sub} tick={tick} />)}
      </main>
      <HomeDock active={page === "home"} instance={instance} position={position} inert={inert || page !== "home"} />
      <GlobalPackDrop />
      {showWizard && <FirstRunWizard onClose={closeWizard} inert={approving} />}
      <ToastBar />
      <L3ApprovalModal />
      <WindowChrome />
    </div>
  );
}
