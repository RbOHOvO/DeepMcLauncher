//! 4×4 超采样纯 Rust 矢量光栅器：分别渲染 macOS 超椭圆与 Windows 11 Fluent 主题图标。

use super::{palette_for, Rgb, ThemePalette};

const SUPER_EXP: f32 = 4.8;

/// 平台原生图标外轮廓风格（内部均 100% 保持原版 C2 对角线苦力怕 Logo）。
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IconStyle {
    /// macOS 方案 B：苹果 HIG 连续超椭圆 + 留白底影 + 主题色定位十字。
    MacOsSquircle,
    /// Windows 11 Fluent：高占比 Fluent 圆角方牌 + 顶部高光边 + 底部主题色条。
    WindowsFluent,
}

impl IconStyle {
    pub(crate) const fn platform_default() -> Self {
        #[cfg(target_os = "windows")]
        {
            Self::WindowsFluent
        }
        #[cfg(not(target_os = "windows"))]
        {
            Self::MacOsSquircle
        }
    }
}

#[inline]
fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    Rgb(
        a.0 + (b.0 - a.0) * t,
        a.1 + (b.1 - a.1) * t,
        a.2 + (b.2 - a.2) * t,
    )
}

#[inline]
fn squircle_norm(dx: f32, dy: f32, half: f32) -> f32 {
    let ax = (dx.abs() / half).powf(SUPER_EXP);
    let ay = (dy.abs() / half).powf(SUPER_EXP);
    (ax + ay).powf(1.0 / SUPER_EXP)
}

/// 标准圆角矩形有符号距离函数（<= 0 位于内部）。
#[inline]
fn rounded_rect_sdf(dx: f32, dy: f32, half: f32, radius: f32) -> f32 {
    let qx = dx.abs() - (half - radius);
    let qy = dy.abs() - (half - radius);
    let outside = qx.max(0.0).hypot(qy.max(0.0));
    let inside = qx.max(qy).min(0.0);
    outside + inside - radius
}

#[inline]
fn in_rect(x: f32, y: f32, x0: f32, y0: f32, x1: f32, y1: f32) -> bool {
    x >= x0 && x <= x1 && y >= y0 && y <= y1
}

/// 精确判定未改动 `LOGO_C2`（48×48 坐标）颜色。
#[inline]
fn sample_logo_c2(lx: f32, ly: f32, face_bg: Rgb, pal: ThemePalette) -> Option<Rgb> {
    if !(0.0..=48.0).contains(&lx) || !(0.0..=48.0).contains(&ly) {
        return None;
    }
    let in_face = in_rect(lx, ly, 9.25, 15.0, 17.05, 22.8)
        || in_rect(lx, ly, 30.95, 15.0, 38.75, 22.8)
        || in_rect(lx, ly, 18.8, 22.8, 29.2, 27.5)
        || in_rect(lx, ly, 18.15, 27.5, 29.85, 33.35)
        || in_rect(lx, ly, 11.95, 27.5, 18.15, 41.0)
        || in_rect(lx, ly, 29.85, 27.5, 36.05, 41.0);
    if in_face {
        return Some(face_bg);
    }
    let diag = lx + ly;
    if diag <= 45.6 {
        Some(pal.ink)
    } else if diag >= 50.4 {
        Some(pal.sig)
    } else {
        Some(face_bg)
    }
}

#[inline]
fn blend_over(dst: [f32; 4], src: Rgb, alpha: f32) -> [f32; 4] {
    let inv = 1.0 - alpha;
    [
        src.0 * alpha + dst[0] * inv,
        src.1 * alpha + dst[1] * inv,
        src.2 * alpha + dst[2] * inv,
        alpha + dst[3] * inv,
    ]
}

struct MacGeometry {
    s: f32,
    center: f32,
    half: f32,
    inner_half: f32,
    rim_half_w: f32,
    inner_half_w: f32,
    logo_min: f32,
    logo_scale: f32,
    cross_arm: f32,
    cross_half_w: f32,
    cross_tr: (f32, f32),
    cross_bl: (f32, f32),
    top_col: Rgb,
    bot_col: Rgb,
    inner_col: Rgb,
    inner_alpha: f32,
    rim_col: Rgb,
    rim_alpha: f32,
    cross_alpha: f32,
    shadow_alpha: f32,
}

