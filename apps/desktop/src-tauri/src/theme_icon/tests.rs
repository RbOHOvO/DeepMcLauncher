//! 验证 macOS 超椭圆与 Windows 11 Fluent 双风格图标的透明角、比例、底部主题色条与原版 Logo。

use super::{is_oled_theme, normalize_family, render_theme_icon_rgba, IconStyle};

fn pixel(rgba: &[u8], size: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * size + x) * 4) as usize;
    [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
}

#[test]
fn macos_squircle_keeps_transparent_corners_and_matches_theme() {
    let size = 128;
    let light_cobalt = render_theme_icon_rgba("cobalt", false, IconStyle::MacOsSquircle, size);
    let dark_vermilion = render_theme_icon_rgba("vermilion", true, IconStyle::MacOsSquircle, size);

    assert_eq!(light_cobalt.len(), (size * size * 4) as usize);
    assert_eq!(pixel(&light_cobalt, size, 0, 0)[3], 0);
    assert_eq!(pixel(&light_cobalt, size, size - 1, 0)[3], 0);
    assert_eq!(pixel(&dark_vermilion, size, 0, size - 1)[3], 0);

    let sig_cobalt = pixel(&light_cobalt, size, 92, 92);
    let sig_vermilion = pixel(&dark_vermilion, size, 92, 92);
    assert_eq!(sig_cobalt[3], 255);
    assert!(sig_cobalt[2] > sig_cobalt[0] + 120);
    assert!(sig_vermilion[0] > sig_vermilion[2] + 120);

    let upper_light = pixel(&light_cobalt, size, 36, 36);
    let upper_dark = pixel(&dark_vermilion, size, 36, 36);
    assert!(upper_light[0] < 40);
    assert!(upper_dark[0] > 210);
}

#[test]
fn windows_fluent_fills_wider_footprint_with_bottom_theme_bar_and_intact_logo() {
    let size = 128;
    let win_light = render_theme_icon_rgba("cobalt", false, IconStyle::WindowsFluent, size);
    let win_dark_emerald = render_theme_icon_rgba("emerald", true, IconStyle::WindowsFluent, size);
    let mac_light = render_theme_icon_rgba("cobalt", false, IconStyle::MacOsSquircle, size);

    // 四个外角在 Fluent 圆角之外，保持透明
    assert_eq!(pixel(&win_light, size, 0, 0)[3], 0);
    assert_eq!(pixel(&win_dark_emerald, size, size - 1, size - 1)[3], 0);

    // Windows Fluent 主体比 macOS 更贴近画布边缘（x=6 在 Win11 主体内不透明，在 macOS 仍处留白区）
    assert_eq!(pixel(&win_light, size, 6, size / 2)[3], 255);
    assert!(pixel(&mac_light, size, 6, size / 2)[3] < 80);

    // Windows 11 底部主题色装饰条随主题切换（钴蓝 vs OLED 翠绿）
    let bar_cobalt = pixel(&win_light, size, size / 2, size - 7);
    let bar_emerald = pixel(&win_dark_emerald, size, size / 2, size - 7);
    assert!(bar_cobalt[2] > bar_cobalt[0] + 100);
    assert!(bar_emerald[1] > bar_emerald[0] + 90);

    // 居中原版 C2 Logo 保持完整对比度
    let upper_dark = pixel(&win_dark_emerald, size, 34, 34);
    assert!(upper_dark[0] > 210);
}

#[test]
fn theme_normalization_handles_all_six_families_and_modes() {
    for fam in [
        "cobalt",
        "emerald",
        "purple",
        "vermilion",
        "ochre",
        "nailong",
    ] {
        assert_eq!(normalize_family(fam), fam);
    }
    assert_eq!(normalize_family("unknown"), "cobalt");
    assert!(is_oled_theme("oled"));
    assert!(is_oled_theme("dark"));
    assert!(!is_oled_theme("light"));
}
