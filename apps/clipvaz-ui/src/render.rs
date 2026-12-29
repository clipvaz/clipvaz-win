//! Offscreen 32-bit DIB painter for the Raycast-style command-palette popup.
//! Uses a single neutral graphite ramp, strict 4px rhythm, anti-aliased rounded rects,
//! and grayscale coverage text rendering without GDI child-control alpha hacks.

use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{RECT, SIZE};
use windows_sys::Win32::Graphics::Gdi::{
    BITMAPINFO, BITMAPINFOHEADER, BLACKNESS, BitBlt, CLEARTYPE_NATURAL_QUALITY, CreateCompatibleDC,
    CreateDIBSection, CreateFontW, DIB_RGB_COLORS, DeleteDC, DeleteObject, DrawTextW, GdiFlush,
    GetTextExtentPoint32W, HBITMAP, HDC, HFONT, HGDIOBJ, OUT_TT_PRECIS, PatBlt, SRCCOPY,
    SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows_sys::core::w;

/// Fluent 2 smoked-glass tint over Windows 11 DWM Acrylic:
/// ~80% deep obsidian in Dark Mode (visibly translucent glass yet stays dark over bright windows)
/// and ~78% crisp frosted mist in Light Mode.
const DARK_GLASS_TINT: u32 = 0x0d0f14;
const DARK_GLASS_ALPHA: u32 = 204;
const LIGHT_GLASS_TINT: u32 = 0xf4f6fa;
const LIGHT_GLASS_ALPHA: u32 = 198;

/// Returns high-contrast ink (`0x0a0d12` or `0xffffff`) for text rendered on top of `bg_hex`.
pub const fn contrast_ink(bg_hex: u32) -> u32 {
    let r = (bg_hex >> 16) & 0xff;
    let g = (bg_hex >> 8) & 0xff;
    let b = bg_hex & 0xff;
    let luma = (299 * r + 587 * g + 114 * b) / 1000;
    if luma >= 125 { 0x0a0d12 } else { 0xffffff }
}

/// Fluent 2 neutral obsidian ramp (RGB hex `0xRRGGBB`) with one restrained accent.
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub bg: u32,
    pub card_bg: u32,
    pub card_border: u32,
    pub card_well: u32,
    pub footer_bg: u32,
    pub fg: u32,
    pub secondary: u32,
    pub muted: u32,
    pub subtle: u32,
    pub accent: u32,
    pub glass_layer: u32,
    pub hairline: u32,
    pub outer_border: u32,
    pub row_selected: u32,
    pub row_selected_border: u32,
    pub keycap: u32,
    pub keycap_border: u32,
    pub scrollbar: u32,
}

impl Palette {
    pub const fn for_theme(dark: bool) -> Self {
        if dark {
            Self {
                bg: 0x0b0d11,
                card_bg: 0x13161c,
                card_border: 0x222630,
                card_well: 0x080a0d,
                footer_bg: 0x090b0f,
                fg: 0xf2f4f8,
                secondary: 0xd8dce5,
                muted: 0x949ba8,
                subtle: 0x8790a0,
                accent: 0x6ea8fe,
                glass_layer: 0xffffff,
                hairline: 0x1b1f27,
                outer_border: 0x292e3a,
                row_selected: 0x161a22,
                row_selected_border: 0x2b313e,
                keycap: 0x151820,
                keycap_border: 0x282d38,
                scrollbar: 0x3b414f,
            }
        } else {
            Self {
                bg: 0xf6f7fa,
                card_bg: 0xffffff,
                card_border: 0xe2e5ec,
                card_well: 0xecedf2,
                footer_bg: 0xf0f2f6,
                fg: 0x111318,
                secondary: 0x2d323c,
                muted: 0x5c6473,
                subtle: 0x667085,
                accent: 0x2563eb,
                glass_layer: 0x000000,
                hairline: 0xe4e7ee,
                outer_border: 0xcfd5e0,
                row_selected: 0xe9eef7,
                row_selected_border: 0xcbd5e8,
                keycap: 0xe8ebf2,
                keycap_border: 0xd0d5e0,
                scrollbar: 0xb8becb,
            }
        }
    }

    /// Clean elevated dark charcoal surface shared between painted input containers and `RICHEDIT50W`.
    pub const fn field_bg(dark: bool) -> u32 {
        if dark { 0x262930 } else { 0xFFFFFF }
    }

    /// Subtle crisp border color for input containers in dark and light themes.
    pub const fn field_border(dark: bool) -> u32 {
        if dark { 0x3D4350 } else { 0xCBD5E1 }
    }

    /// Theme-aware WCAG AA success ink color.
    pub const fn success(dark: bool) -> u32 {
        if dark { 0x34d399 } else { 0x047857 }
    }

    /// Theme-aware WCAG AA warning ink color.
    pub const fn warning(dark: bool) -> u32 {
        if dark { 0xf59e0b } else { 0x92400e }
    }
}

/// Premultiplies `0xRRGGBB` by `alpha` (`0..=255`) into `0xAARRGGBB`.
pub const fn premultiply(hex: u32, alpha: u32) -> u32 {
    let r = (((hex >> 16) & 0xff) * alpha + 127) / 255;
    let g = (((hex >> 8) & 0xff) * alpha + 127) / 255;
    let b = ((hex & 0xff) * alpha + 127) / 255;
    (alpha << 24) | (r << 16) | (g << 8) | b
}

