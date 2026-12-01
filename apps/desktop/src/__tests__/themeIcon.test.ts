//! 验证 macOS 超椭圆与 Windows 11 Fluent 双平台主题图标保留原版 LOGO_C2 路径，并正确同步 Favicon 与原生图标 IPC。
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import * as api from "@/api/dmc";
import { THEMES, type ThemeFamily } from "@/assets/wallpapers";
import { buildThemeIconSvg, resetThemeIconSyncForTest, syncThemeAppIcon } from "@/utils/themeIcon";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn().mockResolvedValue(undefined),
}));

describe("themeIcon", () => {
  beforeEach(() => {
    resetThemeIconSyncForTest();
    document.head.querySelectorAll("link[data-dmc-theme-icon]").forEach((el) => el.remove());
    vi.clearAllMocks();
  });

  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("embeds the untouched LOGO_C2 paths across all 12 themes for both macOS and Windows Fluent styles", () => {
    for (const style of ["macos", "windows"] as const) {
      for (const family of Object.keys(THEMES) as ThemeFamily[]) {
        for (const oled of [false, true]) {
          const svg = buildThemeIconSvg(family, oled, style);
          const [, ink, sig] = oled ? THEMES[family].oled : THEMES[family].paper;
          expect(svg).toContain(`fill="${ink}"`);
          expect(svg).toContain(`fill="${sig}"`);
          expect(svg).toContain("M0 0H45.6L0 45.6Z");
          expect(svg).toContain("M2.4 48 48 2.4V48Z");
          if (style === "windows") {
            expect(svg).toContain('rx="12.5"');
            expect(svg).toContain('y="92.5"');
          } else {
            expect(svg).toContain("M50 8 C78 8 92 22 92 50");
          }
        }
      }
    }
  });

  it("updates favicon and invokes native dmc_set_theme_icon once per distinct theme", () => {
    vi.spyOn(api, "isTauriRuntime").mockReturnValue(true);

    syncThemeAppIcon("vermilion", true);
    syncThemeAppIcon("vermilion", true);

    const link = document.head.querySelector<HTMLLinkElement>('link[rel="icon"][data-dmc-theme-icon]');
    expect(link).toBeTruthy();
    expect(decodeURIComponent(link!.href)).toContain("#E53E22");
    expect(invoke).toHaveBeenCalledTimes(1);
    expect(invoke).toHaveBeenCalledWith("dmc_set_theme_icon", { family: "vermilion", oled: true });

    syncThemeAppIcon("emerald", false);
    expect(invoke).toHaveBeenCalledTimes(2);
    expect(invoke).toHaveBeenLastCalledWith("dmc_set_theme_icon", { family: "emerald", oled: false });
  });
});
