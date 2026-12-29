//! Native Windows 11 Fluent 2 Smoked/Frosted Acrylic Flyout Context Menu.
//! Replaces classic Win32 `CreatePopupMenu` / `TrackPopupMenuEx` with a crisp,
//! zero-flash, Dark/Light-aware flyout supporting icons, shortcuts, checkmarks,
//! destructive emphasis, keyboard navigation, and nested submenus.

use std::cell::RefCell;
use std::ptr::{null, null_mut};
use std::rc::Rc;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::DwmFlush;
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, GetMonitorInfoW, InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromPoint, PAINTSTRUCT, UpdateWindow,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::WM_MOUSELEAVE;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RETURN,
    VK_RIGHT, VK_SPACE, VK_UP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GWLP_USERDATA, GetClientRect, GetCursorPos, GetMessageW, GetWindowLongPtrW, GetWindowRect,
    IDC_ARROW, LoadCursorW, MSG, PM_NOREMOVE, PeekMessageW, PostMessageW, RegisterClassW,
    SW_SHOWNA, SWP_NOACTIVATE, SWP_NOZORDER, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, TranslateMessage, WA_INACTIVE, WM_ACTIVATE, WM_ERASEBKGND, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCACTIVATE, WM_NCCALCSIZE, WM_PAINT,
    WM_RBUTTONUP, WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows_sys::core::w;

use crate::popup_chrome::{apply_window_chrome, set_dwm_cloak};
use crate::render::{Canvas, Fonts, Palette};

const ROW_H_DIP: i32 = 30;
const SEP_H_DIP: i32 = 9;
const PAD_V_DIP: i32 = 5;
const PAD_H_DIP: i32 = 5;
const MIN_WIDTH_DIP: i32 = 204;
const MAX_WIDTH_DIP: i32 = 308;

/// Single item in a Fluent 2 flyout menu.
#[derive(Clone, Debug)]
pub enum MenuItem {
    Action {
        id: usize,
        label: String,
        shortcut: Option<String>,
        icon: Option<&'static str>,
        checked: bool,
        destructive: bool,
    },
    Separator,
    Submenu {
        label: String,
        icon: Option<&'static str>,
        items: Vec<MenuItem>,
    },
}

impl MenuItem {
    pub fn action(id: usize, label: impl Into<String>) -> Self {
        Self::Action {
            id,
            label: label.into(),
            shortcut: None,
            icon: None,
            checked: false,
            destructive: false,
        }
    }

    pub fn with_shortcut(mut self, shortcut: impl Into<String>) -> Self {
        if let Self::Action { shortcut: s, .. } = &mut self {
            *s = Some(shortcut.into());
        }
        self
    }

    pub fn with_icon(mut self, icon: &'static str) -> Self {
        match &mut self {
            Self::Action { icon: i, .. } | Self::Submenu { icon: i, .. } => *i = Some(icon),
            Self::Separator => {}
        }
        self
    }

    pub fn checked(mut self, is_checked: bool) -> Self {
        if let Self::Action { checked, .. } = &mut self {
            *checked = is_checked;
        }
        self
    }

    pub fn destructive(mut self) -> Self {
        if let Self::Action { destructive, .. } = &mut self {
            *destructive = true;
        }
        self
    }

    pub fn submenu(label: impl Into<String>, icon: Option<&'static str>, items: Vec<Self>) -> Self {
        Self::Submenu {
            label: label.into(),
            icon,
            items,
        }
    }

    fn is_selectable(&self) -> bool {
        !matches!(self, Self::Separator | Self::Action { id: 0, .. })
    }
}

#[derive(Clone, Copy)]
struct MenuStyle {
    dpi: i32,
    dark: bool,
    palette: Palette,
    depth: usize,
    initial_hover: Option<usize>,
}

const MAX_SUBMENU_DEPTH: usize = 4;

struct SharedResult {
    chosen: usize,
    done: bool,
    /// Open menu hierarchy from root (`depth == 0`) to deepest active submenu.
    open_stack: Vec<HWND>,
}