/// Composites `src_rgb` with `coverage` (`0..=255`) over premultiplied `dst_argb`.
pub const fn over(src_rgb: u32, coverage: u32, dst_argb: u32) -> u32 {
    let inv = 255 - coverage;
    let dst_a = (dst_argb >> 24) & 0xff;
    let out_a = coverage + (dst_a * inv + 127) / 255;
    let out_r =
        ((((src_rgb >> 16) & 0xff) * coverage) + (((dst_argb >> 16) & 0xff) * inv) + 127) / 255;
    let out_g =
        ((((src_rgb >> 8) & 0xff) * coverage) + (((dst_argb >> 8) & 0xff) * inv) + 127) / 255;
    let out_b = (((src_rgb & 0xff) * coverage) + ((dst_argb & 0xff) * inv) + 127) / 255;
    (out_a << 24) | (out_r << 16) | (out_g << 8) | out_b
}

/// Owned command-palette font set scaled to the window's DPI.
pub struct Fonts {
    pub search: HFONT,
    pub body: HFONT,
    pub label: HFONT,
    pub small: HFONT,
    pub micro: HFONT,
    pub mono: HFONT,
    pub mono_small: HFONT,
    pub icon: HFONT,
    pub icon_small: HFONT,
}

impl Fonts {
    pub fn new(scale: impl Fn(i32) -> i32) -> Self {
        let small = make_font(scale(11), 400, false);
        Self {
            search: make_font(scale(14), 400, false),
            body: make_font(scale(13), 400, false),
            label: make_font(scale(12), 500, false),
            small,
            micro: small,
            mono: make_mono_font(scale(12), 400),
            mono_small: make_mono_font(scale(11), 400),
            icon: make_font(scale(14), 400, true),
            icon_small: make_font(scale(10), 400, true),
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        for f in [
            self.search,
            self.body,
            self.label,
            self.small,
            self.mono,
            self.mono_small,
            self.icon,
            self.icon_small,
        ] {
            if !f.is_null() {
                unsafe { DeleteObject(f.cast()) };
            }
        }
    }
}

fn make_mono_font(height: i32, weight: i32) -> HFONT {
    let face = w!("Consolas");
    unsafe {
        CreateFontW(
            -height.max(10),
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            1,
            OUT_TT_PRECIS as u32,
            0,
            CLEARTYPE_NATURAL_QUALITY,
            0,
            face,
        )
    }
}

fn make_font(height: i32, weight: i32, icons: bool) -> HFONT {
    let face = if icons {
        w!("Segoe Fluent Icons")
    } else {
        w!("Segoe UI Variable Text")
    };
    unsafe {
        CreateFontW(
            -height.max(10),
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            1,
            OUT_TT_PRECIS as u32,
            0,
            CLEARTYPE_NATURAL_QUALITY,
            0,
            face,
        )
    }
}

/// Offscreen 32-bit top-down DIB canvas with anti-aliased rounded rects and coverage text.
pub struct Canvas {
    dc: HDC,
    bitmap: HBITMAP,
    old_bitmap: HGDIOBJ,
    pixels: *mut u32,
    mask_dc: HDC,
    mask_bitmap: HBITMAP,
    old_mask_bitmap: HGDIOBJ,
    mask_pixels: *const u32,
    width: i32,
    height: i32,
    clip_y_min: i32,
    clip_y_max: i32,
    clip_x_min: i32,
    clip_x_max: i32,
}

impl Canvas {
    /// Creates an offscreen 32-bit DIB. When `glass == true`, applies a smoked-glass
    /// premultiplied tint over Windows 11 DWM Acrylic; otherwise fills opaquely.
    pub fn new(
        dst: HDC,
        width: i32,
        height: i32,
        bg_hex: u32,
        dark: bool,
        glass: bool,
    ) -> Option<Self> {
        if width <= 0 || height <= 0 {
            return None;
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let dc = unsafe { CreateCompatibleDC(dst) };
        if dc.is_null() {
            return None;
        }
        let mut bits = null_mut();
        let bitmap =
            unsafe { CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0) };
        if bitmap.is_null() || bits.is_null() {
            if !bitmap.is_null() {
                unsafe { DeleteObject(bitmap.cast()) };
            }
            unsafe { DeleteDC(dc) };
            return None;
        }
        let old_bitmap = unsafe { SelectObject(dc, bitmap.cast()) };

        let mask_dc = unsafe { CreateCompatibleDC(dst) };
        let mut mask_bits = null_mut();
        let mask_bitmap = if mask_dc.is_null() {
            null_mut()
        } else {
            unsafe {
                CreateDIBSection(
                    mask_dc,
                    &info,
                    DIB_RGB_COLORS,
                    &mut mask_bits,
                    null_mut(),
                    0,
                )
            }
        };
        if mask_dc.is_null() || mask_bitmap.is_null() || mask_bits.is_null() {
            if !mask_bitmap.is_null() {
                unsafe { DeleteObject(mask_bitmap.cast()) };
            }
            if !mask_dc.is_null() {
                unsafe { DeleteDC(mask_dc) };
            }
            unsafe {
                SelectObject(dc, old_bitmap);
                DeleteObject(bitmap.cast());
                DeleteDC(dc);
            }
            return None;
        }
        let old_mask_bitmap = unsafe { SelectObject(mask_dc, mask_bitmap.cast()) };

        let pixels = bits.cast::<u32>();
        let fill = if glass {
            if dark {
                premultiply(DARK_GLASS_TINT, DARK_GLASS_ALPHA)
            } else {
                premultiply(LIGHT_GLASS_TINT, LIGHT_GLASS_ALPHA)
            }
        } else {
            bg_hex | 0xff00_0000
        };
        let total = (width * height) as usize;
        unsafe {
            std::slice::from_raw_parts_mut(pixels, total).fill(fill);
            SetBkMode(mask_dc, TRANSPARENT as i32);
            SetTextColor(mask_dc, 0x00ff_ffff);
        }
        Some(Self {
            dc,
            bitmap,
            old_bitmap,
            pixels,
            mask_dc,
            mask_bitmap,
            old_mask_bitmap,
            mask_pixels: mask_bits.cast(),
            width,
            height,
            clip_y_min: 0,
            clip_y_max: height,
            clip_x_min: 0,
            clip_x_max: width,
        })
    }

