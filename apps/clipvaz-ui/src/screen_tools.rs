//! Ephemeral Win32 screen-capture mini-tools (`>pick` Eyedropper & `>ocr` Direct Snip-to-Text).
//! Zero background cost: desktop snapshot and overlay window exist ONLY during active selection
//! and are freed immediately on release or `Esc`.

use std::ptr::{null, null_mut};
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, EndPaint, GetDC, HBITMAP, HDC, PAINTSTRUCT, ReleaseDC,
    SRCCOPY, SelectObject,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, VK_ESCAPE};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetCursorPos,
    GetMessageW, GetSystemMetrics, GetWindowLongPtrW, IDC_CROSS, LoadCursorW, MSG, RegisterClassW,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_SHOW,
    SetForegroundWindow, SetWindowLongPtrW, ShowWindow, TranslateMessage, WM_CLOSE, WM_ERASEBKGND,
    WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONDOWN, WNDCLASSW,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows_sys::core::w;

use crate::render::{Canvas, Fonts, contrast_ink};

const OVERLAY_CLASS: *const u16 = w!("ClipvazScreenOverlayV1");
static OVERLAY_CLASS_INIT: OnceLock<()> = OnceLock::new();

#[derive(Clone, Copy, PartialEq, Eq)]
enum OverlayMode {
    Eyedropper,
    SnipOcr,
}

struct DesktopSnapshot {
    vx: i32,
    vy: i32,
    w: i32,
    h: i32,
    dc: HDC,
    bmp: HBITMAP,
    pixels: *const u32,
}

impl DesktopSnapshot {
    fn capture() -> Option<Self> {
        unsafe {
            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let w = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
            let h = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
            let screen_dc = GetDC(null_mut());
            if screen_dc.is_null() {
                return None;
            }
            let mem_dc = CreateCompatibleDC(screen_dc);
            if mem_dc.is_null() {
                ReleaseDC(null_mut(), screen_dc);
                return None;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h, // top-down BGRA
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: 0,
                    biSizeImage: 0,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                bmiColors: [std::mem::zeroed()],
            };
            let mut bits: *mut std::ffi::c_void = null_mut();
            let bmp = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bmp.is_null() || bits.is_null() {
                DeleteDC(mem_dc);
                ReleaseDC(null_mut(), screen_dc);
                return None;
            }
            let old = SelectObject(mem_dc, bmp.cast());
            let _ = BitBlt(mem_dc, 0, 0, w, h, screen_dc, vx, vy, SRCCOPY);
            SelectObject(mem_dc, old);
            ReleaseDC(null_mut(), screen_dc);
            Some(Self {
                vx,
                vy,
                w,
                h,
                dc: mem_dc,
                bmp,
                pixels: bits as *const u32,
            })
        }
    }

    fn pixel_rgb(&self, x: i32, y: i32) -> u32 {
        let cx = x.clamp(0, self.w - 1) as usize;
        let cy = y.clamp(0, self.h - 1) as usize;
        let bgra = unsafe { *self.pixels.add(cy * self.w as usize + cx) };
        bgra & 0x00ff_ffff
    }

    fn crop_bgra(&self, rect: RECT) -> Option<(u32, u32, Vec<u8>)> {
        let x0 = rect.left.clamp(0, self.w);
        let y0 = rect.top.clamp(0, self.h);
        let x1 = rect.right.clamp(0, self.w);
        let y1 = rect.bottom.clamp(0, self.h);
        let cw = (x1 - x0) as usize;
        let ch = (y1 - y0) as usize;
        if cw < 8 || ch < 8 || cw > 8192 || ch > 8192 {
            return None;
        }
        let mut out = Vec::with_capacity(cw * ch * 4);
        for row in y0..y1 {
            let src_row = unsafe {
                std::slice::from_raw_parts(
                    self.pixels
                        .add(row as usize * self.w as usize + x0 as usize),
                    cw,
                )
            };
            for &px in src_row {
                let b = (px & 0xff) as u8;
                let g = ((px >> 8) & 0xff) as u8;
                let r = ((px >> 16) & 0xff) as u8;
                out.extend_from_slice(&[b, g, r, 0xff]);
            }
        }
        Some((cw as u32, ch as u32, out))
    }
}

