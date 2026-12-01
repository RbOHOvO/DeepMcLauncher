/** 使用锁定稿的字形测量、按版本推导 Java 主版本与实时模组数量构建首页版本海报。 */
import { memo, useCallback, useLayoutEffect, useMemo, useRef } from "react";
import { dmcCall } from "@/api/dmc";
import type { InspectionAnomaly, InstanceRecord } from "@/api/types";
import { themeFamily } from "@/assets/wallpapers";
import { expectedJavaMajor } from "@/pages/downloads/dlMeta";
import { useInstallingInstanceIds } from "@/pages/downloads/installTracker";
import { jarInspectKey, modListKey, useCachedQuery } from "@/state/dataCache";
import { countActiveAnomaliesOrNull, useIgnoredDeps } from "@/state/ignoredDeps";
import { useLauncherPrefs } from "@/state/launcherPrefs";
import { shallowEqual, useAppActions, useAppSelector } from "@/state/store";
import { formatMemory } from "@/utils/format";
import { HeroWallpaper } from "./HeroWallpaper";
import { HomeRunRail } from "./HomeRunRail";
import { RegistrationCross } from "./RegistrationCross";

export function instanceNumber(instance: InstanceRecord | undefined, position: number): string {
  return instance && /^\d{2}$/.test(instance.id) ? instance.id : String(position + 1).padStart(2, "0");
}

function fitLettering(
  glyphs: SVGTextElement,
  padding: number,
  designFontPx: number,
  measure?: CanvasRenderingContext2D,
) {
  const box = glyphs.getBBox();
  const frame = glyphs.ownerSVGElement?.viewBox.baseVal;
  if (!frame || !box.width || !box.height) return;
  let { x, y, width, height } = box;
  if (measure) {
    const style = getComputedStyle(glyphs);
    measure.font = `${style.fontWeight} ${designFontPx}px ${style.fontFamily}`;
    if ("letterSpacing" in measure) measure.letterSpacing = style.letterSpacing;
    const dimensions = measure.measureText(glyphs.textContent ?? "");
    const inkWidth = dimensions.actualBoundingBoxRight + dimensions.actualBoundingBoxLeft;
    const inkHeight = dimensions.actualBoundingBoxAscent + dimensions.actualBoundingBoxDescent;
    if (inkWidth > 0) { x = -dimensions.actualBoundingBoxLeft; width = inkWidth; }
    if (inkHeight > 0) { y = -dimensions.actualBoundingBoxAscent; height = inkHeight; }
  }
  const sx = (frame.width - 2 * padding) / width;
  const sy = (frame.height - 2 * padding) / height;
  glyphs.setAttribute("transform", `matrix(${sx} 0 0 ${sy} ${padding - sx * x} ${padding - sy * y})`);
}

interface PosterProps {
  active: boolean;
  instance: InstanceRecord | undefined;
  position: number;
}

interface PosterInspectLite {
  summary?: { error_count?: number };
  anomalies?: InspectionAnomaly[];
}