    /// Clears color and alpha-mask backing buffers in place so a reused `Canvas` starts
    /// byte-for-byte identical to a freshly created `Canvas::new`.
    pub fn reset(&mut self, bg_hex: u32, dark: bool, glass: bool) {
        let fill = if glass {
            if dark {
                premultiply(DARK_GLASS_TINT, DARK_GLASS_ALPHA)
            } else {
                premultiply(LIGHT_GLASS_TINT, LIGHT_GLASS_ALPHA)
            }
        } else {
            bg_hex | 0xff00_0000
        };
        let total = (self.width * self.height) as usize;
        unsafe {
            std::slice::from_raw_parts_mut(self.pixels, total).fill(fill);
            std::slice::from_raw_parts_mut(self.mask_pixels.cast_mut(), total).fill(0);
            SetBkMode(self.mask_dc, TRANSPARENT as i32);
            SetTextColor(self.mask_dc, 0x00ff_ffff);
        }
        self.clip_y_min = 0;
        self.clip_y_max = self.height;
        self.clip_x_min = 0;
        self.clip_x_max = self.width;
    }

    /// Takes a reusable `Canvas` from `slot` (detached so `&mut WindowCtx` stays free during paint),
    /// reallocating DIBs only when `(width, height)` changes.
    pub fn take_or_new(
        slot: &std::cell::RefCell<Option<Self>>,
        dst: HDC,
        width: i32,
        height: i32,
        bg_hex: u32,
        dark: bool,
        glass: bool,
    ) -> Option<Self> {
        let existing = slot.borrow_mut().take();
        match existing {
            Some(mut c) if c.width == width && c.height == height => {
                c.reset(bg_hex, dark, glass);
                Some(c)
            }
            _ => Self::new(dst, width, height, bg_hex, dark, glass),
        }
    }

    pub fn hdc(&self) -> HDC {
        self.dc
    }

    /// Restricts pixel output vertically to `[top, bottom)` for clean smooth-scroll clipping.
    pub fn set_clip_y(&mut self, top: i32, bottom: i32) {
        self.clip_y_min = top.clamp(0, self.height);
        self.clip_y_max = bottom.clamp(self.clip_y_min, self.height);
    }

    /// Restores full-canvas vertical clipping.
    pub fn clear_clip_y(&mut self) {
        self.clip_y_min = 0;
        self.clip_y_max = self.height;
    }

    /// Restricts pixel output horizontally to `[left, right)` for smooth pill-strip scrolling.
    pub fn set_clip_x(&mut self, left: i32, right: i32) {
        self.clip_x_min = left.clamp(0, self.width);
        self.clip_x_max = right.clamp(self.clip_x_min, self.width);
    }

    /// Restores full-canvas horizontal clipping.
    pub fn clear_clip_x(&mut self) {
        self.clip_x_min = 0;
        self.clip_x_max = self.width;
    }

    /// Draws an anti-aliased filled rounded rectangle with premultiplied `max_alpha` (`0..=255`).
    pub fn rounded_rect_alpha(&mut self, r: RECT, radius: i32, hex: u32, max_alpha: u32) {
        let x0 = r.left.max(self.clip_x_min);
        let y0 = r.top.max(self.clip_y_min);
        let x1 = r.right.min(self.clip_x_max);
        let y1 = r.bottom.min(self.clip_y_max);
        if x0 >= x1 || y0 >= y1 || max_alpha == 0 {
            return;
        }
        let rad = radius
            .min((r.right - r.left) / 2)
            .min((r.bottom - r.top) / 2)
            .max(0);
        for y in y0..y1 {
            let dy = (rad - (y - r.top).min(r.bottom - 1 - y)).max(0);
            for x in x0..x1 {
                let dx = (rad - (x - r.left).min(r.right - 1 - x)).max(0);
                let cov = if dx == 0 || dy == 0 {
                    255u32
                } else {
                    let dist = (dx as f32 - 0.5).hypot(dy as f32 - 0.5);
                    ((rad as f32 + 0.5 - dist).clamp(0.0, 1.0) * 255.0) as u32
                };
                let alpha = (cov * max_alpha + 127) / 255;
                if alpha == 0 {
                    continue;
                }
                let ptr = unsafe { self.pixels.add((y * self.width + x) as usize) };
                if alpha == 255 {
                    unsafe { *ptr = hex | 0xff00_0000 };
                } else {
                    let dst = unsafe { *ptr };
                    unsafe { *ptr = over(hex, alpha, dst) };
                }
            }
        }
    }

    /// Draws an opaque anti-aliased filled rounded rectangle.
    pub fn rounded_rect(&mut self, r: RECT, radius: i32, hex: u32) {
        self.rounded_rect_alpha(r, radius, hex, 255);
    }