impl MacGeometry {
    fn new(size: u32, pal: ThemePalette) -> Self {
        let s = size as f32;
        let margin = s * 0.088;
        let body_w = s - 2.0 * margin;
        let half = body_w * 0.5;
        let logo_w = body_w * 0.64;
        let off = body_w * 0.135;
        Self {
            s,
            center: s * 0.5,
            half,
            inner_half: body_w * 0.464,
            rim_half_w: (s * 0.0055).max(1.0) * 0.5,
            inner_half_w: (s * 0.0045).max(1.0) * 0.5,
            logo_min: s * 0.5 - logo_w * 0.5,
            logo_scale: 48.0 / logo_w,
            cross_arm: body_w * 0.025,
            cross_half_w: (s * 0.0058).max(1.0) * 0.5,
            cross_tr: (s - margin - off, margin + off),
            cross_bl: (margin + off, s - margin - off),
            top_col: if pal.dark {
                mix(pal.paper, pal.sig, 0.09)
            } else {
                mix(pal.paper, Rgb(1.0, 1.0, 1.0), 0.35)
            },
            bot_col: if pal.dark {
                pal.paper
            } else {
                mix(pal.paper, pal.ink, 0.048)
            },
            inner_col: if pal.dark {
                mix(pal.ink, pal.sig, 0.22)
            } else {
                pal.ink
            },
            inner_alpha: if pal.dark { 0.22 } else { 0.12 },
            rim_col: if pal.dark {
                mix(pal.ink, pal.sig, 0.35)
            } else {
                pal.ink
            },
            rim_alpha: if pal.dark { 0.30 } else { 0.15 },
            cross_alpha: if pal.dark { 0.72 } else { 0.60 },
            shadow_alpha: if pal.dark { 0.46 } else { 0.20 },
        }
    }

    #[inline]
    fn sample(&self, x: f32, y: f32, pal: ThemePalette) -> [f32; 4] {
        let dx = x - self.center;
        let dy = y - self.center;
        let dist_outer = (squircle_norm(dx, dy, self.half) - 1.0) * self.half;
        let mut out = [0.0_f32; 4];

        let shadow_blur = self.s * 0.048;
        let dist_shadow = (squircle_norm(dx, dy - self.s * 0.018, self.half) - 1.0) * self.half;
        if dist_shadow < shadow_blur {
            let t = ((shadow_blur - dist_shadow.max(-shadow_blur * 0.35)) / (shadow_blur * 1.35))
                .clamp(0.0, 1.0);
            out = [0.0, 0.0, 0.0, t * t * (3.0 - 2.0 * t) * self.shadow_alpha];
        }

        if dist_outer <= 0.0 {
            let ty = ((y - (self.center - self.half)) / (2.0 * self.half)).clamp(0.0, 1.0);
            let base = mix(self.top_col, self.bot_col, ty);
            out = [base.0, base.1, base.2, 1.0];

            let dist_inner =
                ((squircle_norm(dx, dy, self.inner_half) - 1.0) * self.inner_half).abs();
            if dist_inner <= self.inner_half_w {
                out = blend_over(out, self.inner_col, self.inner_alpha);
            }
            for (cx, cy) in [self.cross_tr, self.cross_bl] {
                if ((x - cx).abs() <= self.cross_arm && (y - cy).abs() <= self.cross_half_w)
                    || ((y - cy).abs() <= self.cross_arm && (x - cx).abs() <= self.cross_half_w)
                {
                    out = blend_over(out, pal.sig, self.cross_alpha);
                }
            }
            let lx = (x - self.logo_min) * self.logo_scale;
            let ly = (y - self.logo_min) * self.logo_scale;
            if let Some(col) = sample_logo_c2(lx, ly, pal.paper, pal) {
                out = [col.0, col.1, col.2, 1.0];
            }
        }
        if dist_outer.abs() <= self.rim_half_w {
            out = blend_over(out, self.rim_col, self.rim_alpha);
        }
        out
    }
}

struct WinFluentGeometry {
    center: f32,
    margin: f32,
    body_w: f32,
    half: f32,
    radius: f32,
    rim_half_w: f32,
    bar_top_y: f32,
    hi_bot_y: f32,
    logo_x0: f32,
    logo_y0: f32,
    logo_scale: f32,
    cross_arm: f32,
    cross_half_w: f32,
    cross_tr: (f32, f32),
    cross_bl: (f32, f32),
    top_col: Rgb,
    bot_col: Rgb,
    rim_col: Rgb,
    rim_alpha: f32,
    hi_alpha: f32,
    bar_alpha: f32,
    cross_alpha: f32,
    show_details: bool,
}