struct MenuPanel {
    hwnd: HWND,
    depth: usize,
    items: Vec<MenuItem>,
    row_tops: Vec<(i32, i32)>,
    hover_idx: Option<usize>,
    open_sub_idx: Option<usize>,
    dpi: i32,
    dark: bool,
    acrylic_active: bool,
    palette: Palette,
    fonts: Fonts,
    tracking_mouse: bool,
    shared: Rc<RefCell<SharedResult>>,
}

impl MenuPanel {
    fn dip(&self, v: i32) -> i32 {
        (v * self.dpi + 48) / 96
    }

    fn hit_row(&self, y: i32) -> Option<usize> {
        for (idx, &(top, bot)) in self.row_tops.iter().enumerate() {
            if y >= top && y < bot && self.items[idx].is_selectable() {
                return Some(idx);
            }
        }
        None
    }

    /// Destroys all open descendant submenus deeper than `self.depth` (deepest first).
    fn close_descendants(&mut self) {
        let to_destroy: Vec<HWND> = {
            let mut sh = self.shared.borrow_mut();
            if sh.open_stack.len() > self.depth + 1 {
                sh.open_stack.drain((self.depth + 1)..).collect()
            } else {
                Vec::new()
            }
        };
        for h in to_destroy.into_iter().rev() {
            if !h.is_null() {
                unsafe { DestroyWindow(h) };
            }
        }
        self.open_sub_idx = None;
    }

    fn open_submenu_for(&mut self, idx: usize, focus_child: bool) {
        if self.depth >= MAX_SUBMENU_DEPTH {
            return;
        }
        let child_alive = self.shared.borrow().open_stack.len() > self.depth + 1;
        if self.open_sub_idx == Some(idx) && child_alive {
            if focus_child
                && let Some(&child_hwnd) = self.shared.borrow().open_stack.get(self.depth + 1)
                && !child_hwnd.is_null()
            {
                unsafe { SetFocus(child_hwnd) };
            }
            return;
        }
        self.close_descendants();
        let MenuItem::Submenu { items, .. } = &self.items[idx] else {
            return;
        };
        if items.is_empty() {
            return;
        }
        let mut wr = RECT::default();
        unsafe { GetWindowRect(self.hwnd, &mut wr) };
        let (row_top, _) = self.row_tops[idx];
        let sub_items = items.clone();
        let initial_hover = if focus_child {
            step_selectable_index(&sub_items, None, 1)
        } else {
            None
        };
        let sub_hwnd = create_menu_window(
            self.hwnd,
            POINT {
                x: wr.right - self.dip(2),
                y: wr.top + row_top - self.dip(PAD_V_DIP),
            },
            Some(wr.left + self.dip(2)),
            MenuStyle {
                dpi: self.dpi,
                dark: self.dark,
                palette: self.palette,
                depth: self.depth + 1,
                initial_hover,
            },
            sub_items,
            Rc::clone(&self.shared),
        );
        if !sub_hwnd.is_null() {
            self.shared.borrow_mut().open_stack.push(sub_hwnd);
            self.open_sub_idx = Some(idx);
            if focus_child {
                unsafe { SetFocus(sub_hwnd) };
            }
        }
    }

    fn activate_index(&mut self, idx: usize) {
        match &self.items[idx] {
            MenuItem::Action { id, .. } => {
                let mut sh = self.shared.borrow_mut();
                sh.chosen = *id;
                sh.done = true;
            }
            MenuItem::Submenu { .. } => {
                self.open_submenu_for(idx, true);
            }
            MenuItem::Separator => {}
        }
    }
}

/// Computes `(width_dip, height_dip, row_ranges_dip)` for a Fluent 2 menu.
pub(crate) fn compute_menu_metrics(items: &[MenuItem]) -> (i32, i32, Vec<(i32, i32)>) {
    let mut max_chars = 14usize;
    let mut y = PAD_V_DIP;
    let mut ranges = Vec::with_capacity(items.len());
    for item in items {
        match item {
            MenuItem::Separator => {
                ranges.push((y, y + SEP_H_DIP));
                y += SEP_H_DIP;
            }
            MenuItem::Action {
                label, shortcut, ..
            } => {
                let sc_len = shortcut.as_deref().map_or(0, |s| s.chars().count() + 3);
                max_chars = max_chars.max(label.chars().count() + sc_len);
                ranges.push((y, y + ROW_H_DIP));
                y += ROW_H_DIP;
            }
            MenuItem::Submenu { label, .. } => {
                max_chars = max_chars.max(label.chars().count() + 4);
                ranges.push((y, y + ROW_H_DIP));
                y += ROW_H_DIP;
            }
        }
    }
    let width_dip = (58 + max_chars as i32 * 7).clamp(MIN_WIDTH_DIP, MAX_WIDTH_DIP);
    (width_dip, y + PAD_V_DIP, ranges)
}