    /// Draws a rounded rectangle with a razor-sharp 1px hairline border.
    /// The border is rendered ONLY on the outer 1px ring so it never bleeds behind translucent fills.
    pub fn rounded_bordered_alpha(
        &mut self,
        r: RECT,
        radius: i32,
        fill: u32,
        fill_alpha: u32,
        border: u32,
        border_alpha: u32,
    ) {
        let x0 = r.left.max(self.clip_x_min);
        let y0 = r.top.max(self.clip_y_min);
        let x1 = r.right.min(self.clip_x_max);
        let y1 = r.bottom.min(self.clip_y_max);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let rad = radius
            .min((r.right - r.left) / 2)
            .min((r.bottom - r.top) / 2)
            .max(0);
        let in_l = r.left + 1;
        let in_t = r.top + 1;
        let in_r = r.right - 1;
        let in_b = r.bottom - 1;
        let in_rad = (rad - 1).max(0);

        for y in y0..y1 {
            let dy_o = (rad - (y - r.top).min(r.bottom - 1 - y)).max(0);
            let inside_y = y >= in_t && y < in_b;
            let dy_i = if inside_y {
                (in_rad - (y - in_t).min(in_b - 1 - y)).max(0)
            } else {
                0
            };
            for x in x0..x1 {
                let dx_o = (rad - (x - r.left).min(r.right - 1 - x)).max(0);
                let cov_o = if dx_o == 0 || dy_o == 0 {
                    255u32
                } else {
                    let dist = (dx_o as f32 - 0.5).hypot(dy_o as f32 - 0.5);
                    ((rad as f32 + 0.5 - dist).clamp(0.0, 1.0) * 255.0) as u32
                };
                if cov_o == 0 {
                    continue;
                }
                let cov_i = if inside_y && x >= in_l && x < in_r {
                    let dx_i = (in_rad - (x - in_l).min(in_r - 1 - x)).max(0);
                    if dx_i == 0 || dy_i == 0 {
                        255u32
                    } else {
                        let dist = (dx_i as f32 - 0.5).hypot(dy_i as f32 - 0.5);
                        ((in_rad as f32 + 0.5 - dist).clamp(0.0, 1.0) * 255.0) as u32
                    }
                } else {
                    0u32
                };

                let ptr = unsafe { self.pixels.add((y * self.width + x) as usize) };
                let mut dst = unsafe { *ptr };
                if cov_i > 0 && fill_alpha > 0 {
                    let fa = (cov_i * fill_alpha + 127) / 255;
                    dst = if fa == 255 {
                        fill | 0xff00_0000
                    } else {
                        over(fill, fa, dst)
                    };
                }
                let ring = cov_o.saturating_sub(cov_i);
                if ring > 0 && border_alpha > 0 {
                    let ba = (ring * border_alpha + 127) / 255;
                    dst = if ba == 255 {
                        border | 0xff00_0000
                    } else {
                        over(border, ba, dst)
                    };
                }
                unsafe { *ptr = dst };
            }
        }
    }

    /// Blits a premultiplied BGRA8 image aspect-ratio-preserving (centered contain-fit)
    /// into `r` with anti-aliased rounded corners, respecting vertical smooth-scroll clipping.
    pub fn blit_bgra_rounded(
        &mut self,
        r: RECT,
        radius: i32,
        src_w: u32,
        src_h: u32,
        src_bgra: &[u8],
    ) {
        self.blit_bgra_rounded_zoomed(r, radius, src_w, src_h, src_bgra, 1.0, 0.0, 0.0);
    }

    /// Fills a rounded rectangle with a light/dark checkerboard for transparent image previews.
    pub fn fill_checkerboard_rounded(
        &mut self,
        r: RECT,
        radius: i32,
        tile_px: i32,
        c1: u32,
        c2: u32,
    ) {
        let w = r.right - r.left;
        let h = r.bottom - r.top;
        if w <= 0 || h <= 0 {
            return;
        }
        let tile = tile_px.max(4);
        let rad = radius.min(w / 2).min(h / 2).max(0);
        let x0 = r.left.max(0);
        let y0 = r.top.max(self.clip_y_min);
        let x1 = r.right.min(self.width);
        let y1 = r.bottom.min(self.clip_y_max);
        for y in y0..y1 {
            let dy = (rad - (y - r.top).min(r.bottom - 1 - y)).max(0);
            let ty = (y - r.top) / tile;
            for x in x0..x1 {
                let dx = (rad - (x - r.left).min(r.right - 1 - x)).max(0);
                let cov = if dx == 0 || dy == 0 {
                    255u32
                } else {
                    let dist = (dx as f32 - 0.5).hypot(dy as f32 - 0.5);
                    ((rad as f32 + 0.5 - dist).clamp(0.0, 1.0) * 255.0) as u32
                };
                if cov == 0 {
                    continue;
                }
                let tx = (x - r.left) / tile;
                let color = if (tx + ty) % 2 == 0 { c1 } else { c2 };
                let ptr = unsafe { self.pixels.add((y * self.width + x) as usize) };
                if cov == 255 {
                    unsafe { *ptr = premultiply(color, 255) };
                } else {
                    let dst = unsafe { *ptr };
                    unsafe { *ptr = over(color, cov, dst) };
                }
            }
        }
    }