export const HomePoster = memo(function HomePoster({ active, instance, position }: PosterProps) {
  const instanceId = instance?.id;
  const { runtimes, ui, defaultMemory, initialized, running } = useAppSelector((s) => ({
    runtimes: s.java,
    ui: s.config?.ui,
    defaultMemory: s.config?.default_memory_mb,
    initialized: s.initialized,
    running: s.runningInstances.some((run) => run.instance_id === instanceId),
  }), shallowEqual);
  const { openVersionTab } = useAppActions();
  const prefs = useLauncherPrefs();
  const title = useRef<SVGTextElement>(null);
  const index = useRef<SVGTextElement>(null);
  const shownNumber = initialized ? instanceNumber(instance, position) : "";
  const measure = useMemo(() => document.createElement("canvas").getContext("2d"), []);
  const wordmarkFitted = useRef(false);
  const fittedNumber = useRef<string | null>(null);
  const previousVisibleId = useRef<string | undefined>(undefined);
  const loadMods = useCallback(
    () => dmcCall<unknown[]>("mod.list", { instance_id: instanceId! }),
    [instanceId],
  );
  const loadInspect = useCallback(
    () => dmcCall<PosterInspectLite>("jar.inspect", { instance_id: instanceId! }),
    [instanceId],
  );
  const modsQuery = useCachedQuery<unknown[]>(instanceId ? modListKey(instanceId) : null, loadMods);
  const inspectQuery = useCachedQuery<PosterInspectLite>(instanceId ? jarInspectKey(instanceId) : null, loadInspect);
  const ignoredDeps = useIgnoredDeps(instanceId);
  const modCount = modsQuery.data ? modsQuery.data.length : null;
  const inspectData = inspectQuery.data;
  const errorCount = countActiveAnomaliesOrNull(inspectData?.anomalies, ignoredDeps)
    ?? inspectData?.summary?.error_count ?? null;

  // 仅在真实字体解码完成后一次性测量标题字形，避免首帧回退字体测量后再跳变一次矩阵。
  useLayoutEffect(() => {
    const wordmark = title.current;
    if (!wordmark || !active || wordmarkFitted.current) return;
    let alive = true;
    const fitTitle = () => {
      if (!alive || wordmarkFitted.current) return;
      fitLettering(wordmark, 1, 196, measure ?? undefined);
      wordmark.style.visibility = "";
      wordmarkFitted.current = true;
    };
    const fonts = typeof document !== "undefined" && "fonts" in document ? document.fonts : undefined;
    const ready = !fonts || fonts.check('800 196px "Barlow Condensed"', "DEEPMINECRAFT");
    if (ready) {
      fitTitle();
      return () => { alive = false; };
    }
    wordmark.style.visibility = "hidden";
    void fonts.load('800 196px "Barlow Condensed"', "DEEPMINECRAFT")
      .catch(() => undefined)
      .then(() => {
        if (!alive) return;
        fitTitle();
      });
    return () => { alive = false; };
  }, [active, measure]);

  useLayoutEffect(() => {
    const glyphs = index.current;
    if (!glyphs || !active || !shownNumber) return;
    if (fittedNumber.current !== shownNumber) {
      fitLettering(glyphs, 2, 300, measure ?? undefined);
      fittedNumber.current = shownNumber;
    }
  }, [active, shownNumber, measure]);

  useLayoutEffect(() => {
    const label = index.current?.ownerSVGElement;
    if (!label) return;
    const wasStamped = label.classList.contains("stamp-enter");
    label.classList.remove("stamp-enter");
    if (!active || !initialized) return;
    const previous = previousVisibleId.current;
    previousVisibleId.current = instanceId;
    if (!previous || !instanceId || previous === instanceId || ui?.reduce_motion
      || matchMedia("(prefers-reduced-motion: reduce)").matches) return;
    // 连续切换时先提交上一枚印记的移除，让同名动画从头播放。
    if (wasStamped) label.getBoundingClientRect();
    label.classList.add("stamp-enter");
  }, [active, initialized, instanceId, ui?.reduce_motion]);

  const game = instance?.game;
  const loader = game ? [game.loader.toUpperCase(), game.loader_version].filter(Boolean).join(" ") : "";
  const neededJava = game ? expectedJavaMajor(game.mc_version) : undefined;
  const customJavaPath = instance?.runtime.java_mode === "custom" ? instance.runtime.java_path.trim() : "";
  const matchedJava = runtimes.find((item) => customJavaPath ? item.path === customJavaPath : item.major_version === neededJava);
  const javaLabel = neededJava === undefined ? ""
    : matchedJava || customJavaPath ? `JAVA ${matchedJava?.major_version ?? neededJava}`
    : initialized ? `JAVA ${neededJava} · 需下载` : "";
  const core = !initialized ? "\u00A0"
    : game ? [game.mc_version, loader, javaLabel].filter(Boolean).join("\u2009·\u2009")
    : "从下载页安装游戏核心";
  const installingIds = useInstallingInstanceIds();
  const installing = Boolean(instanceId && installingIds.has(instanceId));
  const hasAnomaly = Boolean(instance && !installing && !running && errorCount !== null && errorCount > 0);
  const healthSettling = Boolean(
    instance && !installing && !running
    && ((modsQuery.loading && modCount === null) || (inspectQuery.loading && errorCount === null && !inspectQuery.error)),
  );
  let health = initialized ? "等待安装" : "正在读取";
  if (instance) {
    if (installing) health = "正在安装…";
    else if (running) health = modCount === null ? "运行中" : `${modCount} 模组\u2009·\u2009运行中`;
    else if (healthSettling) health = "正在读取";
    else if (modCount !== null && errorCount === null) health = `${modCount} 模组\u2009·\u2009待体检`;
    else if (hasAnomaly) health = modCount === null ? `${errorCount} 项异常` : `${modCount} 模组\u2009·\u2009${errorCount} 异常`;
    else health = modCount === null ? "已安装" : `${modCount} 模组正常`;
  }

  return (
    <section
      className={`page ${active ? "page-active" : "page-hidden"}`}
      id="home"
      aria-label="首页"
      aria-hidden={!active}
      inert={!active}
    >
      <HeroWallpaper family={themeFamily(ui?.accent)} active={active} reduceMotion={ui?.reduce_motion ?? false}
        instanceId={instanceId ?? null} />
      <svg className="wordmark" viewBox="0 0 919 160" preserveAspectRatio="none" role="img" aria-label="DEEPMINECRAFT">
        <text ref={title} id="title-glyphs" x="0" y="0">DEEPMINECRAFT</text>
      </svg>
      <svg className="index" viewBox="0 0 320 261" role="img" aria-label={shownNumber ? `版本 ${shownNumber}` : "正在读取版本"}>
        {/* 不使用 vectorEffect="non-scaling-stroke" 与 geometricPrecision，避免 macOS WKWebView 在缩放画布下反复重绘镂空字形描边闪烁。 */}
        <text ref={index} id="index-glyphs" x="0" y="0" fill="none" stroke="var(--ink)" strokeWidth="2.05"
          strokeLinejoin="round" strokeLinecap="round">{shownNumber}</text>
      </svg>
      <RegistrationCross style={{ left: 78, top: "5.59392%" }} />
      <RegistrationCross style={{ left: "38.63049%", top: "91.16022%", width: 30, height: 30 }} />
      <h1 className="meta" id="version-name">{initialized ? (instance?.name ?? "版本目录为空") : "\u00A0"}</h1>
      <i className="meta rule" style={{ top: "82.0442%" }} />
      <p className="meta" id="core-line">{core}</p>
      <i className="meta rule" style={{ top: "calc(88.39779% + 4px)" }} />
      <p className="meta health">
        {instance && hasAnomaly ? (
          <button type="button" id="health-line" className="health-btn has-warn" title="查看版本体检"
            onClick={() => openVersionTab(instance.id, 0)}>{health}</button>
        ) : (
          <span id="health-line">{health}{instance && ui?.fun_kaomoji && errorCount !== null ? " ^_^" : ""}</span>
        )}
        <span id="ram-line">{instance && (instance.runtime.memory_mode === "global"
          ? ((defaultMemory ?? prefs.defaultMemoryMb) >= 512
            ? formatMemory(defaultMemory ?? prefs.defaultMemoryMb)
            : "自动内存")
          : instance.runtime.memory_mode === "auto" ? "自动内存" : formatMemory(instance.runtime.max_memory_mb))}</span></p>
      <HomeRunRail />
    </section>
  );
});