/// Moves selection to the next/previous selectable item (skipping separators).
pub(crate) fn step_selectable_index(
    items: &[MenuItem],
    current: Option<usize>,
    delta: i32,
) -> Option<usize> {
    if items.is_empty() || !items.iter().any(MenuItem::is_selectable) {
        return None;
    }
    let len = items.len() as i32;
    let mut idx = match current {
        Some(c) => (c as i32 + delta).rem_euclid(len),
        None => {
            if delta >= 0 {
                0
            } else {
                len - 1
            }
        }
    };
    for _ in 0..items.len() {
        if items[idx as usize].is_selectable() {
            return Some(idx as usize);
        }
        idx = (idx + if delta >= 0 { 1 } else { -1 }).rem_euclid(len);
    }
    None
}

fn ensure_menu_class() -> bool {
    static REGISTERED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *REGISTERED.get_or_init(|| unsafe {
        let hinst = GetModuleHandleW(null());
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(fluent_menu_wnd_proc),
            hInstance: hinst,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            lpszClassName: w!("ClipvazFluentMenu"),
            ..std::mem::zeroed()
        };
        RegisterClassW(&wc) != 0
    })
}

fn create_menu_window(
    owner: HWND,
    anchor: POINT,
    flip_left_x: Option<i32>,
    style: MenuStyle,
    items: Vec<MenuItem>,
    shared: Rc<RefCell<SharedResult>>,
) -> HWND {
    if !ensure_menu_class() || items.is_empty() {
        return null_mut();
    }
    let anchor_x = anchor.x;
    let anchor_y = anchor.y;
    let scale = |v: i32| (v * style.dpi + 48) / 96;
    let (w_dip, h_dip, ranges_dip) = compute_menu_metrics(&items);
    let w = scale(w_dip);
    let h = scale(h_dip);
    let row_tops: Vec<(i32, i32)> = ranges_dip
        .into_iter()
        .map(|(t, b)| (scale(t), scale(b)))
        .collect();

    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let work = unsafe {
        let mon = MonitorFromPoint(
            POINT {
                x: anchor_x,
                y: anchor_y,
            },
            MONITOR_DEFAULTTONEAREST,
        );
        if !mon.is_null() && GetMonitorInfoW(mon, &mut mi) != 0 {
            mi.rcWork
        } else {
            RECT {
                left: 0,
                top: 0,
                right: anchor_x + w + 32,
                bottom: anchor_y + h + 32,
            }
        }
    };

    let x = if anchor_x + w <= work.right {
        anchor_x.max(work.left)
    } else if let Some(flx) = flip_left_x {
        (flx - w).max(work.left)
    } else {
        (work.right - w).max(work.left)
    };
    let y = if anchor_y + h <= work.bottom {
        anchor_y.max(work.top)
    } else {
        (anchor_y - h).clamp(work.top, (work.bottom - h).max(work.top))
    };

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            w!("ClipvazFluentMenu"),
            w!(""),
            WS_POPUP,
            x,
            y,
            w,
            h,
            owner,
            null_mut(),
            GetModuleHandleW(null()),
            null(),
        )
    };
    if hwnd.is_null() {
        return null_mut();
    }

    let acrylic_active = apply_window_chrome(hwnd, style.dark);
    let panel = Box::new(RefCell::new(MenuPanel {
        hwnd,
        depth: style.depth,
        items,
        row_tops,
        hover_idx: style.initial_hover,
        open_sub_idx: None,
        dpi: style.dpi,
        dark: style.dark,
        acrylic_active,
        palette: style.palette,
        fonts: Fonts::new(scale),
        tracking_mouse: false,
        shared,
    }));
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(panel) as isize);
        set_dwm_cloak(hwnd, true);
        SetWindowPos(hwnd, null_mut(), x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        ShowWindow(hwnd, SW_SHOWNA);
        UpdateWindow(hwnd);
        let _ = DwmFlush();
        set_dwm_cloak(hwnd, false);
    }
    hwnd
}