    /// Blits a premultiplied BGRA8 image into `r` using a relative `zoom` factor (`1.0` = fit)
    /// and pixel pan offset `(pan_x, pan_y)` clipped to `r` with anti-aliased rounded corners.
    #[allow(clippy::too_many_arguments)]
    pub fn blit_bgra_rounded_zoomed(
        &mut self,
        r: RECT,
        radius: i32,
        src_w: u32,
        src_h: u32,
        src_bgra: &[u8],
        zoom: f32,
        pan_x: f32,
        pan_y: f32,
    ) {
        let box_w = r.right - r.left;
        let box_h = r.bottom - r.top;
        if box_w <= 0 || box_h <= 0 || src_w == 0 || src_h == 0 {
            return;
        }
        let expected = (src_w as usize)
            .saturating_mul(src_h as usize)
            .saturating_mul(4);
        if src_bgra.len() < expected {
            return;
        }
        let eff_zoom = zoom.clamp(0.1, 10.0);
        let fit = fit_rect_contain(r, src_w, src_h);
        let is_fit = (eff_zoom - 1.0).abs() < 0.005 && pan_x.abs() < 0.5 && pan_y.abs() < 0.5;
        let clip_r = if is_fit { fit } else { r };
        let draw_w = ((fit.right - fit.left) as f32 * eff_zoom).max(1.0);
        let draw_h = ((fit.bottom - fit.top) as f32 * eff_zoom).max(1.0);
        let cx = (r.left + r.right) as f32 * 0.5 + pan_x;
        let cy = (r.top + r.bottom) as f32 * 0.5 + pan_y;
        let dl = cx - draw_w * 0.5;
        let dt = cy - draw_h * 0.5;
        let x0 = (dl.floor() as i32).max(clip_r.left).max(0);
        let y0 = (dt.floor() as i32).max(clip_r.top).max(self.clip_y_min);
        let x1 = ((dl + draw_w).ceil() as i32)
            .min(clip_r.right)
            .min(self.width);
        let y1 = ((dt + draw_h).ceil() as i32)
            .min(clip_r.bottom)
            .min(self.clip_y_max);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let rad = radius
            .min((clip_r.right - clip_r.left) / 2)
            .min((clip_r.bottom - clip_r.top) / 2)
            .max(0);
        for y in y0..y1 {
            let dy = (rad - (y - clip_r.top).min(clip_r.bottom - 1 - y)).max(0);
            let fy = ((y as f32 + 0.5) - dt) * src_h as f32 / draw_h - 0.5;
            for x in x0..x1 {
                let dx = (rad - (x - clip_r.left).min(clip_r.right - 1 - x)).max(0);
                let cov = if dx == 0 || dy == 0 {
                    255u32
                } else {
                    let dist = (dx as f32 - 0.5).hypot(dy as f32 - 0.5);
                    ((rad as f32 + 0.5 - dist).clamp(0.0, 1.0) * 255.0) as u32
                };
                if cov == 0 {
                    continue;
                }
                let fx = ((x as f32 + 0.5) - dl) * src_w as f32 / draw_w - 0.5;
                let (sb, sg, sr, sa) = sample_bgra_bilinear(src_bgra, src_w, src_h, fx, fy);
                let ptr = unsafe { self.pixels.add((y * self.width + x) as usize) };
                if cov == 255 && sa == 255 {
                    unsafe { *ptr = (255 << 24) | (sr << 16) | (sg << 8) | sb };
                } else {
                    let eff_a = (sa * cov + 127) / 255;
                    let eff_r = (sr * cov + 127) / 255;
                    let eff_g = (sg * cov + 127) / 255;
                    let eff_b = (sb * cov + 127) / 255;
                    let inv = 255 - eff_a;
                    let dst = unsafe { *ptr };
                    let out_a = eff_a + (((dst >> 24) & 0xff) * inv + 127) / 255;
                    let out_r = eff_r + (((dst >> 16) & 0xff) * inv + 127) / 255;
                    let out_g = eff_g + (((dst >> 8) & 0xff) * inv + 127) / 255;
                    let out_b = eff_b + ((dst & 0xff) * inv + 127) / 255;
                    unsafe { *ptr = (out_a << 24) | (out_r << 16) | (out_g << 8) | out_b };
                }
            }
        }
    }

    /// Draws an opaque rounded rectangle with a crisp 1px hairline border.
    pub fn rounded_bordered(&mut self, r: RECT, radius: i32, fill: u32, border: u32) {
        self.rounded_bordered_alpha(r, radius, fill, 255, border, 255);
    }