impl Drop for DesktopSnapshot {
    fn drop(&mut self) {
        unsafe {
            if !self.bmp.is_null() {
                DeleteObject(self.bmp.cast());
            }
            if !self.dc.is_null() {
                DeleteDC(self.dc);
            }
        }
    }
}

struct OverlayState {
    mode: OverlayMode,
    snap: DesktopSnapshot,
    fonts: Fonts,
    cursor_x: i32,
    cursor_y: i32,
    dragging: bool,
    drag_start: (i32, i32),
    picked_rgb: Option<u32>,
    snipped_rect: Option<RECT>,
    done: bool,
}

fn ensure_overlay_class() {
    OVERLAY_CLASS_INIT.get_or_init(|| unsafe {
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(overlay_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: GetModuleHandleW(null()),
            hIcon: null_mut(),
            hCursor: LoadCursorW(null_mut(), IDC_CROSS),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: OVERLAY_CLASS,
        };
        RegisterClassW(&wc);
    });
}

struct OverlayResult {
    picked_rgb: Option<u32>,
    crop: Option<(u32, u32, Vec<u8>)>,
    snipped_screen_rect: Option<RECT>,
}

fn run_overlay(mode: OverlayMode) -> Option<OverlayResult> {
    ensure_overlay_class();
    let snap = DesktopSnapshot::capture()?;
    let (vx, vy, w, h) = (snap.vx, snap.vy, snap.w, snap.h);
    let mut cur = POINT {
        x: vx + w / 2,
        y: vy + h / 2,
    };
    unsafe { GetCursorPos(&mut cur) };
    let mut state = Box::new(OverlayState {
        mode,
        snap,
        fonts: Fonts::new(|v| v),
        cursor_x: (cur.x - vx).clamp(0, w - 1),
        cursor_y: (cur.y - vy).clamp(0, h - 1),
        dragging: false,
        drag_start: (0, 0),
        picked_rgb: None,
        snipped_rect: None,
        done: false,
    });

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            OVERLAY_CLASS,
            w!("Clipvaz Capture"),
            WS_POPUP | WS_VISIBLE,
            vx,
            vy,
            w,
            h,
            null_mut(),
            null_mut(),
            GetModuleHandleW(null()),
            null(),
        )
    };
    if hwnd.is_null() {
        return None;
    }
    unsafe {
        SetWindowLongPtrW(
            hwnd,
            GWLP_USERDATA,
            (&mut *state as *mut OverlayState) as isize,
        );
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
        SetCapture(hwnd);
    }

    let mut msg = unsafe { std::mem::zeroed::<MSG>() };
    loop {
        if state.done {
            break;
        }
        let res = unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) };
        if res <= 0 {
            break;
        }
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    unsafe {
        ReleaseCapture();
        DestroyWindow(hwnd);
    }

    let (vx_off, vy_off) = (state.snap.vx, state.snap.vy);
    let snipped_screen_rect = state.snipped_rect.map(|r| RECT {
        left: r.left + vx_off,
        top: r.top + vy_off,
        right: r.right + vx_off,
        bottom: r.bottom + vy_off,
    });
    let crop = state.snipped_rect.and_then(|r| state.snap.crop_bgra(r));
    Some(OverlayResult {
        picked_rgb: state.picked_rgb,
        crop,
        snipped_screen_rect,
    })
}

/// Runs the ephemeral fullscreen region selector and resolves the underlying top-level window
/// (`GA_ROOT`) plus screen coordinates for a live DWM crop sticker (`/pin`).
pub fn capture_screen_region_target() -> Option<(usize, RECT)> {
    let rc = run_overlay(OverlayMode::SnipOcr)?.snipped_screen_rect?;
    let center = POINT {
        x: (rc.left + rc.right) / 2,
        y: (rc.top + rc.bottom) / 2,
    };
    let hit = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::WindowFromPoint(center) };
    if hit.is_null() {
        return None;
    }
    let root = unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::GetAncestor(hit, 2 /* GA_ROOT */)
    };
    let target = if root.is_null() { hit } else { root };
    Some((target as usize, rc))
}