/// Displays a modal Fluent 2 flyout menu at `(screen_x, screen_y)` and returns
/// the selected action ID, or `0` if dismissed.
pub fn show_fluent_menu(
    owner: HWND,
    screen_x: i32,
    screen_y: i32,
    dpi: i32,
    dark: bool,
    palette: Palette,
    items: Vec<MenuItem>,
) -> usize {
    if items.is_empty() {
        return 0;
    }
    let shared = Rc::new(RefCell::new(SharedResult {
        chosen: 0,
        done: false,
        open_stack: Vec::new(),
    }));
    let root = create_menu_window(
        owner,
        POINT {
            x: screen_x,
            y: screen_y,
        },
        None,
        MenuStyle {
            dpi,
            dark,
            palette,
            depth: 0,
            initial_hover: None,
        },
        items,
        Rc::clone(&shared),
    );
    if root.is_null() {
        return 0;
    }
    shared.borrow_mut().open_stack.push(root);
    unsafe {
        SetForegroundWindow(root);
        SetFocus(root);
    }

    let mut msg = MSG::default();
    loop {
        if shared.borrow().done {
            break;
        }
        let ret = unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) };
        if ret <= 0 {
            break;
        }
        // Dismiss immediately on any mouse click outside ALL open menu levels.
        if matches!(msg.message, WM_LBUTTONDOWN | WM_RBUTTONUP) {
            let mut pt = POINT::default();
            unsafe { GetCursorPos(&mut pt) };
            let in_any = shared
                .borrow()
                .open_stack
                .iter()
                .any(|&h| point_in_hwnd(h, pt));
            if !in_any {
                shared.borrow_mut().done = true;
                break;
            }
        }
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        // Drain quit/done promptly without blocking.
        if shared.borrow().done {
            break;
        }
    }

    let (chosen, stack) = {
        let mut sh = shared.borrow_mut();
        let c = sh.chosen;
        let s = std::mem::take(&mut sh.open_stack);
        (c, s)
    };
    unsafe {
        for h in stack.into_iter().rev() {
            if !h.is_null() {
                DestroyWindow(h);
            }
        }
        // Drain stray menu paint/mouse messages before returning to parent loop.
        let mut drain = MSG::default();
        while PeekMessageW(&mut drain, root, 0, 0, PM_NOREMOVE) != 0 {
            if GetMessageW(&mut drain, root, 0, 0) <= 0 {
                break;
            }
        }
    }
    chosen
}

fn point_in_hwnd(hwnd: HWND, pt: POINT) -> bool {
    if hwnd.is_null() {
        return false;
    }
    let mut rc = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rc) } == 0 {
        return false;
    }
    pt.x >= rc.left && pt.x <= rc.right && pt.y >= rc.top && pt.y <= rc.bottom
}