    /// Draws live Annotate tool shape preview clamped to `img_rc` reusing core BGRA8 rasterizers.
    pub(crate) fn draw_annotate_preview(
        &mut self,
        img_rc: RECT,
        tool: clipvaz_core::image_dib::AnnotateTool,
        p0: (i32, i32),
        p1: (i32, i32),
        rgb: u32,
    ) {
        use clipvaz_core::image_dib::{
            AnnotateTool, draw_arrow_bgra, draw_ellipse_outline_bgra, draw_highlight_rect_bgra,
            draw_line_bgra, draw_rect_outline_bgra,
        };
        if self.pixels.is_null() || self.width <= 0 || self.height <= 0 {
            return;
        }
        let max_x = img_rc.right.saturating_sub(1).max(img_rc.left);
        let max_y = img_rc.bottom.saturating_sub(1).max(img_rc.top);
        let c0 = (
            p0.0.clamp(img_rc.left, max_x),
            p0.1.clamp(img_rc.top, max_y),
        );
        let c1 = (
            p1.0.clamp(img_rc.left, max_x),
            p1.1.clamp(img_rc.top, max_y),
        );
        let bounds = [
            c0.0.min(c1.0).max(0) as u32,
            c0.1.min(c1.1).max(0) as u32,
            c0.0.max(c1.0).max(0) as u32,
            c0.1.max(c1.1).max(0) as u32,
        ];
        let dims = (self.width as u32, self.height as u32);
        let len = (self.width as usize)
            .saturating_mul(self.height as usize)
            .saturating_mul(4);
        let buf = unsafe { std::slice::from_raw_parts_mut(self.pixels as *mut u8, len) };
        match tool {
            AnnotateTool::Blur => {}
            AnnotateTool::Arrow => draw_arrow_bgra(buf, dims, c0, c1, 2, rgb),
            AnnotateTool::Line => draw_line_bgra(buf, dims, c0, c1, 2, rgb, 255),
            AnnotateTool::Rect => draw_rect_outline_bgra(buf, dims, bounds, 2, rgb),
            AnnotateTool::Ellipse => draw_ellipse_outline_bgra(buf, dims, bounds, 2, rgb),
            AnnotateTool::Highlight => draw_highlight_rect_bgra(buf, dims, bounds, rgb, 88),
        }
    }

    /// Draws a horizontal/vertical hairline with premultiplied alpha.
    pub fn fill_rect_alpha(&mut self, r: RECT, hex: u32, alpha: u32) {
        self.rounded_rect_alpha(r, 0, hex, alpha);
    }

    /// Draws single-line vertically centered left-aligned text with ellipsis.
    pub fn text(&mut self, font: HFONT, hex: u32, rect: RECT, text: &str) {
        self.draw_masked_text(font, hex, rect, text, 0x0000_8824); // DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX
    }

    /// Measures single-line pixel width of `text` using `font` (hard-clamped at 512 chars
    /// on a valid UTF-8 boundary so giant 1-line minified payloads never freeze GDI shaping).
    pub fn measure_text_width(&self, font: HFONT, text: &str) -> i32 {
        if text.is_empty() {
            return 0;
        }
        let clamped = clamp_text_for_gdi(text, 512);
        let mut sz = SIZE { cx: 0, cy: 0 };
        with_utf16_buf(clamped, |wbuf| unsafe {
            let old = SelectObject(self.mask_dc, font.cast());
            GetTextExtentPoint32W(self.mask_dc, wbuf.as_ptr(), wbuf.len() as i32, &mut sz);
            SelectObject(self.mask_dc, old);
        });
        sz.cx.max(0)
    }

    /// Draws a sequence of syntax-colored spans on a single line inside `rect`,
    /// stopping cleanly with ellipsis if the remaining horizontal space runs out.
    pub fn text_spans(&mut self, font: HFONT, rect: RECT, spans: &[(&str, u32)]) {
        let mut x = rect.left;
        for &(segment, hex) in spans {
            if x >= rect.right {
                break;
            }
            if segment.is_empty() {
                continue;
            }
            let seg_w = self.measure_text_width(font, segment);
            let span_rc = RECT {
                left: x,
                top: rect.top,
                right: rect.right,
                bottom: rect.bottom,
            };
            if x + seg_w > rect.right {
                // Draw final clipped segment with ellipsis and stop.
                self.draw_masked_text(font, hex, span_rc, segment, 0x0000_8824);
                break;
            }
            if !segment.chars().all(char::is_whitespace) {
                self.draw_masked_text(font, hex, span_rc, segment, 0x0000_0824); // DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX
            }
            x += seg_w;
        }
    }

    /// Draws single-line centered text (ideal for keycaps).
    pub fn text_centered(&mut self, font: HFONT, hex: u32, rect: RECT, text: &str) {
        self.draw_masked_text(font, hex, rect, text, 0x0000_0825); // DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_NOPREFIX
    }

    /// Draws single-line right-aligned text.
    pub fn text_right(&mut self, font: HFONT, hex: u32, rect: RECT, text: &str) {
        self.draw_masked_text(font, hex, rect, text, 0x0000_0826); // DT_SINGLELINE | DT_VCENTER | DT_RIGHT | DT_NOPREFIX
    }

    /// Draws multi-line wrapped text for empty/recovery messages.
    pub fn text_wrapped(&mut self, font: HFONT, hex: u32, rect: RECT, text: &str) {
        self.draw_masked_text(font, hex, rect, text, 0x0000_0810); // DT_WORDBREAK | DT_NOPREFIX
    }

