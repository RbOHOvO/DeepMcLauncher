//! 生成双平台（macOS 苹果连续超椭圆 / Windows 11 Fluent 圆角铭牌）动态 SVG Favicon，并同步桌面原生图标。
import { invoke } from "@tauri-apps/api/core";
import { isTauriRuntime } from "@/api/dmc";
import { THEMES, type ThemeFamily } from "@/assets/wallpapers";

export type IconPlatformStyle = "macos" | "windows";

const MAC_OLED_BG: Record<ThemeFamily, string> = {
  cobalt: "#07080B",
  emerald: "#060A08",
  purple: "#08070C",
  vermilion: "#090707",
  ochre: "#0A0906",
  nailong: "#0A0906",
};

const WIN_OLED_BG: Record<ThemeFamily, string> = {
  cobalt: "#0D1017",
  emerald: "#0B130F",
  purple: "#100D18",
  vermilion: "#140D0D",
  ochre: "#14120C",
  nailong: "#14120C",
};

let lastSyncedKey = "";

export function detectIconPlatformStyle(): IconPlatformStyle {
  if (typeof navigator !== "undefined" && /windows/i.test(navigator.userAgent)) {
    return "windows";
  }
  return "macos";
}

function logoC2Group(ink: string, sig: string, face: string, tx: number, ty: number, scale: number): string {
  return [
    `<g transform="translate(${tx} ${ty}) scale(${scale})">`,
    `<path fill="${ink}" fill-rule="evenodd" d="M0 0H45.6L0 45.6Z M9.25 15H17.05V22.8H9.25Z M22.8 22.8H18.8V26.8Z M18.1 27.5H11.95V33.65Z"/>`,
    `<path fill="${sig}" fill-rule="evenodd" d="M2.4 48 48 2.4V48Z M35.4 15H38.75V22.8H30.95V19.45Z M27.6 22.8H29.2V27.5H36.05V41H29.85V33.35H18.15V41H11.95V38.45Z"/>`,
    `<path fill="${face}" d="M9.25 15H17.05V22.8H9.25Z M22.8 22.8H18.8V26.8Z M18.1 27.5H11.95V33.65Z M35.4 15H38.75V22.8H30.95V19.45Z M27.6 22.8H29.2V27.5H36.05V41H29.85V33.35H18.15V41H11.95V38.45Z"/>`,
    `</g>`,
  ].join("");
}

/** 构造保留原版 LOGO_C2 的动态主题 SVG 字符串（macOS 超椭圆 / Windows 11 Fluent）。 */
export function buildThemeIconSvg(
  family: ThemeFamily,
  oled: boolean,
  style: IconPlatformStyle = detectIconPlatformStyle(),
): string {
  const [paperBase, ink, sig] = oled ? THEMES[family].oled : THEMES[family].paper;
  const rim = oled ? "rgba(239,236,230,0.30)" : "rgba(21,20,19,0.16)";
  const crossAlpha = oled ? "0.72" : "0.60";

  if (style === "windows") {
    const paper = oled ? WIN_OLED_BG[family] : paperBase;
    const hiAlpha = oled ? "0.16" : "0.65";
    const barAlpha = oled ? "0.92" : "0.88";
    return [
      `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100">`,
      `<defs><clipPath id="w"><rect x="3.6" y="3.6" width="92.8" height="92.8" rx="12.5"/></clipPath></defs>`,
      `<g clip-path="url(#w)">`,
      `<rect x="3.6" y="3.6" width="92.8" height="92.8" fill="${paper}"/>`,
      `<rect x="3.6" y="3.6" width="92.8" height="1.4" fill="#FFFFFF" fill-opacity="${hiAlpha}"/>`,
      `<rect x="3.6" y="92.5" width="92.8" height="3.9" fill="${sig}" fill-opacity="${barAlpha}"/>`,
      `<g stroke="${sig}" stroke-opacity="${crossAlpha}" stroke-width="1.3" stroke-linecap="square">`,
      `<path d="M86.7 11.2H90.9M88.8 9.1V13.3M9.1 86.9H13.3M11.2 84.8V89.0"/>`,
      `</g>`,
      logoC2Group(ink, sig, paper, 17.5, 15.8, 1.354),
      `</g>`,
      `<rect x="3.6" y="3.6" width="92.8" height="92.8" rx="12.5" fill="none" stroke="${rim}" stroke-width="1.2"/>`,
      `</svg>`,
    ].join("");
  }

  const paper = oled ? MAC_OLED_BG[family] : paperBase;
  const innerRim = oled ? "rgba(239,236,230,0.18)" : "rgba(21,20,19,0.11)";
  const outerD = "M50 8 C78 8 92 22 92 50 C92 78 78 92 50 92 C22 92 8 78 8 50 C8 22 22 8 50 8 Z";
  const innerD = "M50 11.2 C75.8 11.2 88.8 24.2 88.8 50 C88.8 75.8 75.8 88.8 50 88.8 C24.2 88.8 11.2 75.8 11.2 50 C11.2 24.2 24.2 11.2 50 11.2 Z";

  return [
    `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100">`,
    `<path d="${outerD}" fill="${paper}" stroke="${rim}" stroke-width="1.2"/>`,
    `<path d="${innerD}" fill="none" stroke="${innerRim}" stroke-width="0.9"/>`,
    `<g stroke="${sig}" stroke-opacity="${crossAlpha}" stroke-width="1.4" stroke-linecap="square">`,
    `<path d="M77.5 19.5H83.5M80.5 16.5V22.5M16.5 80.5H22.5M19.5 77.5V83.5"/>`,
    `</g>`,
    logoC2Group(ink, sig, paper, 23, 23, 1.125),
    `</svg>`,
  ].join("");
}

/** 将当前主题图标同步至浏览器 Favicon 与原生系统 Dock/任务栏图标。 */
export function syncThemeAppIcon(family: ThemeFamily, oled: boolean): void {
  const style = detectIconPlatformStyle();
  const key = `${style}:${family}:${oled ? "oled" : "light"}`;
  if (key === lastSyncedKey) return;
  lastSyncedKey = key;

  if (typeof document !== "undefined" && document.head) {
    let link = document.head.querySelector<HTMLLinkElement>('link[rel="icon"][data-dmc-theme-icon]');
    if (!link) {
      link = document.createElement("link");
      link.rel = "icon";
      link.type = "image/svg+xml";
      link.setAttribute("data-dmc-theme-icon", "1");
      document.head.appendChild(link);
    }
    link.href = `data:image/svg+xml;charset=utf-8,${encodeURIComponent(buildThemeIconSvg(family, oled, style))}`;
  }

  if (isTauriRuntime()) {
    void invoke("dmc_set_theme_icon", { family, oled }).catch(() => {
      // 非致命外观同步失败时保留静态图标，不影响启动器功能。
    });
  }
}

/** 仅用于测试重置去重状态。 */
export function resetThemeIconSyncForTest(): void {
  lastSyncedKey = "";
}