/// Runs the ephemeral fullscreen Eyedropper with 9×9 zoom loupe and returns `0xRRGGBB` on click.
pub fn run_screen_eyedropper() -> Option<u32> {
    run_overlay(OverlayMode::Eyedropper).and_then(|r| r.picked_rgb)
}

/// Runs the ephemeral fullscreen region selector and returns raw top-down BGRA pixels
/// for the in-window Snip preview panel (no disk write, no premature clipboard mutation).
pub fn capture_screen_snip_bgra() -> Option<(u32, u32, Vec<u8>)> {
    run_overlay(OverlayMode::SnipOcr)?.crop
}

/// Runs the ephemeral fullscreen region selector and copies the cropped image directly
/// onto the Windows clipboard as `CF_DIB` without touching disk.
#[allow(dead_code)]
pub fn run_screen_snip_image() -> Option<(u32, u32)> {
    let (w, h, bgra) = capture_screen_snip_bgra()?;
    if copy_bgra_to_clipboard_dib(w, h, &bgra) {
        Some((w, h))
    } else {
        None
    }
}

/// Runs the ephemeral fullscreen Snip-to-Text overlay and compresses the cropped region to
/// lossless PNG (`<= 700 KiB`) without touching disk or holding UI state locks.
pub fn capture_screen_snip_png() -> Option<Vec<u8>> {
    const MAX_SNIP_OCR_BYTES: usize = 700 * 1024;
    let (w, h, bgra) = run_overlay(OverlayMode::SnipOcr)?.crop?;
    crate::link_preview::encode_bgra_to_png(w, h, &bgra, MAX_SNIP_OCR_BYTES)
}

/// Runs daemon-owned OCR on previously captured PNG bytes across IPC.
pub fn submit_screen_snip_ocr(
    client: &mut crate::ipc_client::DaemonClient,
    png_bytes: Vec<u8>,
) -> Option<String> {
    let text = client.run_image_ocr(png_bytes).ok()?;
    if text.trim().is_empty() {
        None
    } else {
        Some(text)
    }
}

/// Places a top-down 32-bit BGRA image buffer onto the Windows clipboard as standard `CF_DIB`
/// (bottom-up 32bpp BI_RGB) so it pastes cleanly into WhatsApp, Slack, Browser, Word, etc.
pub fn copy_bgra_to_clipboard_dib(w: u32, h: u32, bgra: &[u8]) -> bool {
    crate::win_clipboard::write_dib(w, h, bgra)
}

