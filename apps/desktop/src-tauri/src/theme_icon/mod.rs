//! 双平台（macOS 苹果连续超椭圆 / Windows 11 Fluent 圆角铭牌）12 主题实时应用图标同步。

#[cfg(target_os = "macos")]
mod macos;
mod render;
#[cfg(test)]
mod tests;

use std::sync::Mutex;

use dmc_core::UiSettings;
use tauri::{AppHandle, Manager};

pub(crate) use render::{render_theme_icon_rgba, IconStyle};

const ICON_SIZE: u32 = 256;

static LAST_APPLIED: Mutex<Option<(String, bool, IconStyle)>> = Mutex::new(None);

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Rgb(pub(super) f32, pub(super) f32, pub(super) f32);

#[derive(Clone, Copy, Debug)]
pub(super) struct ThemePalette {
    pub(super) paper: Rgb,
    pub(super) win_dark_surface: Rgb,
    pub(super) ink: Rgb,
    pub(super) sig: Rgb,
    pub(super) dark: bool,
}

const fn hex(v: u32) -> Rgb {
    Rgb(
        ((v >> 16) & 0xFF) as f32 / 255.0,
        ((v >> 8) & 0xFF) as f32 / 255.0,
        (v & 0xFF) as f32 / 255.0,
    )
}

/// 规范化主题家族名称（与前端 `assets/wallpapers/index.ts` 一致）。
pub(crate) fn normalize_family(accent: &str) -> &'static str {
    match accent.trim().to_ascii_lowercase().as_str() {
        "emerald" => "emerald",
        "purple" => "purple",
        "vermilion" => "vermilion",
        "ochre" => "ochre",
        "nailong" => "nailong",
        _ => "cobalt",
    }
}

/// 判断是否为深色 OLED 模式（与前端 `isOled` 一致）。
pub(crate) fn is_oled_theme(theme: &str) -> bool {
    matches!(theme.trim().to_ascii_lowercase().as_str(), "oled" | "dark")
}

pub(super) fn palette_for(family: &str, oled: bool) -> ThemePalette {
    match (normalize_family(family), oled) {
        ("emerald", false) => ThemePalette {
            paper: hex(0xF5FAF7),
            win_dark_surface: hex(0xF5FAF7),
            ink: hex(0x141715),
            sig: hex(0x0B7245),
            dark: false,
        },
        ("emerald", true) => ThemePalette {
            paper: hex(0x060A08),
            win_dark_surface: hex(0x0B130F),
            ink: hex(0xECEFE9),
            sig: hex(0x16B364),
            dark: true,
        },
        ("purple", false) => ThemePalette {
            paper: hex(0xF8F6FC),
            win_dark_surface: hex(0xF8F6FC),
            ink: hex(0x151318),
            sig: hex(0x6D28D9),
            dark: false,
        },
        ("purple", true) => ThemePalette {
            paper: hex(0x08070C),
            win_dark_surface: hex(0x100D18),
            ink: hex(0xEFEBF5),
            sig: hex(0xA855F7),
            dark: true,
        },
        ("vermilion", false) => ThemePalette {
            paper: hex(0xFCF5F4),
            win_dark_surface: hex(0xFCF5F4),
            ink: hex(0x151413),
            sig: hex(0xCC331A),
            dark: false,
        },
        ("vermilion", true) => ThemePalette {
            paper: hex(0x090707),
            win_dark_surface: hex(0x140D0D),
            ink: hex(0xF0ECE6),
            sig: hex(0xE53E22),
            dark: true,
        },
        ("ochre", false) => ThemePalette {
            paper: hex(0xFAF7EE),
            win_dark_surface: hex(0xFAF7EE),
            ink: hex(0x171411),
            sig: hex(0x9E5400),
            dark: false,
        },
        ("ochre", true) => ThemePalette {
            paper: hex(0x0A0906),
            win_dark_surface: hex(0x14120C),
            ink: hex(0xF2EDE5),
            sig: hex(0xE5931A),
            dark: true,
        },
        ("nailong", false) => ThemePalette {
            paper: hex(0xFBF7EE),
            win_dark_surface: hex(0xFBF7EE),
            ink: hex(0x161411),
            sig: hex(0xE69A00),
            dark: false,
        },
        ("nailong", true) => ThemePalette {
            paper: hex(0x0A0906),
            win_dark_surface: hex(0x14120C),
            ink: hex(0xF5EFE2),
            sig: hex(0xF5AE18),
            dark: true,
        },
        (_, true) => ThemePalette {
            paper: hex(0x07080B),
            win_dark_surface: hex(0x0D1017),
            ink: hex(0xEFECE6),
            sig: hex(0x2E5BFF),
            dark: true,
        },
        (_, false) => ThemePalette {
            paper: hex(0xF8F9FA),
            win_dark_surface: hex(0xF8F9FA),
            ink: hex(0x151413),
            sig: hex(0x0C4BD6),
            dark: false,
        },
    }
}

/// 将指定主题的当前平台原生风格图标同步到系统 Dock / 任务栏与主窗口。
pub(crate) fn apply_theme_icon<R: tauri::Runtime>(
    app: &AppHandle<R>,
    family: &str,
    oled: bool,
) -> Result<(), String> {
    let fam = normalize_family(family).to_owned();
    let style = IconStyle::platform_default();
    if let Ok(mut guard) = LAST_APPLIED.lock() {
        if guard.as_ref() == Some(&(fam.clone(), oled, style)) {
            return Ok(());
        }
        *guard = Some((fam.clone(), oled, style));
    }

    let rgba = render_theme_icon_rgba(&fam, oled, style, ICON_SIZE);
    #[cfg(target_os = "macos")]
    {
        let dock_rgba = rgba.clone();
        let _ = app.run_on_main_thread(move || {
            macos::set_dock_icon_rgba(&dock_rgba, ICON_SIZE, ICON_SIZE);
        });
    }
    if let Some(window) = app.get_webview_window("main") {
        let icon = tauri::image::Image::new_owned(rgba, ICON_SIZE, ICON_SIZE);
        let _ = window.set_icon(icon);
    }
    Ok(())
}

/// 根据持久化 `UiSettings` 同步初始或变更后的系统应用图标。
pub(crate) fn apply_from_ui<R: tauri::Runtime>(app: &AppHandle<R>, ui: &UiSettings) {
    let _ = apply_theme_icon(app, &ui.accent, is_oled_theme(&ui.theme));
}

#[tauri::command]
pub(crate) fn dmc_set_theme_icon<R: tauri::Runtime>(
    app: AppHandle<R>,
    family: String,
    oled: bool,
) -> Result<(), String> {
    apply_theme_icon(&app, &family, oled)
}
