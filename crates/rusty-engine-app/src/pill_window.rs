//! Native Win32 Layered Window host for the Floating Pill Widget.
//! Uses `WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE` + `UpdateLayeredWindow`
//! with event-driven wakeup (`MsgWaitForMultipleObjects`), multi-monitor magnetic snapping,
//! `WM_CAPTURECHANGED` drag safety, and full GDI cleanup (~0.5 MB RAM, ~0% CPU/GPU idle).

use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Mutex};

use rusty_engine_core::models::AppConfig;
use rusty_engine_core::peripherals::PeripheralState;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum PillCommand {
    OpenEditor,
    ToggleLock,
    ToggleClickThrough,
    HidePill,
    PositionChanged(i32, i32),
}

pub type PillCallback = Arc<dyn Fn(PillCommand) + Send + Sync>;

#[cfg(windows)]
mod win_pill {
    use super::*;
    use crate::pill_renderer::{PillRenderer, RenderedPill};
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::sync::atomic::Ordering;
    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
        CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC,
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow, ReleaseDC,
        SelectObject,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWL_EXSTYLE,
        GetSystemMetrics, GetWindowLongW, GetWindowRect, HWND_NOTOPMOST, HWND_TOPMOST, IDC_ARROW,
        LoadCursorW, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE,
        PeekMessageW, QS_ALLINPUT, RegisterClassW, SM_CXSCREEN, SM_CYSCREEN, SW_HIDE,
        SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetCursor,
        SetWindowLongW, SetWindowPos, ShowWindow, TranslateMessage, ULW_ALPHA, UnregisterClassW,
        UpdateLayeredWindow, WM_CAPTURECHANGED, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
        WM_RBUTTONUP, WM_SETCURSOR, WM_SETTINGCHANGE, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    };
    use windows::core::PCWSTR;

    struct DragState {
        dragging: bool,
        start_x: i32,
        start_y: i32,
        win_x: i32,
        win_y: i32,
        locked: bool,
        callback: PillCallback,
    }

    static DRAG_STATE: Mutex<Option<DragState>> = Mutex::new(None);

    /// Set when Windows settings change, so `PillTheme::AutoWindows` is redrawn in the new theme.
    static SETTINGS_CHANGED: AtomicBool = AtomicBool::new(false);

    unsafe fn work_area_for_window(hwnd: HWND) -> RECT {
        unsafe {
            let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if !hmon.is_invalid() && GetMonitorInfoW(hmon, &mut mi).as_bool() {
                mi.rcWork
            } else {
                RECT {
                    left: 0,
                    top: 0,
                    right: GetSystemMetrics(SM_CXSCREEN),
                    bottom: GetSystemMetrics(SM_CYSCREEN),
                }
            }
        }
    }

    unsafe extern "system" fn pill_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe {
            match msg {
                WM_LBUTTONDOWN => {
                    // NEVER call SetCapture/ReleaseCapture while holding DRAG_STATE: both synchronously
                    // dispatch WM_CAPTURECHANGED to this very window procedure, which also locks DRAG_STATE
                    // (std::sync::Mutex is not re-entrant -> self-deadlock = frozen pill + busy cursor).
                    let mut start_capture = false;
                    if let Ok(mut guard) = DRAG_STATE.try_lock()
                        && let Some(st) = guard.as_mut()
                        && !st.locked
                    {
                        let mut rc = RECT::default();
                        let _ = GetWindowRect(hwnd, &mut rc);
                        let lx = (lparam.0 & 0xFFFF) as i16 as i32;
                        let ly = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                        st.dragging = true;
                        st.start_x = rc.left + lx;
                        st.start_y = rc.top + ly;
                        st.win_x = rc.left;
                        st.win_y = rc.top;
                        start_capture = true;
                    }
                    if start_capture {
                        SetCapture(hwnd);
                    }
                    LRESULT(0)
                }
                WM_MOUSEMOVE => {
                    let target_pos = if let Ok(guard) = DRAG_STATE.try_lock()
                        && let Some(st) = guard.as_ref()
                        && st.dragging
                    {
                        let mut rc = RECT::default();
                        let _ = GetWindowRect(hwnd, &mut rc);
                        let lx = (lparam.0 & 0xFFFF) as i16 as i32;
                        let ly = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                        let cur_x = rc.left + lx;
                        let cur_y = rc.top + ly;
                        let mut nx = st.win_x + (cur_x - st.start_x);
                        let mut ny = st.win_y + (cur_y - st.start_y);

                        // Multi-monitor magnetic snap to the current monitor's work area edges (within 12 px)
                        let work = work_area_for_window(hwnd);
                        let ww = rc.right - rc.left;
                        let wh = rc.bottom - rc.top;
                        if (nx - work.left).abs() < 12 {
                            nx = work.left + 8;
                        } else if (work.right - (nx + ww)).abs() < 12 {
                            nx = work.right - ww - 8;
                        }
                        if (ny - work.top).abs() < 12 {
                            ny = work.top + 8;
                        } else if (work.bottom - (ny + wh)).abs() < 12 {
                            ny = work.bottom - wh - 8;
                        }
                        Some((nx, ny))
                    } else {
                        None
                    };
                    // Lock released before SetWindowPos; SWP_NOZORDER preserves topmost flag.
                    if let Some((nx, ny)) = target_pos {
                        let _ = SetWindowPos(
                            hwnd,
                            None,
                            nx,
                            ny,
                            0,
                            0,
                            SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
                        );
                    }
                    LRESULT(0)
                }
                WM_LBUTTONUP => {
                    let mut dragged_from: Option<(i32, i32, PillCallback)> = None;
                    if let Ok(mut guard) = DRAG_STATE.try_lock()
                        && let Some(st) = guard.as_mut()
                        && st.dragging
                    {
                        st.dragging = false;
                        dragged_from = Some((st.win_x, st.win_y, Arc::clone(&st.callback)));
                    }
                    // Lock is released here. ReleaseCapture() re-enters this wndproc via WM_CAPTURECHANGED.
                    if let Some((orig_x, orig_y, cb)) = dragged_from {
                        let _ = ReleaseCapture();
                        let mut rc = RECT::default();
                        let _ = GetWindowRect(hwnd, &mut rc);
                        if (rc.left, rc.top) != (orig_x, orig_y) {
                            cb(PillCommand::PositionChanged(rc.left, rc.top));
                        }
                    }
                    LRESULT(0)
                }
                WM_CAPTURECHANGED => {
                    let mut interrupted_from: Option<(i32, i32, PillCallback)> = None;
                    if let Ok(mut guard) = DRAG_STATE.try_lock()
                        && let Some(st) = guard.as_mut()
                        && st.dragging
                    {
                        st.dragging = false;
                        interrupted_from = Some((st.win_x, st.win_y, Arc::clone(&st.callback)));
                    }
                    if let Some((orig_x, orig_y, cb)) = interrupted_from {
                        let mut rc = RECT::default();
                        let _ = GetWindowRect(hwnd, &mut rc);
                        if (rc.left, rc.top) != (orig_x, orig_y) {
                            cb(PillCommand::PositionChanged(rc.left, rc.top));
                        }
                    }
                    LRESULT(0)
                }
                WM_SETCURSOR => {
                    // Always show the normal arrow; never inherit a stale "busy" cursor.
                    if let Ok(cur) = LoadCursorW(None, IDC_ARROW) {
                        SetCursor(cur);
                    }
                    LRESULT(1)
                }
                WM_RBUTTONUP => {
                    let cb = DRAG_STATE
                        .try_lock()
                        .ok()
                        .and_then(|g| g.as_ref().map(|s| Arc::clone(&s.callback)));
                    if let Some(cb) = cb {
                        cb(PillCommand::OpenEditor);
                    }
                    LRESULT(0)
                }
                WM_SETTINGCHANGE => {
                    SETTINGS_CHANGED.store(true, Ordering::Relaxed);
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            }
        }
    }

    fn push_layered_surface(hwnd: HWND, pill: &RenderedPill) {
        let expected_len = (pill.width as usize)
            .checked_mul(pill.height as usize)
            .and_then(|n| n.checked_mul(4));
        if expected_len != Some(pill.bgra_premul.len()) || pill.width == 0 || pill.height == 0 {
            return;
        }

        unsafe {
            let screen_dc = GetDC(None);
            if screen_dc.is_invalid() {
                return;
            }
            let mem_dc = CreateCompatibleDC(screen_dc);
            if mem_dc.is_invalid() {
                ReleaseDC(None, screen_dc);
                return;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: pill.width as i32,
                    biHeight: -(pill.height as i32), // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };

            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            if let Ok(hbmp) = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
                if !bits.is_null() {
                    std::ptr::copy_nonoverlapping(
                        pill.bgra_premul.as_ptr(),
                        bits.cast::<u8>(),
                        pill.bgra_premul.len(),
                    );
                    let old = SelectObject(mem_dc, hbmp);
                    let sz = SIZE {
                        cx: pill.width as i32,
                        cy: pill.height as i32,
                    };
                    let src = POINT { x: 0, y: 0 };
                    let blend = BLENDFUNCTION {
                        BlendOp: AC_SRC_OVER as u8,
                        BlendFlags: 0,
                        SourceConstantAlpha: 255,
                        AlphaFormat: AC_SRC_ALPHA as u8,
                    };
                    let _ = UpdateLayeredWindow(
                        hwnd,
                        screen_dc,
                        None,
                        Some(&sz),
                        mem_dc,
                        Some(&src),
                        COLORREF(0),
                        Some(&blend),
                        ULW_ALPHA,
                    );
                    SelectObject(mem_dc, old);
                }
                let _ = DeleteObject(hbmp);
            }
            let _ = DeleteDC(mem_dc);
            ReleaseDC(None, screen_dc);
        }
    }

    pub fn spawn_pill_thread(
        config: Arc<Mutex<AppConfig>>,
        peripherals: Arc<Mutex<Vec<PeripheralState>>>,
        dirty_rev: Arc<AtomicU64>,
        running: Arc<AtomicBool>,
        callback: PillCallback,
    ) -> std::thread::JoinHandle<()> {
        std::thread::Builder::new()
            .name("rusty-pill-widget".to_string())
            .spawn(move || {
                let class_name: Vec<u16> = OsStr::new("RustyEngineFloatingPillClass")
                    .encode_wide()
                    .chain(std::iter::once(0))
                    .collect();

                unsafe {
                    let hinstance = GetModuleHandleW(None).unwrap_or_default();
                    let wc = WNDCLASSW {
                        lpfnWndProc: Some(pill_wnd_proc),
                        hInstance: hinstance.into(),
                        hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                        lpszClassName: PCWSTR(class_name.as_ptr()),
                        ..Default::default()
                    };
                    RegisterClassW(&wc);

                    let sw = GetSystemMetrics(SM_CXSCREEN);
                    let sh = GetSystemMetrics(SM_CYSCREEN);
                    let default_x = (sw - 260).max(16);
                    let default_y = (sh - 96).max(16);
                    let (init_x, init_y, mut last_cfg_pos) = {
                        let cfg = config.lock().unwrap_or_else(|e| e.into_inner());
                        (
                            cfg.pill_widget.pos_x.unwrap_or(default_x),
                            cfg.pill_widget.pos_y.unwrap_or(default_y),
                            (cfg.pill_widget.pos_x, cfg.pill_widget.pos_y),
                        )
                    };

                    let Ok(hwnd) = CreateWindowExW(
                        WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                        PCWSTR(class_name.as_ptr()),
                        PCWSTR::null(),
                        WS_POPUP,
                        init_x,
                        init_y,
                        220,
                        36,
                        None,
                        None,
                        hinstance,
                        None,
                    ) else {
                        let _ = UnregisterClassW(PCWSTR(class_name.as_ptr()), hinstance);
                        return;
                    };

                    if let Ok(mut guard) = DRAG_STATE.lock() {
                        *guard = Some(DragState {
                            dragging: false,
                            start_x: 0,
                            start_y: 0,
                            win_x: init_x,
                            win_y: init_y,
                            locked: false,
                            callback,
                        });
                    }

                    let renderer = PillRenderer::new();
                    let mut last_rendered_rev = u64::MAX;
                    let mut last_visible = false;
                    let mut dpi_flash_deadline: Option<std::time::Instant> = None;
                    let mut retry_soon = false;

                    while running.load(Ordering::Relaxed) {
                        // Event-driven wait: wakes immediately on Win32 mouse/drag input (native 60-240Hz!),
                        // and checks dirty_rev every 250ms when idle (or 15ms if a snapshot try_lock contended).
                        let wait_ms = if retry_soon { 15 } else { 250 };
                        let _ = MsgWaitForMultipleObjectsEx(
                            None,
                            wait_ms,
                            QS_ALLINPUT,
                            MWMO_INPUTAVAILABLE,
                        );
                        retry_soon = false;

                        let mut msg = MSG::default();
                        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                            let _ = TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        }

                        let flash_expired =
                            dpi_flash_deadline.is_some_and(|dl| std::time::Instant::now() >= dl);
                        let cur_rev = dirty_rev.load(Ordering::Relaxed);
                        let settings_changed = SETTINGS_CHANGED.load(Ordering::Relaxed);
                        if cur_rev == last_rendered_rev && !flash_expired && !settings_changed {
                            continue;
                        }

                        // Never block the message pump on shared state: retry via 15ms MsgWait instead of sleeping.
                        let cfg_snap = match config.try_lock() {
                            Ok(g) => g.clone(),
                            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner().clone(),
                            Err(std::sync::TryLockError::WouldBlock) => {
                                retry_soon = true;
                                continue;
                            }
                        };
                        let periph_snap = match peripherals.try_lock() {
                            Ok(g) => g.clone(),
                            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner().clone(),
                            Err(std::sync::TryLockError::WouldBlock) => {
                                retry_soon = true;
                                continue;
                            }
                        };
                        if flash_expired {
                            dpi_flash_deadline = None;
                        }
                        SETTINGS_CHANGED.store(false, Ordering::Relaxed);

                        if let Ok(mut guard) = DRAG_STATE.lock()
                            && let Some(st) = guard.as_mut()
                        {
                            st.locked = cfg_snap.pill_widget.lock_position;
                        }

                        // Support "Reset Position" (pos_x/pos_y transitioned to None)
                        let cur_cfg_pos = (cfg_snap.pill_widget.pos_x, cfg_snap.pill_widget.pos_y);
                        if cur_cfg_pos != last_cfg_pos {
                            if cur_cfg_pos == (None, None) {
                                let _ = SetWindowPos(
                                    hwnd,
                                    None,
                                    default_x,
                                    default_y,
                                    0,
                                    0,
                                    SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
                                );
                            }
                            last_cfg_pos = cur_cfg_pos;
                        }

                        if !cfg_snap.pill_widget.enabled {
                            if last_visible {
                                let _ = ShowWindow(hwnd, SW_HIDE);
                                last_visible = false;
                            }
                            last_rendered_rev = cur_rev;
                            continue;
                        }

                        // Sync click-through & topmost flags using bitmask so OS-managed ex-style bits never thrash
                        let managed_mask = (WS_EX_TOPMOST | WS_EX_TRANSPARENT).0;
                        let cur_ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
                        let mut desired_managed = 0u32;
                        if cfg_snap.pill_widget.always_on_top {
                            desired_managed |= WS_EX_TOPMOST.0;
                        }
                        if cfg_snap.pill_widget.click_through {
                            desired_managed |= WS_EX_TRANSPARENT.0;
                        }
                        if (cur_ex & managed_mask) != desired_managed {
                            let new_ex = (cur_ex & !managed_mask) | desired_managed;
                            SetWindowLongW(hwnd, GWL_EXSTYLE, new_ex as i32);
                            let z = if cfg_snap.pill_widget.always_on_top {
                                HWND_TOPMOST
                            } else {
                                HWND_NOTOPMOST
                            };
                            let _ = SetWindowPos(
                                hwnd,
                                z,
                                0,
                                0,
                                0,
                                0,
                                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                            );
                        }

                        let dpi = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
                        let rendered = renderer.render(
                            &periph_snap,
                            &cfg_snap.pill_widget,
                            &cfg_snap.peripherals,
                            &cfg_snap.battery_alert,
                            dpi,
                        );
                        if rendered.segments.iter().any(|s| s.is_dpi_highlighted) {
                            dpi_flash_deadline = Some(
                                std::time::Instant::now() + std::time::Duration::from_millis(1600),
                            );
                        }
                        // Nothing to show: an empty capsule would only cover other windows.
                        if rendered.segments.is_empty() {
                            if last_visible {
                                let _ = ShowWindow(hwnd, SW_HIDE);
                                last_visible = false;
                            }
                            last_rendered_rev = cur_rev;
                            continue;
                        }
                        push_layered_surface(hwnd, &rendered);
                        if !last_visible {
                            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                            last_visible = true;
                        }
                        last_rendered_rev = cur_rev;
                    }

                    let _ = DestroyWindow(hwnd);
                    if let Ok(mut guard) = DRAG_STATE.lock() {
                        *guard = None;
                    }
                    let _ = UnregisterClassW(PCWSTR(class_name.as_ptr()), hinstance);
                }
            })
            .expect("spawn pill widget thread")
    }
}

#[cfg(not(windows))]
mod win_pill {
    use super::*;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    pub fn spawn_pill_thread(
        _config: Arc<Mutex<AppConfig>>,
        _peripherals: Arc<Mutex<Vec<PeripheralState>>>,
        _dirty_rev: Arc<AtomicU64>,
        running: Arc<AtomicBool>,
        _callback: PillCallback,
    ) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            while running.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(200));
            }
        })
    }
}

pub use win_pill::spawn_pill_thread;