fn paint_menu(panel: &MenuPanel) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = unsafe { BeginPaint(panel.hwnd, &mut ps) };
    let mut rc = RECT::default();
    unsafe { GetClientRect(panel.hwnd, &mut rc) };
    let w = rc.right - rc.left;
    let h = rc.bottom - rc.top;
    let p = panel.palette;
    let glass = panel.acrylic_active;

    let Some(mut canvas) = Canvas::new(hdc, w, h, p.bg, panel.dark, glass) else {
        unsafe { EndPaint(panel.hwnd, &ps) };
        return;
    };

    let pad_h = panel.dip(PAD_H_DIP);
    for (idx, item) in panel.items.iter().enumerate() {
        let (top, bot) = panel.row_tops[idx];
        match item {
            MenuItem::Separator => {
                let cy = (top + bot) / 2;
                canvas.fill_rect_alpha(
                    RECT {
                        left: pad_h + panel.dip(6),
                        top: cy,
                        right: w - pad_h - panel.dip(6),
                        bottom: cy + 1,
                    },
                    p.hairline,
                    if glass { 210 } else { 240 },
                );
            }
            MenuItem::Action {
                label,
                shortcut,
                icon,
                checked,
                destructive,
                ..
            } => {
                let hovered = panel.hover_idx == Some(idx);
                let row_rc = RECT {
                    left: pad_h,
                    top: top + 1,
                    right: w - pad_h,
                    bottom: bot - 1,
                };
                if hovered {
                    if *destructive {
                        canvas.rounded_bordered_alpha(
                            row_rc,
                            panel.dip(5),
                            0xef4444,
                            36,
                            0xef4444,
                            120,
                        );
                    } else {
                        canvas.rounded_bordered_alpha(
                            row_rc,
                            panel.dip(5),
                            p.row_selected,
                            if glass { 205 } else { 245 },
                            p.row_selected_border,
                            200,
                        );
                    }
                }
                let text_col = if *destructive {
                    if hovered { 0xf87171 } else { 0xe56b6f }
                } else if hovered {
                    p.fg
                } else {
                    p.secondary
                };
                let icon_col = if *destructive {
                    text_col
                } else if *checked {
                    p.accent
                } else if hovered {
                    p.fg
                } else {
                    p.muted
                };
                let glyph = if *checked { Some("\u{E73E}") } else { *icon };
                if let Some(g) = glyph {
                    canvas.text_centered(
                        panel.fonts.icon,
                        icon_col,
                        RECT {
                            left: row_rc.left + panel.dip(6),
                            top: row_rc.top,
                            right: row_rc.left + panel.dip(24),
                            bottom: row_rc.bottom,
                        },
                        g,
                    );
                }
                let sc_reserve = if shortcut.is_some() {
                    panel.dip(62)
                } else {
                    panel.dip(10)
                };
                canvas.text(
                    panel.fonts.body,
                    text_col,
                    RECT {
                        left: row_rc.left + panel.dip(28),
                        top: row_rc.top,
                        right: (row_rc.right - sc_reserve).max(row_rc.left + panel.dip(60)),
                        bottom: row_rc.bottom,
                    },
                    label,
                );
                if let Some(sc) = shortcut {
                    canvas.text_right(
                        panel.fonts.micro,
                        p.muted,
                        RECT {
                            left: row_rc.right - panel.dip(66),
                            top: row_rc.top,
                            right: row_rc.right - panel.dip(8),
                            bottom: row_rc.bottom,
                        },
                        sc,
                    );
                }
            }
            MenuItem::Submenu { label, icon, .. } => {
                let hovered = panel.hover_idx == Some(idx) || panel.open_sub_idx == Some(idx);
                let row_rc = RECT {
                    left: pad_h,
                    top: top + 1,
                    right: w - pad_h,
                    bottom: bot - 1,
                };
                if hovered {
                    canvas.rounded_bordered_alpha(
                        row_rc,
                        panel.dip(5),
                        p.row_selected,
                        if glass { 205 } else { 245 },
                        p.row_selected_border,
                        200,
                    );
                }
                if let Some(g) = icon {
                    canvas.text_centered(
                        panel.fonts.icon,
                        if hovered { p.fg } else { p.muted },
                        RECT {
                            left: row_rc.left + panel.dip(6),
                            top: row_rc.top,
                            right: row_rc.left + panel.dip(24),
                            bottom: row_rc.bottom,
                        },
                        g,
                    );
                }
                canvas.text(
                    panel.fonts.body,
                    if hovered { p.fg } else { p.secondary },
                    RECT {
                        left: row_rc.left + panel.dip(28),
                        top: row_rc.top,
                        right: row_rc.right - panel.dip(24),
                        bottom: row_rc.bottom,
                    },
                    label,
                );
                canvas.text_centered(
                    panel.fonts.icon,
                    p.muted,
                    RECT {
                        left: row_rc.right - panel.dip(20),
                        top: row_rc.top,
                        right: row_rc.right - panel.dip(6),
                        bottom: row_rc.bottom,
                    },
                    "\u{E76C}",
                );
            }
        }
    }

    // Crisp 1px outer frame matching the main Fluent 2 popup.
    let border_alpha = if glass { 215 } else { 255 };
    canvas.fill_rect_alpha(
        RECT {
            left: 0,
            top: 0,
            right: w,
            bottom: 1,
        },
        p.outer_border,
        border_alpha,
    );
    canvas.fill_rect_alpha(
        RECT {
            left: 0,
            top: h - 1,
            right: w,
            bottom: h,
        },
        p.outer_border,
        border_alpha,
    );
    canvas.fill_rect_alpha(
        RECT {
            left: 0,
            top: 0,
            right: 1,
            bottom: h,
        },
        p.outer_border,
        border_alpha,
    );
    canvas.fill_rect_alpha(
        RECT {
            left: w - 1,
            top: 0,
            right: w,
            bottom: h,
        },
        p.outer_border,
        border_alpha,
    );

    canvas.blit(hdc);
    unsafe { EndPaint(panel.hwnd, &ps) };
}