unsafe extern "system" fn overlay_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut OverlayState;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let st = unsafe { &mut *ptr };
    match msg {
        WM_ERASEBKGND => 1,
        WM_CLOSE => {
            st.done = true;
            0
        }
        WM_KEYDOWN => {
            if (wparam as u16) == VK_ESCAPE {
                // Never call PostQuitMessage inside a nested modal loop: leaving WM_QUIT in the
                // thread queue terminates the main popup's GetMessageW loop (force close).
                st.done = true;
            }
            0
        }
        WM_RBUTTONDOWN => {
            st.done = true;
            0
        }
        WM_MOUSEMOVE => {
            let x = (lparam & 0xffff) as i16 as i32;
            let y = ((lparam >> 16) & 0xffff) as i16 as i32;
            st.cursor_x = x.clamp(0, st.snap.w - 1);
            st.cursor_y = y.clamp(0, st.snap.h - 1);
            unsafe {
                windows_sys::Win32::Graphics::Gdi::InvalidateRect(hwnd, null_mut(), 0);
            }
            0
        }
        WM_LBUTTONDOWN => {
            let x = (lparam & 0xffff) as i16 as i32;
            let y = ((lparam >> 16) & 0xffff) as i16 as i32;
            st.cursor_x = x.clamp(0, st.snap.w - 1);
            st.cursor_y = y.clamp(0, st.snap.h - 1);
            match st.mode {
                OverlayMode::Eyedropper => {
                    st.picked_rgb = Some(st.snap.pixel_rgb(st.cursor_x, st.cursor_y));
                    st.done = true;
                }
                OverlayMode::SnipOcr => {
                    st.dragging = true;
                    st.drag_start = (st.cursor_x, st.cursor_y);
                    unsafe {
                        windows_sys::Win32::Graphics::Gdi::InvalidateRect(hwnd, null_mut(), 0);
                    }
                }
            }
            0
        }
        WM_LBUTTONUP => {
            if st.mode == OverlayMode::SnipOcr && st.dragging {
                st.dragging = false;
                st.snipped_rect = finalize_drag_rect(st.drag_start, (st.cursor_x, st.cursor_y));
                st.done = true;
            }
            0
        }
        WM_PAINT => {
            let mut ps = unsafe { std::mem::zeroed::<PAINTSTRUCT>() };
            let dst = unsafe { BeginPaint(hwnd, &mut ps) };
            paint_overlay(dst, st);
            unsafe { EndPaint(hwnd, &ps) };
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn paint_overlay(dst: HDC, st: &OverlayState) {
    let (w, h) = (st.snap.w, st.snap.h);
    let Some(mut canvas) = Canvas::new(dst, w, h, 0x0b0d11, true, false) else {
        return;
    };
    // Blit the frozen desktop snapshot directly into our canvas DIB.
    unsafe {
        let old = SelectObject(st.snap.dc, st.snap.bmp.cast());
        let _ = BitBlt(canvas.hdc(), 0, 0, w, h, st.snap.dc, 0, 0, SRCCOPY);
        SelectObject(st.snap.dc, old);
    }

    match st.mode {
        OverlayMode::Eyedropper => {
            let rgb = st.snap.pixel_rgb(st.cursor_x, st.cursor_y);
            let hex = format!("#{:06X}", rgb);
            let tw = clipvaz_core::role_tools::nearest_tailwind_color(rgb);
            let cell = 12;
            let grid = 9;
            let loupe_w = cell * grid;
            let loupe_h = cell * grid;
            let mut lx = st.cursor_x + 22;
            let mut ly = st.cursor_y + 22;
            if lx + loupe_w + 16 > w {
                lx = st.cursor_x - loupe_w - 22;
            }
            if ly + loupe_h + 46 > h {
                ly = st.cursor_y - loupe_h - 52;
            }
            let frame_rc = RECT {
                left: lx - 3,
                top: ly - 3,
                right: lx + loupe_w + 3,
                bottom: ly + loupe_h + 3,
            };
            canvas.rounded_bordered_alpha(frame_rc, 8, 0x0b0d11, 240, 0xffffff, 220);
            for gy in 0..grid {
                for gx in 0..grid {
                    let px = st
                        .snap
                        .pixel_rgb(st.cursor_x + gx - 4, st.cursor_y + gy - 4);
                    let r = RECT {
                        left: lx + gx * cell,
                        top: ly + gy * cell,
                        right: lx + (gx + 1) * cell,
                        bottom: ly + (gy + 1) * cell,
                    };
                    canvas.fill_rect_alpha(r, px, 255);
                }
            }
            // Highlight exact center target pixel
            let ctr = RECT {
                left: lx + 4 * cell,
                top: ly + 4 * cell,
                right: lx + 5 * cell,
                bottom: ly + 5 * cell,
            };
            canvas.rounded_bordered_alpha(ctr, 2, rgb, 255, contrast_ink(rgb), 255);

            // Live pill below loupe: swatch + `#HEX · tailwind`
            let pill_rc = RECT {
                left: lx - 3,
                top: ly + loupe_h + 8,
                right: (lx + loupe_w + 56).min(w - 6),
                bottom: ly + loupe_h + 34,
            };
            canvas.rounded_bordered_alpha(pill_rc, 6, 0x0d0f14, 242, 0x3b414f, 240);
            let sw_rc = RECT {
                left: pill_rc.left + 6,
                top: pill_rc.top + 6,
                right: pill_rc.left + 20,
                bottom: pill_rc.bottom - 6,
            };
            canvas.rounded_rect(sw_rc, 4, rgb);
            canvas.text(
                st.fonts.micro,
                0xf2f4f8,
                RECT {
                    left: sw_rc.right + 6,
                    top: pill_rc.top,
                    right: pill_rc.right - 6,
                    bottom: pill_rc.bottom,
                },
                &format!("{hex} · {tw}"),
            );
        }
        OverlayMode::SnipOcr => {
            // Dim full desktop softly, then restore bright selection rectangle if dragging.
            canvas.fill_rect_alpha(
                RECT {
                    left: 0,
                    top: 0,
                    right: w,
                    bottom: h,
                },
                0x000000,
                110,
            );
            if st.dragging {
                let (x0, y0) = st.drag_start;
                let sel = RECT {
                    left: x0.min(st.cursor_x),
                    top: y0.min(st.cursor_y),
                    right: x0.max(st.cursor_x),
                    bottom: y0.max(st.cursor_y),
                };
                let sw = sel.right - sel.left;
                let sh = sel.bottom - sel.top;
                if sw > 2 && sh > 2 {
                    unsafe {
                        let old = SelectObject(st.snap.dc, st.snap.bmp.cast());
                        let _ = BitBlt(
                            canvas.hdc(),
                            sel.left,
                            sel.top,
                            sw,
                            sh,
                            st.snap.dc,
                            sel.left,
                            sel.top,
                            SRCCOPY,
                        );
                        SelectObject(st.snap.dc, old);
                    }
                    canvas.rounded_bordered_alpha(sel, 2, 0x6ea8fe, 0, 0x6ea8fe, 255);
                    let lbl_rc = RECT {
                        left: sel.left,
                        top: (sel.top - 24).max(4),
                        right: (sel.left + 128).min(w - 4),
                        bottom: (sel.top - 4).max(24),
                    };
                    canvas.rounded_rect_alpha(lbl_rc, 4, 0x0d0f14, 230);
                    canvas.text_centered(
                        st.fonts.micro,
                        0xf2f4f8,
                        lbl_rc,
                        &format!("Text · {sw}×{sh}"),
                    );
                }
            } else {
                let hint_rc = RECT {
                    left: (w - 300) / 2,
                    top: 24,
                    right: (w + 300) / 2,
                    bottom: 54,
                };
                canvas.rounded_bordered_alpha(hint_rc, 8, 0x0d0f14, 235, 0x6ea8fe, 190);
                canvas.text_centered(
                    st.fonts.label,
                    0xf2f4f8,
                    hint_rc,
                    "Drag to copy text · Esc cancel",
                );
            }
        }
    }

    canvas.blit(dst);
}

fn finalize_drag_rect(start: (i32, i32), end: (i32, i32)) -> Option<RECT> {
    let rect = RECT {
        left: start.0.min(end.0),
        top: start.1.min(end.1),
        right: start.0.max(end.0),
        bottom: start.1.max(end.1),
    };
    (rect.right - rect.left >= 8 && rect.bottom - rect.top >= 8).then_some(rect)
}

#[cfg(test)]
mod tests {
    use super::finalize_drag_rect;

    #[test]
    fn encodes_valid_png_magic_within_ipc_budget() {
        let bgra = vec![0x10, 0x20, 0x30, 0x00, 0x40, 0x50, 0x60, 0xff];
        let png = crate::link_preview::encode_bgra_to_png(2, 1, &bgra, 700 * 1024).expect("png");
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(crate::link_preview::encode_bgra_to_png(2, 1, &bgra, 8).is_none());
    }

    #[test]
    fn finalize_drag_rect_normalizes_and_rejects_tiny_clicks() {
        assert!(finalize_drag_rect((10, 10), (14, 14)).is_none());
        let r = finalize_drag_rect((100, 80), (20, 10)).expect("valid rect");
        assert_eq!((r.left, r.top, r.right, r.bottom), (20, 10, 100, 80));
    }
}
