/** 使用锁定稿的字形测量、按版本推导 Java 主版本与实时模组数量构建首页版本海报。 */
import { useCallback, useLayoutEffect, useMemo, useRef } from "react";
import { dmcCall } from "@/api/dmc";
import type { InstanceRecord } from "@/api/types";
import { themeFamily } from "@/assets/wallpapers";
import { expectedJavaMajor } from "@/pages/downloads/dlMeta";
import { modListKey, useCachedQuery } from "@/state/dataCache";
import { useAppStore } from "@/state/store";
import { HeroWallpaper } from "./HeroWallpaper";
import { HomeRunRail } from "./HomeRunRail";

export function instanceNumber(instance: InstanceRecord | undefined, position: number): string {
  return instance && /^\d{2}$/.test(instance.id) ? instance.id : String(position + 1).padStart(2, "0");
}

function fitLettering(glyphs: SVGTextElement, padding: number, measure?: CanvasRenderingContext2D) {
  const box = glyphs.getBBox();
  const frame = glyphs.ownerSVGElement?.viewBox.baseVal;
  if (!frame || !box.width || !box.height) return;
  let { x, y, width, height } = box;
  if (measure) {
    const style = getComputedStyle(glyphs);
    measure.font = `${style.fontWeight} ${style.fontSize} ${style.fontFamily}`;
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
  tick: boolean;
  instance: InstanceRecord | undefined;
  position: number;
}

export function HomePoster({ active, tick, instance, position }: PosterProps) {
  const { state } = useAppStore();
  const title = useRef<SVGTextElement>(null);
  const index = useRef<SVGTextElement>(null);
  const shownNumber = instanceNumber(instance, position);
  const measure = useMemo(() => document.createElement("canvas").getContext("2d"), []);
  const ui = state.config?.ui;
  const instanceId = instance?.id;
  const last = useRef(instanceId);
  const fittedNumber = useRef<string | null>(null);
  const loadMods = useCallback(
    () => dmcCall<unknown[]>("mod.list", { instance_id: instanceId! }),
    [instanceId],
  );
  const modsQuery = useCachedQuery<unknown[]>(instanceId ? modListKey(instanceId) : null, loadMods);
  const modCount = modsQuery.data ? modsQuery.data.length : null;

  useLayoutEffect(() => {
    const glyphs = index.current;
    const wordmark = title.current;
    const label = glyphs?.ownerSVGElement;
    const shifted = last.current !== instanceId;
    last.current = instanceId;
    if (!glyphs || !wordmark || !label || !active) return;
    let enabled = true;
    if (fittedNumber.current !== shownNumber) {
      const fit = () => {
        if (!enabled) return;
        fitLettering(wordmark, 1, measure ?? undefined);
        fitLettering(glyphs, 1.4, measure ?? undefined);
      };
      fit();
      void document.fonts.ready.then(fit);
      fittedNumber.current = shownNumber;
    }
    label.classList.remove("stamp-enter");
    if (shifted && !ui?.reduce_motion && !matchMedia("(prefers-reduced-motion: reduce)").matches) {
      label.getBoundingClientRect();
      label.classList.add("stamp-enter");
    }
    return () => { enabled = false; };
  }, [active, instanceId, shownNumber, measure, ui?.reduce_motion]);

  const game = instance?.game;
  const loader = game ? [game.loader.toUpperCase(), game.loader_version].filter(Boolean).join(" ") : "";
  const neededJava = game ? expectedJavaMajor(game.mc_version) : undefined;
  const matchedJava = neededJava !== undefined
    ? state.java.find((item) => item.major_version === neededJava)?.major_version ?? neededJava
    : undefined;
  const core = game ? [game.mc_version, loader, matchedJava !== undefined && `JAVA ${matchedJava}`].filter(Boolean).join(" · ")
    : "从下载页安装游戏核心";
  const running = state.runningInstances.some((entry) => entry.instance_id === instanceId);
  const health = !instance
    ? (state.initialized ? "等待安装" : "正在读取")
    : modCount !== null
      ? (running ? `${modCount} 模组 · 运行中` : `${modCount} 模组正常`)
      : (running ? "运行中" : "已安装");
  const cross = `cross${tick ? " tick" : ""}`;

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
      <svg className="index" viewBox="0 0 320 261" preserveAspectRatio="none" shapeRendering="geometricPrecision" role="img" aria-label={`版本 ${shownNumber}`}>
        <text ref={index} id="index-glyphs" x="0" y="0" fill="none" stroke="var(--ink)" strokeWidth="2.2"
          strokeLinejoin="round" strokeLinecap="round" textRendering="geometricPrecision"
          vectorEffect="non-scaling-stroke">{shownNumber}</text>
      </svg>
      <i className={cross} aria-hidden="true" style={{ left: 78, top: "5.59392%" }} />
      <i className={cross} aria-hidden="true" style={{ left: "38.63049%", top: "91.16022%", width: 30, height: 30 }} />
      <h1 className="meta" id="version-name">{instance?.name ?? "版本目录为空"}</h1>
      <i className="meta rule" style={{ top: "82.0442%" }} />
      <p className="meta" id="core-line">{core}</p>
      <i className="meta rule" style={{ top: "calc(88.39779% + 4px)" }} />
      <p className="meta health"><span id="health-line">{health}{instance && ui?.fun_kaomoji ? " ^_^" : ""}</span>
        <span id="ram-line">{instance && `${(instance.runtime.max_memory_mb / 1024).toFixed(1)} GB`}</span></p>
      <HomeRunRail />
    </section>
  );
}