unsafe extern "system" fn fluent_menu_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCALCSIZE {
        return 0;
    }
    if msg == WM_NCACTIVATE {
        return 1;
    }
    if msg == WM_ERASEBKGND {
        return 1;
    }
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<MenuPanel>;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let cell = unsafe { &*ptr };

    match msg {
        WM_PAINT => {
            if let Ok(panel) = cell.try_borrow() {
                paint_menu(&panel);
            }
            0
        }
        WM_MOUSEMOVE => {
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            if let Ok(mut panel) = cell.try_borrow_mut() {
                if !panel.tracking_mouse {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    unsafe { TrackMouseEvent(&mut tme) };
                    panel.tracking_mouse = true;
                }
                let hit = panel.hit_row(y);
                if panel.hover_idx != hit {
                    panel.hover_idx = hit;
                    if let Some(idx) = hit {
                        if matches!(panel.items[idx], MenuItem::Submenu { .. }) {
                            panel.open_submenu_for(idx, false);
                        } else {
                            panel.close_descendants();
                        }
                    }
                    unsafe { InvalidateRect(hwnd, null(), 0) };
                }
            }
            0
        }
        WM_MOUSELEAVE => {
            if let Ok(mut panel) = cell.try_borrow_mut() {
                panel.tracking_mouse = false;
                if panel.open_sub_idx.is_none() && panel.hover_idx.is_some() {
                    panel.hover_idx = None;
                    unsafe { InvalidateRect(hwnd, null(), 0) };
                }
            }
            0
        }
        WM_LBUTTONUP => {
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            if let Ok(mut panel) = cell.try_borrow_mut()
                && let Some(idx) = panel.hit_row(y)
            {
                panel.activate_index(idx);
            }
            0
        }
        WM_KEYDOWN => {
            let vk = wparam as u16;
            if let Ok(mut panel) = cell.try_borrow_mut() {
                match vk {
                    VK_ESCAPE => {
                        if panel.depth > 0 {
                            panel.close_descendants();
                            let parent = {
                                let mut sh = panel.shared.borrow_mut();
                                sh.open_stack.truncate(panel.depth);
                                sh.open_stack.last().copied().unwrap_or(null_mut())
                            };
                            unsafe {
                                DestroyWindow(hwnd);
                                if !parent.is_null() {
                                    SetFocus(parent);
                                    InvalidateRect(parent, null(), 0);
                                }
                            }
                        } else {
                            panel.shared.borrow_mut().done = true;
                        }
                    }
                    VK_UP => {
                        panel.hover_idx = step_selectable_index(&panel.items, panel.hover_idx, -1);
                        unsafe { InvalidateRect(hwnd, null(), 0) };
                    }
                    VK_DOWN => {
                        panel.hover_idx = step_selectable_index(&panel.items, panel.hover_idx, 1);
                        unsafe { InvalidateRect(hwnd, null(), 0) };
                    }
                    VK_RIGHT => {
                        if let Some(idx) = panel.hover_idx
                            && matches!(panel.items[idx], MenuItem::Submenu { .. })
                        {
                            panel.open_submenu_for(idx, true);
                        }
                    }
                    VK_LEFT if panel.depth > 0 => {
                        panel.close_descendants();
                        let parent = {
                            let mut sh = panel.shared.borrow_mut();
                            sh.open_stack.truncate(panel.depth);
                            sh.open_stack.last().copied().unwrap_or(null_mut())
                        };
                        unsafe {
                            DestroyWindow(hwnd);
                            if !parent.is_null() {
                                SetFocus(parent);
                                InvalidateRect(parent, null(), 0);
                            }
                        }
                    }
                    VK_RETURN | VK_SPACE => {
                        if let Some(idx) = panel.hover_idx {
                            panel.activate_index(idx);
                        }
                    }
                    _ => {}
                }
            }
            0
        }
        WM_ACTIVATE => {
            if (wparam & 0xFFFF) == WA_INACTIVE as usize
                && let Ok(panel) = cell.try_borrow()
            {
                let activated = lparam as HWND;
                let belongs = panel.shared.borrow().open_stack.contains(&activated);
                if !belongs {
                    panel.shared.borrow_mut().done = true;
                    unsafe { PostMessageW(hwnd, 0, 0, 0) };
                }
            }
            0
        }
        // PerMonitorV2 dynamic DPI scaling when a context menu / submenu lands on a different-DPI monitor.
        0x02E0 /* WM_DPICHANGED */ => {
            let new_dpi = ((wparam & 0xFFFF) as i32).max(96);
            if let Ok(mut panel) = cell.try_borrow_mut() {
                let scale = |v: i32| (v * new_dpi + 48) / 96;
                panel.dpi = new_dpi;
                panel.fonts = Fonts::new(scale);
                let (w_dip, h_dip, ranges_dip) = compute_menu_metrics(&panel.items);
                panel.row_tops = ranges_dip
                    .into_iter()
                    .map(|(t, b)| (scale(t), scale(b)))
                    .collect();
                let mut wr = RECT::default();
                let (x, y) = if unsafe { GetWindowRect(hwnd, &mut wr) } != 0 {
                    (wr.left, wr.top)
                } else {
                    (0, 0)
                };
                unsafe {
                    SetWindowPos(
                        hwnd,
                        null_mut(),
                        x,
                        y,
                        scale(w_dip),
                        scale(h_dip),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                    InvalidateRect(hwnd, null(), 0);
                }
            }
            0
        }
        // Dismiss context menu cleanly if monitor layout changes while open.
        0x007E /* WM_DISPLAYCHANGE */ => {
            if let Ok(panel) = cell.try_borrow() {
                panel.shared.borrow_mut().done = true;
                unsafe { PostMessageW(hwnd, 0, 0, 0) };
            }
            0
        }
        windows_sys::Win32::UI::WindowsAndMessaging::WM_NCDESTROY => {
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Box::from_raw(ptr as *mut RefCell<MenuPanel>));
            }
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_metrics_and_keyboard_stepping_skip_separators() {
        let items = vec![
            MenuItem::action(1, "Paste").with_shortcut("Enter"),
            MenuItem::Separator,
            MenuItem::submenu(
                "Transform & Paste",
                None,
                vec![MenuItem::action(2, "UPPER")],
            ),
            MenuItem::Separator,
            MenuItem::action(3, "Delete").destructive(),
        ];
        let (w, h, ranges) = compute_menu_metrics(&items);
        assert!((MIN_WIDTH_DIP..=MAX_WIDTH_DIP).contains(&w));
        assert_eq!(ranges.len(), 5);
        assert_eq!(h, PAD_V_DIP * 2 + ROW_H_DIP * 3 + SEP_H_DIP * 2);

        assert_eq!(step_selectable_index(&items, None, 1), Some(0));
        assert_eq!(step_selectable_index(&items, Some(0), 1), Some(2));
        assert_eq!(step_selectable_index(&items, Some(2), 1), Some(4));
        assert_eq!(step_selectable_index(&items, Some(4), 1), Some(0));
        assert_eq!(step_selectable_index(&items, Some(0), -1), Some(4));

        // Nested level-2 submenus (e.g. Text Tools -> Convert Case -> camelCase) stay well-formed.
        let nested = vec![MenuItem::submenu(
            "Text Tools",
            None,
            vec![MenuItem::submenu(
                "Convert Case",
                None,
                vec![MenuItem::action(89, "camelCase")],
            )],
        )];
        let (nw, nh, nranges) = compute_menu_metrics(&nested);
        assert!((MIN_WIDTH_DIP..=MAX_WIDTH_DIP).contains(&nw));
        assert_eq!(nh, PAD_V_DIP * 2 + ROW_H_DIP);
        assert_eq!(nranges.len(), 1);
        const { assert!(MAX_SUBMENU_DEPTH >= 3) };
    }
}
