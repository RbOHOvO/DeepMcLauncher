//! 导航提交时同步转动的套准十字（使用 rAF 驱动 2D transform，避免 CSS transition:transform 触发 WKWebView 整窗合成层升降级）。
import { useEffect, useRef, type CSSProperties } from "react";
import { useAppSelector } from "@/state/store";

const DURATION_MS = 200;

export function RegistrationCross({ className = "cross", style }: { className?: string; style?: CSSProperties }) {
  const tick = useAppSelector((state) => state.pageTick);
  const reduceMotion = useAppSelector((state) => state.config?.ui.reduce_motion ?? false);
  const ref = useRef<HTMLElement>(null);
  const mounted = useRef(false);
  const angleRef = useRef(tick ? 90 : 0);
  const rightAnchored = className.includes("cross-r") || style?.right !== undefined;

  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const base = rightAnchored ? "translateY(-50%)" : "translate(-50%,-50%)";
    const target = tick ? 90 : 0;
    const setAngle = (deg: number) => {
      angleRef.current = deg;
      el.style.transform = deg === 0 ? base : `${base} rotate(${deg.toFixed(2)}deg)`;
    };
    const reduced = reduceMotion
      || (typeof matchMedia === "function" && matchMedia("(prefers-reduced-motion: reduce)").matches);
    if (!mounted.current || reduced) {
      mounted.current = true;
      setAngle(target);
      return;
    }
    const startAngle = angleRef.current;
    if (startAngle === target) return;
    const startAt = performance.now();
    let frame = 0;
    const step = (now: number) => {
      const t = Math.min(1, (now - startAt) / DURATION_MS);
      const eased = 1 - (1 - t) ** 3;
      setAngle(startAngle + (target - startAngle) * eased);
      if (t < 1) frame = requestAnimationFrame(step);
    };
    frame = requestAnimationFrame(step);
    return () => cancelAnimationFrame(frame);
  }, [tick, reduceMotion, rightAnchored]);

  return <i ref={ref} className={tick ? `${className} tick` : className} style={style} aria-hidden="true" />;
}