impl WinFluentGeometry {
    fn new(size: u32, pal: ThemePalette) -> Self {
        let s = size as f32;
        let is_tiny = size <= 32;
        let margin = s * if is_tiny { 0.028 } else { 0.036 };
        let body_w = s - 2.0 * margin;
        let half = body_w * 0.5;
        let bar_h = (body_w * 0.042).max(if is_tiny { 1.5 } else { 2.0 });
        let hi_h = (body_w * 0.012).max(1.0);
        let logo_w = body_w * if is_tiny { 0.74 } else { 0.70 };
        let optical_shift = bar_h * 0.45;
        let surf = pal.win_dark_surface;
        Self {
            center: s * 0.5,
            margin,
            body_w,
            half,
            radius: body_w * 0.135,
            rim_half_w: (s * if is_tiny { 0.025 } else { 0.008 }).max(1.0) * 0.5,
            bar_top_y: s - margin - bar_h,
            hi_bot_y: margin + hi_h,
            logo_x0: s * 0.5 - logo_w * 0.5,
            logo_y0: s * 0.5 - logo_w * 0.5 - optical_shift,
            logo_scale: 48.0 / logo_w,
            cross_arm: body_w * 0.022,
            cross_half_w: (s * 0.006).max(1.0) * 0.5,
            cross_tr: (s - margin - body_w * 0.082, margin + body_w * 0.082),
            cross_bl: (margin + body_w * 0.082, s - margin - body_w * 0.102),
            top_col: if pal.dark {
                mix(surf, pal.sig, 0.14)
            } else {
                mix(surf, Rgb(1.0, 1.0, 1.0), 0.45)
            },
            bot_col: if pal.dark {
                mix(surf, Rgb(0.0, 0.0, 0.0), 0.35)
            } else {
                mix(surf, pal.ink, 0.065)
            },
            rim_col: if pal.dark {
                mix(pal.ink, pal.sig, 0.32)
            } else {
                pal.ink
            },
            rim_alpha: if pal.dark { 0.30 } else { 0.16 },
            hi_alpha: if pal.dark { 0.16 } else { 0.65 },
            bar_alpha: if pal.dark { 0.92 } else { 0.88 },
            cross_alpha: if pal.dark { 0.72 } else { 0.58 },
            show_details: !is_tiny,
        }
    }

    #[inline]
    fn sample(&self, x: f32, y: f32, pal: ThemePalette) -> [f32; 4] {
        let dist = rounded_rect_sdf(x - self.center, y - self.center, self.half, self.radius);
        let mut out = [0.0_f32; 4];

        if dist <= 0.0 {
            let t = (((x - self.margin) + (y - self.margin)) / (2.0 * self.body_w)).clamp(0.0, 1.0);
            let base = mix(self.top_col, self.bot_col, t);
            out = [base.0, base.1, base.2, 1.0];

            if y >= self.bar_top_y {
                out = blend_over(out, pal.sig, self.bar_alpha);
            } else if self.show_details && y <= self.hi_bot_y {
                out = blend_over(out, Rgb(1.0, 1.0, 1.0), self.hi_alpha);
            }

            if self.show_details {
                for (cx, cy) in [self.cross_tr, self.cross_bl] {
                    if ((x - cx).abs() <= self.cross_arm && (y - cy).abs() <= self.cross_half_w)
                        || ((y - cy).abs() <= self.cross_arm && (x - cx).abs() <= self.cross_half_w)
                    {
                        out = blend_over(out, pal.sig, self.cross_alpha);
                    }
                }
            }

            let lx = (x - self.logo_x0) * self.logo_scale;
            let ly = (y - self.logo_y0) * self.logo_scale;
            if let Some(col) = sample_logo_c2(lx, ly, pal.win_dark_surface, pal) {
                out = [col.0, col.1, col.2, 1.0];
            }
        }

        if dist.abs() <= self.rim_half_w {
            out = blend_over(out, self.rim_col, self.rim_alpha);
        }
        out
    }
}

/// 按指定风格与主题渲染非预乘 RGBA 图标缓冲区（宽和高均为 `size`）。
pub(crate) fn render_theme_icon_rgba(
    family: &str,
    oled: bool,
    style: IconStyle,
    size: u32,
) -> Vec<u8> {
    let pal = palette_for(family, oled);
    let mut buf = vec![0u8; (size as usize) * (size as usize) * 4];
    const OFFSETS: [f32; 4] = [0.125, 0.375, 0.625, 0.875];

    let mac = matches!(style, IconStyle::MacOsSquircle).then(|| MacGeometry::new(size, pal));
    let win = matches!(style, IconStyle::WindowsFluent).then(|| WinFluentGeometry::new(size, pal));

    for py in 0..size {
        for px in 0..size {
            let mut acc = [0.0_f32; 4];
            for &oy in &OFFSETS {
                for &ox in &OFFSETS {
                    let s = match (&mac, &win) {
                        (Some(g), _) => g.sample(px as f32 + ox, py as f32 + oy, pal),
                        (_, Some(g)) => g.sample(px as f32 + ox, py as f32 + oy, pal),
                        _ => [0.0; 4],
                    };
                    acc[0] += s[0];
                    acc[1] += s[1];
                    acc[2] += s[2];
                    acc[3] += s[3];
                }
            }
            let a = (acc[3] / 16.0).clamp(0.0, 1.0);
            let idx = ((py as usize) * (size as usize) + (px as usize)) * 4;
            if a > 1e-4 {
                buf[idx] = ((acc[0] / 16.0 / a).clamp(0.0, 1.0) * 255.0).round() as u8;
                buf[idx + 1] = ((acc[1] / 16.0 / a).clamp(0.0, 1.0) * 255.0).round() as u8;
                buf[idx + 2] = ((acc[2] / 16.0 / a).clamp(0.0, 1.0) * 255.0).round() as u8;
                buf[idx + 3] = (a * 255.0).round() as u8;
            }
        }
    }
    buf
}