    fn draw_masked_text(&mut self, font: HFONT, hex: u32, mut rect: RECT, text: &str, flags: u32) {
        let x0 = rect.left.max(self.clip_x_min);
        let y0 = rect.top.max(self.clip_y_min);
        let x1 = rect.right.min(self.clip_x_max);
        let y1 = rect.bottom.min(self.clip_y_max);
        if x0 >= x1 || y0 >= y1 || text.is_empty() {
            return;
        }
        // Hard text-shaping clamp: 512 chars for single-line, 4096 chars for wrapped text.
        let max_chars = if (flags & 0x0000_0020) != 0 {
            512
        } else {
            4096
        };
        let clamped = clamp_text_for_gdi(text, max_chars);
        with_utf16_buf(clamped, |wbuf| unsafe {
            PatBlt(self.mask_dc, x0, y0, x1 - x0, y1 - y0, BLACKNESS);
            let old = SelectObject(self.mask_dc, font.cast());
            DrawTextW(
                self.mask_dc,
                wbuf.as_mut_ptr(),
                wbuf.len() as i32,
                &mut rect,
                flags,
            );
            SelectObject(self.mask_dc, old);
            GdiFlush();
        });
        // Light-on-dark stems benefit from gentle sRGB gamma lift so ClearType glyphs stay crisp.
        let light_text = (((hex >> 16) & 0xff) + ((hex >> 8) & 0xff) + (hex & 0xff)) > 380;
        for y in y0..y1 {
            for x in x0..x1 {
                let idx = (y * self.width + x) as usize;
                let px = unsafe { *self.mask_pixels.add(idx) };
                if (px & 0x00ff_ffff) == 0 {
                    continue;
                }
                let r = (px >> 16) & 0xff;
                let g = (px >> 8) & 0xff;
                let b = px & 0xff;
                let lum = (r * 77 + g * 150 + b * 29 + 128) >> 8;
                let cov = if light_text {
                    ((lum * (382 - lum / 2)) + 127) / 255
                } else {
                    lum
                }
                .min(255);
                let ptr = unsafe { self.pixels.add(idx) };
                unsafe { *ptr = over(hex, cov, *ptr) };
            }
        }
    }

    /// Measures the pixel width of a UTF-16 slice with `font` using the offscreen mask DC.
    pub fn measure_wide_width(&self, font: HFONT, wide_slice: &[u16]) -> i32 {
        if wide_slice.is_empty() {
            return 0;
        }
        let mut sz = SIZE::default();
        unsafe {
            let old = SelectObject(self.mask_dc, font.cast());
            GetTextExtentPoint32W(
                self.mask_dc,
                wide_slice.as_ptr(),
                wide_slice.len() as i32,
                &mut sz,
            );
            SelectObject(self.mask_dc, old);
        }
        sz.cx.max(0)
    }

    /// Alpha-composites a 32-bit premultiplied ARGB icon bitmap onto the canvas at `(dst_x, dst_y)`.
    pub fn blit_argb(&mut self, dst_x: i32, dst_y: i32, w: i32, h: i32, src: &[u32]) {
        for sy in 0..h {
            let ty = dst_y + sy;
            if ty < self.clip_y_min || ty >= self.clip_y_max {
                continue;
            }
            for sx in 0..w {
                let tx = dst_x + sx;
                if tx < 0 || tx >= self.width {
                    continue;
                }
                let s = src[(sy * w + sx) as usize];
                let sa = (s >> 24) & 0xff;
                if sa == 0 {
                    continue;
                }
                let ptr = unsafe { self.pixels.add((ty * self.width + tx) as usize) };
                if sa == 255 {
                    unsafe { *ptr = s };
                } else {
                    let dst = unsafe { *ptr };
                    let inv = 255 - sa;
                    let da = (dst >> 24) & 0xff;
                    let oa = (sa + (da * inv + 127) / 255).min(255);
                    let or =
                        (((s >> 16) & 0xff) + (((dst >> 16) & 0xff) * inv + 127) / 255).min(255);
                    let og = (((s >> 8) & 0xff) + (((dst >> 8) & 0xff) * inv + 127) / 255).min(255);
                    let ob = ((s & 0xff) + ((dst & 0xff) * inv + 127) / 255).min(255);
                    unsafe { *ptr = (oa << 24) | (or << 16) | (og << 8) | ob };
                }
            }
        }
    }

    /// Blits the completed offscreen DIB to `dst` in one flicker-free copy.
    pub fn blit(&self, dst: HDC) {
        unsafe {
            GdiFlush();
            BitBlt(dst, 0, 0, self.width, self.height, self.dc, 0, 0, SRCCOPY);
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.mask_dc, self.old_mask_bitmap);
            DeleteObject(self.mask_bitmap.cast());
            DeleteDC(self.mask_dc);
            SelectObject(self.dc, self.old_bitmap);
            DeleteObject(self.bitmap.cast());
            DeleteDC(self.dc);
        }
    }
}

/// Bilinearly samples a premultiplied BGRA8 buffer at fractional coordinates `(fx, fy)`.
#[inline]
fn sample_bgra_bilinear(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    fx: f32,
    fy: f32,
) -> (u32, u32, u32, u32) {
    let max_x = (src_w - 1) as f32;
    let max_y = (src_h - 1) as f32;
    let cx = fx.clamp(0.0, max_x);
    let cy = fy.clamp(0.0, max_y);
    let x0 = cx.floor() as usize;
    let y0 = cy.floor() as usize;
    let x1 = (x0 + 1).min(src_w as usize - 1);
    let y1 = (y0 + 1).min(src_h as usize - 1);
    let tx = cx - x0 as f32;
    let ty = cy - y0 as f32;
    let w00 = (1.0 - tx) * (1.0 - ty);
    let w10 = tx * (1.0 - ty);
    let w01 = (1.0 - tx) * ty;
    let w11 = tx * ty;
    let stride = src_w as usize;
    let i00 = (y0 * stride + x0) * 4;
    let i10 = (y0 * stride + x1) * 4;
    let i01 = (y1 * stride + x0) * 4;
    let i11 = (y1 * stride + x1) * 4;
    let b = (src[i00] as f32 * w00
        + src[i10] as f32 * w10
        + src[i01] as f32 * w01
        + src[i11] as f32 * w11)
        .round() as u32;
    let g = (src[i00 + 1] as f32 * w00
        + src[i10 + 1] as f32 * w10
        + src[i01 + 1] as f32 * w01
        + src[i11 + 1] as f32 * w11)
        .round() as u32;
    let r = (src[i00 + 2] as f32 * w00
        + src[i10 + 2] as f32 * w10
        + src[i01 + 2] as f32 * w01
        + src[i11 + 2] as f32 * w11)
        .round() as u32;
    let a = (src[i00 + 3] as f32 * w00
        + src[i10 + 3] as f32 * w10
        + src[i01 + 3] as f32 * w01
        + src[i11 + 3] as f32 * w11)
        .round() as u32;
    (b.min(255), g.min(255), r.min(255), a.min(255))
}

