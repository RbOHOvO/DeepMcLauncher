/** 挂载 v26 的 SVG 分层壁纸，并按帧更新鼠标视差。 */
import { memo, useEffect, useLayoutEffect, useMemo, useRef } from "react";
import { HERO_WALLPAPERS, type ThemeFamily } from "@/assets/wallpapers";

interface HeroProps {
  family: ThemeFamily;
  active: boolean;
  reduceMotion: boolean;
  instanceId: string | null;
}

export const HeroWallpaper = memo(function HeroWallpaper({ family, active, reduceMotion, instanceId }: HeroProps) {
  const markup = useMemo(() => ({ __html: HERO_WALLPAPERS[family] }), [family]);
  const artwork = useRef<SVGSVGElement>(null);
  const previous = useRef<HeroProps | null>(null);

  useLayoutEffect(() => {
    const svg = artwork.current;
    const last = previous.current;
    previous.current = { family, active, reduceMotion, instanceId };
    if (!svg) return;
    svg.classList.remove("wall-enter", "ver-shift");
    if (!active || reduceMotion || matchMedia("(prefers-reduced-motion: reduce)").matches) return;
    const animation = last && last.family !== family ? "wall-enter"
      : last && last.instanceId !== instanceId ? "ver-shift" : null;
    if (!animation) return;
    svg.getBoundingClientRect();
    svg.classList.add(animation);
  }, [family, active, reduceMotion, instanceId]);

  useEffect(() => {
    const svg = artwork.current;
    const home = svg?.parentElement;
    if (!svg || !home || !active || reduceMotion) return;
    const pointer = matchMedia("(hover:hover) and (pointer:fine)");
    const motion = matchMedia("(prefers-reduced-motion: reduce)");
    let frame = 0;
    let curX = 0;
    let curY = 0;
    let targetX = 0;
    let targetY = 0;
    const clampOffset = (value: number) => Math.min(1, Math.max(0, value)) - 0.5;
    const tick = () => {
      frame = 0;
      const dx = targetX - curX;
      const dy = targetY - curY;
      if (Math.abs(dx) < 0.002 && Math.abs(dy) < 0.002) {
        curX = targetX;
        curY = targetY;
        if (curX === 0 && curY === 0) {
          svg.style.removeProperty("--pointer-x");
          svg.style.removeProperty("--pointer-y");
        } else {
          svg.style.setProperty("--pointer-x", `${curX.toFixed(4)}px`);
          svg.style.setProperty("--pointer-y", `${curY.toFixed(4)}px`);
        }
        return;
      }
      curX += dx * 0.22;
      curY += dy * 0.22;
      svg.style.setProperty("--pointer-x", `${curX.toFixed(4)}px`);
      svg.style.setProperty("--pointer-y", `${curY.toFixed(4)}px`);
      frame = requestAnimationFrame(tick);
    };
    const schedule = () => {
      if (!frame) frame = requestAnimationFrame(tick);
    };
    const move = (event: PointerEvent) => {
      if (event.pointerType === "touch" || !pointer.matches || motion.matches) return;
      const box = home.getBoundingClientRect();
      if (!box.width || !box.height) return;
      targetX = clampOffset((event.clientX - box.left) / box.width);
      targetY = clampOffset((event.clientY - box.top) / box.height);
      schedule();
    };
    const leave = () => {
      targetX = 0;
      targetY = 0;
      schedule();
    };
    const reset = () => {
      cancelAnimationFrame(frame);
      frame = 0;
      curX = 0;
      curY = 0;
      targetX = 0;
      targetY = 0;
      svg.style.removeProperty("--pointer-x");
      svg.style.removeProperty("--pointer-y");
    };
    home.addEventListener("pointermove", move, { passive: true });
    home.addEventListener("pointerleave", leave);
    motion.addEventListener("change", reset);
    pointer.addEventListener("change", reset);
    return () => {
      reset();
      home.removeEventListener("pointermove", move);
      home.removeEventListener("pointerleave", leave);
      motion.removeEventListener("change", reset);
      pointer.removeEventListener("change", reset);
    };
  }, [active, reduceMotion]);

  return <svg ref={artwork} id="dmc-hero-sculpture" xmlns="http://www.w3.org/2000/svg"
    viewBox="0 0 920 690" preserveAspectRatio="xMidYMin meet" fill="none" aria-hidden="true"
    dangerouslySetInnerHTML={markup} />;
});
