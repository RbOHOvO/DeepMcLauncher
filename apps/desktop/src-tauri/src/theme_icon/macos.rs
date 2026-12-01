//! macOS 原生 AppKit Dock 图标动态替换（仅依赖系统 CoreGraphics 与 Objective-C 运行时）。

use std::ffi::{c_char, c_void};

#[repr(C)]
#[derive(Clone, Copy)]
struct NSSize {
    width: f64,
    height: f64,
}

const K_CG_BITMAP_BYTE_ORDER_DEFAULT: u32 = 0;
const K_CG_IMAGE_ALPHA_PREMULTIPLIED_LAST: u32 = 1;
const K_CG_RENDERING_INTENT_DEFAULT: u32 = 0;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGColorSpaceCreateDeviceRGB() -> *mut c_void;
    fn CGColorSpaceRelease(space: *mut c_void);
    fn CGDataProviderCreateWithData(
        info: *mut c_void,
        data: *const c_void,
        size: usize,
        release_data: Option<extern "C" fn(*mut c_void, *const c_void, usize)>,
    ) -> *mut c_void;
    fn CGDataProviderRelease(provider: *mut c_void);
    fn CGImageCreate(
        width: usize,
        height: usize,
        bits_per_component: usize,
        bits_per_pixel: usize,
        bytes_per_row: usize,
        space: *mut c_void,
        bitmap_info: u32,
        provider: *mut c_void,
        decode: *const f64,
        should_interpolate: bool,
        intent: u32,
    ) -> *mut c_void;
    fn CGImageRelease(image: *mut c_void);
}

#[link(name = "objc")]
extern "C" {
    fn objc_getClass(name: *const c_char) -> *mut c_void;
    fn sel_registerName(name: *const c_char) -> *mut c_void;
    fn objc_msgSend();
}

extern "C" fn release_boxed_pixels(info: *mut c_void, _data: *const c_void, _size: usize) {
    if !info.is_null() {
        // SAFETY: `info` was created via `Box::into_raw(Box::new(vec))` in `set_dock_icon_rgba`.
        unsafe {
            drop(Box::from_raw(info.cast::<Vec<u8>>()));
        }
    }
}

/// 将非预乘 RGBA 转换为 CoreGraphics 需要的预乘 RGBA。
fn premultiply_rgba(rgba: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; rgba.len()];
    for (dst, src) in out
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(rgba.as_chunks::<4>().0)
    {
        let a = src[3] as u16;
        dst[0] = ((src[0] as u16 * a + 127) / 255) as u8;
        dst[1] = ((src[1] as u16 * a + 127) / 255) as u8;
        dst[2] = ((src[2] as u16 * a + 127) / 255) as u8;
        dst[3] = src[3];
    }
    out
}

/// 在 macOS 主线程将渲染好的 RGBA 图像设为 Dock 应用图标。
pub(super) fn set_dock_icon_rgba(rgba: &[u8], width: u32, height: u32) {
    let expected = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    if rgba.len() != expected || width == 0 || height == 0 {
        return;
    }

    let premul = Box::new(premultiply_rgba(rgba));
    let data_ptr = premul.as_ptr().cast::<c_void>();
    let data_len = premul.len();
    let info_ptr = Box::into_raw(premul).cast::<c_void>();

    // SAFETY: All CoreGraphics / AppKit selectors match Apple's documented macOS ABI,
    // and this function is dispatched exclusively via `app.run_on_main_thread`.
    unsafe {
        let provider =
            CGDataProviderCreateWithData(info_ptr, data_ptr, data_len, Some(release_boxed_pixels));
        if provider.is_null() {
            release_boxed_pixels(info_ptr, data_ptr, data_len);
            return;
        }
        let color_space = CGColorSpaceCreateDeviceRGB();
        if color_space.is_null() {
            CGDataProviderRelease(provider);
            return;
        }
        let cg_image = CGImageCreate(
            width as usize,
            height as usize,
            8,
            32,
            (width as usize) * 4,
            color_space,
            K_CG_BITMAP_BYTE_ORDER_DEFAULT | K_CG_IMAGE_ALPHA_PREMULTIPLIED_LAST,
            provider,
            std::ptr::null(),
            true,
            K_CG_RENDERING_INTENT_DEFAULT,
        );
        CGColorSpaceRelease(color_space);
        CGDataProviderRelease(provider);
        if cg_image.is_null() {
            return;
        }

        let ns_image_cls = objc_getClass(c"NSImage".as_ptr());
        let ns_app_cls = objc_getClass(c"NSApplication".as_ptr());
        if ns_image_cls.is_null() || ns_app_cls.is_null() {
            CGImageRelease(cg_image);
            return;
        }

        let msg_ptr: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
            std::mem::transmute(objc_msgSend as *const ());
        let msg_init_cg: unsafe extern "C" fn(
            *mut c_void,
            *mut c_void,
            *mut c_void,
            NSSize,
        ) -> *mut c_void = std::mem::transmute(objc_msgSend as *const ());
        let msg_void_ptr: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) =
            std::mem::transmute(objc_msgSend as *const ());
        let msg_void: unsafe extern "C" fn(*mut c_void, *mut c_void) =
            std::mem::transmute(objc_msgSend as *const ());

        let alloc_sel = sel_registerName(c"alloc".as_ptr());
        let init_sel = sel_registerName(c"initWithCGImage:size:".as_ptr());
        let shared_sel = sel_registerName(c"sharedApplication".as_ptr());
        let set_icon_sel = sel_registerName(c"setApplicationIconImage:".as_ptr());
        let release_sel = sel_registerName(c"release".as_ptr());

        let allocated = msg_ptr(ns_image_cls, alloc_sel);
        let ns_image = if allocated.is_null() {
            std::ptr::null_mut()
        } else {
            msg_init_cg(
                allocated,
                init_sel,
                cg_image,
                NSSize {
                    width: width as f64,
                    height: height as f64,
                },
            )
        };
        CGImageRelease(cg_image);
        if ns_image.is_null() {
            return;
        }

        let ns_app = msg_ptr(ns_app_cls, shared_sel);
        if !ns_app.is_null() {
            msg_void_ptr(ns_app, set_icon_sel, ns_image);
        }
        msg_void(ns_image, release_sel);
    }
}