/// Computes a centered aspect-ratio-preserving contain-fit `RECT` inside `r`.
pub fn fit_rect_contain(r: RECT, src_w: u32, src_h: u32) -> RECT {
    let box_w = (r.right - r.left).max(1);
    let box_h = (r.bottom - r.top).max(1);
    if src_w == 0 || src_h == 0 {
        return r;
    }
    let scale = (box_w as f32 / src_w as f32).min(box_h as f32 / src_h as f32);
    let fit_w = ((src_w as f32 * scale).round() as i32).clamp(1, box_w);
    let fit_h = ((src_h as f32 * scale).round() as i32).clamp(1, box_h);
    let left = r.left + (box_w - fit_w) / 2;
    let top = r.top + (box_h - fit_h) / 2;
    RECT {
        left,
        top,
        right: left + fit_w,
        bottom: top + fit_h,
    }
}

/// Hard-clamps text to at most `max_chars` Unicode scalar values on a valid UTF-8 boundary
/// before passing to GDI `DrawTextW` / `GetTextExtentPoint32W` (prevents 1-line minified freeze).
/// Encodes `s` into a stack `[u16; 128]` buffer when possible, avoiding per-label heap
/// allocations during `WM_PAINT`; falls back to `Vec<u16>` only for longer strings.
fn with_utf16_buf<R>(s: &str, f: impl FnOnce(&mut [u16]) -> R) -> R {
    const STACK_CAP: usize = 128;
    if s.len() <= STACK_CAP {
        let mut stack = [0u16; STACK_CAP];
        let mut len = 0usize;
        for u in s.encode_utf16() {
            if len == STACK_CAP {
                let mut heap: Vec<u16> = s.encode_utf16().collect();
                return f(&mut heap);
            }
            stack[len] = u;
            len += 1;
        }
        return f(&mut stack[..len]);
    }
    let mut heap: Vec<u16> = s.encode_utf16().collect();
    f(&mut heap)
}

fn clamp_text_for_gdi(text: &str, max_chars: usize) -> &str {
    if text.len() <= max_chars {
        return text;
    }
    match text.char_indices().nth(max_chars) {
        Some((byte_idx, _)) => &text[..byte_idx],
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_rect_contain_preserves_aspect_ratio_for_portrait_and_landscape() {
        let well = RECT {
            left: 14,
            top: 0,
            right: 406,
            bottom: 60,
        };
        // Portrait 452x517 in 392x60 well -> height 60, width ~52 (never stretched to 392!)
        let p = fit_rect_contain(well, 452, 517);
        assert_eq!(p.bottom - p.top, 60);
        assert!((51..=54).contains(&(p.right - p.left)));
        // Landscape 1920x1080 in 392x60 well -> height 60, width ~107
        let l = fit_rect_contain(well, 1920, 1080);
        assert_eq!(l.bottom - l.top, 60);
        assert!((106..=108).contains(&(l.right - l.left)));
    }

    #[test]
    fn premultiply_scales_rgb_by_alpha() {
        assert_eq!(premultiply(0xffffff, 255), 0xffff_ffff);
        assert_eq!(premultiply(0xffffff, 0), 0x0000_0000);
        assert_eq!(premultiply(0x804020, 128), 0x8040_2010);
    }

    #[test]
    fn over_blends_opaquely() {
        assert_eq!(over(0xffffff, 255, 0xff16_171b), 0xffff_ffff);
        assert_eq!(over(0xffffff, 0, 0xff16_171b), 0xff16_171b);
    }

    #[test]
    fn contrast_ink_picks_dark_on_bright_accents_and_white_on_dark_accents() {
        assert_eq!(contrast_ink(0x10b981), 0x0a0d12);
        assert_eq!(contrast_ink(0x6ea8fe), 0x0a0d12);
        assert_eq!(contrast_ink(0x2563eb), 0xffffff);
        assert_eq!(contrast_ink(0x13161c), 0xffffff);
    }

    #[test]
    fn clamp_text_for_gdi_bounds_giant_utf8_on_char_boundary() {
        let short = "hello";
        assert_eq!(clamp_text_for_gdi(short, 512), "hello");
        let giant = "🚀".repeat(1000);
        let clamped = clamp_text_for_gdi(&giant, 128);
        assert_eq!(clamped.chars().count(), 128);
        assert!(clamped.is_char_boundary(clamped.len()));
    }

    #[test]
    fn with_utf16_buf_matches_std_for_short_and_long_strings() {
        let short = "History · 🔥";
        with_utf16_buf(short, |buf| {
            let expected: Vec<u16> = short.encode_utf16().collect();
            assert_eq!(buf, expected.as_slice());
        });
        let long = "x".repeat(200);
        with_utf16_buf(&long, |buf| {
            assert_eq!(buf.len(), 200);
        });
    }
}
