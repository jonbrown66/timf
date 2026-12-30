use crate::config::AppConfig;
use crate::ui::overlay::OverlayView;
use gpui::{
    App, AppContext as _, Bounds, Window, WindowBackgroundAppearance, WindowBounds, WindowKind,
    WindowOptions, point, px, size,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWM_WINDOW_CORNER_PREFERENCE, DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_DONOTROUND, DwmSetWindowAttribute,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GWLP_HINSTANCE, GetSystemMetrics, GetWindowLongPtrW, HWND_TOPMOST, ICON_BIG, ICON_SMALL,
    IMAGE_ICON, LR_SHARED, LoadImageW, SM_CXICON, SM_CXSMICON, SM_CYICON, SM_CYSMICON,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SendMessageW, SetWindowPos, WM_SETICON,
};

/// Narrowest meeting panel: below this the chrome switches to icon-only controls.
const PANEL_MIN_WIDTH: f32 = 340.0;
const PANEL_MIN_HEIGHT: f32 = 480.0;
const PANEL_DEFAULT_SIZE: [f32; 2] = [1080.0, 760.0];

pub fn init(cx: &mut App, mut config: AppConfig) {
    let displays = cx.displays();
    let display = config
        .subtitle
        .position
        .and_then(|[x, y]| {
            let saved = point(px(x), px(y));
            displays
                .iter()
                .find(|d| d.bounds().contains(&saved))
                .cloned()
        })
        .or_else(|| cx.primary_display());
    let Some(display) = display else {
        tracing::error!("no display found; nothing to show");
        return;
    };

    let display_bounds = display.bounds();
    let saved_size = config.subtitle.panel_size;
    let [width, height] = saved_size.unwrap_or(PANEL_DEFAULT_SIZE);
    let max_width = (display_bounds.size.width - px(32.0)).max(px(PANEL_MIN_WIDTH));
    let max_height = (display_bounds.size.height - px(64.0)).max(px(PANEL_MIN_HEIGHT));
    let bar_width = px(width.max(PANEL_MIN_WIDTH)).min(max_width);
    let bar_height = px(height.max(PANEL_MIN_HEIGHT)).min(max_height);
    if saved_size.is_none() {
        // Migrate presentation defaults without changing the user's ASR/service settings.
        config.subtitle.position = None;
        config.subtitle.font_size_px = 20.0;
        config.subtitle.original_font_size_px = 15.0;
        config.subtitle.background_alpha = 1.0;
    }
    config.subtitle.panel_size = Some([bar_width.into(), bar_height.into()]);
    let bottom_margin = px(32.0);

    let mut bounds = Bounds::new(
        point(
            display_bounds.origin.x + display_bounds.size.width - bar_width - px(24.0),
            display_bounds.origin.y + display_bounds.size.height - bar_height - bottom_margin,
        ),
        size(bar_width, bar_height),
    );

    if let Some([x, y]) = config.subtitle.position {
        // Keep saved coordinates within the matched display.
        bounds.origin.x = px(x)
            .max(display_bounds.origin.x)
            .min(display_bounds.origin.x + (display_bounds.size.width - bar_width).max(px(0.)));
        bounds.origin.y = px(y)
            .max(display_bounds.origin.y)
            .min(display_bounds.origin.y + (display_bounds.size.height - bar_height).max(px(0.)));
    }

    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some("timf".into()),
                appears_transparent: true,
                ..Default::default()
            }),
            focus: false,
            show: true,
            kind: WindowKind::Normal,
            is_movable: true,
            is_resizable: true,
            window_min_size: Some(size(px(PANEL_MIN_WIDTH), px(PANEL_MIN_HEIGHT))),
            is_minimizable: true,
            display_id: Some(display.id()),
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        },
        move |window, cx| {
            window.defer(cx, |window, _| {
                apply_window_style(window);
                ensure_main_taskbar_style(window);
            });
            let view = cx.new(|cx| OverlayView::new(config, window, cx));
            match crate::shell::start() {
                Ok((handle, commands)) => view.update(cx, |view, cx| {
                    view.install_shell(handle, commands, window, cx);
                }),
                Err(error) => tracing::error!("could not start tray: {error:#}"),
            }
            cx.new(|cx| gpui_component::Root::new(view, window, cx))
        },
    );

    match opened {
        Ok(_) => tracing::info!("subtitle window opened"),
        Err(err) => tracing::error!("failed to open subtitle window: {err:#}"),
    }

    cx.activate(true);
}

pub(crate) fn window_id(window: &Window) -> usize {
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return 0;
    };
    match handle.as_raw() {
        RawWindowHandle::Win32(handle) => handle.hwnd.get() as usize,
        _ => 0,
    }
}

pub(crate) fn set_visible(window: &Window, visible: bool) {
    use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOWNOACTIVATE, ShowWindowAsync};
    let id = window_id(window);
    if id != 0 {
        // SAFETY: `id` is a live HWND owned by this process.
        unsafe {
            let _ = ShowWindowAsync(
                HWND(id as *mut core::ffi::c_void),
                if visible { SW_SHOWNOACTIVATE } else { SW_HIDE },
            );
        }
    }
}

/// Minimize the main window while keeping its button visible on the Windows taskbar.
pub(crate) fn set_minimized(window: &Window, minimized: bool) {
    use windows::Win32::UI::WindowsAndMessaging::{SW_MINIMIZE, SW_RESTORE, ShowWindowAsync};
    let id = window_id(window);
    if id != 0 {
        // SAFETY: `id` is a live HWND owned by this process.
        unsafe {
            let _ = ShowWindowAsync(
                HWND(id as *mut core::ffi::c_void),
                if minimized { SW_MINIMIZE } else { SW_RESTORE },
            );
        }
    }
}

/// Ensure the main panel always advertises a taskbar button and Alt+Tab entry.
pub(crate) fn ensure_main_taskbar_style(window: &Window) {
    use windows::Win32::UI::WindowsAndMessaging::*;
    let id = window_id(window);
    if id == 0 {
        return;
    }
    let hwnd = HWND(id as *mut core::ffi::c_void);
    // SAFETY: `hwnd` is a live top-level window owned by this process.
    unsafe {
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        let next_style = style | WS_SYSMENU.0 | WS_MINIMIZEBOX.0;
        if next_style != style {
            SetWindowLongW(hwnd, GWL_STYLE, next_style as i32);
        }
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        let next_ex = (ex_style | WS_EX_APPWINDOW.0) & !WS_EX_TOOLWINDOW.0;
        if next_ex != ex_style {
            SetWindowLongW(hwnd, GWL_EXSTYLE, next_ex as i32);
        }
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

pub(crate) fn set_visible_id(id: usize, visible: bool) {
    use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_RESTORE, ShowWindowAsync};
    if id != 0 {
        unsafe {
            let _ = ShowWindowAsync(
                HWND(id as *mut core::ffi::c_void),
                if visible { SW_RESTORE } else { SW_HIDE },
            );
        }
    }
}

pub(crate) const LIVE_CONTROLS_INSET: i32 = 8;
pub(crate) const LIVE_CONTROL_WIDTH: i32 = 24;
pub(crate) const LIVE_CONTROL_HEIGHT: i32 = 20;

pub(crate) fn set_live_display_affinity(window: &Window, exclude_from_capture: bool) {
    use windows::Win32::UI::WindowsAndMessaging::{
        SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
    };
    let id = window_id(window);
    if id == 0 {
        return;
    }
    let hwnd = HWND(id as *mut core::ffi::c_void);
    let affinity = if exclude_from_capture {
        WDA_EXCLUDEFROMCAPTURE
    } else {
        WDA_NONE
    };
    // SAFETY: `hwnd` is a valid top-level window owned by this process.
    let _ = unsafe { SetWindowDisplayAffinity(hwnd, affinity) };
}

pub(crate) fn set_live_style(window: &Window, locked: bool) {
    use windows::Win32::UI::WindowsAndMessaging::*;
    let id = window_id(window);
    if id == 0 {
        return;
    }
    let hwnd = HWND(id as *mut core::ffi::c_void);
    unsafe {
        let window_style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        let old_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        let mut style = old_style;
        style |= WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0;
        style &= !(WS_EX_APPWINDOW.0 | WS_EX_TRANSPARENT.0);
        let _ = windows::Win32::UI::Shell::SetWindowSubclass(
            hwnd,
            Some(live_window_proc),
            2,
            usize::from(locked),
        );
        if style == old_style && window_style & WS_THICKFRAME.0 != 0 {
            return;
        }
        SetWindowLongW(hwnd, GWL_STYLE, (window_style | WS_THICKFRAME.0) as i32);
        SetWindowLongW(hwnd, GWL_EXSTYLE, style as i32);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

unsafe extern "system" fn live_window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    subclass_id: usize,
    locked: usize,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::Foundation::LRESULT;
    use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass};
    use windows::Win32::UI::WindowsAndMessaging::*;
    if message == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    if message == WM_NCHITTEST {
        if locked != 0 {
            // Keep top-right controls clickable while locking position and size.
            return LRESULT(HTCLIENT as isize);
        }
        let mut rect = windows::Win32::Foundation::RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok() {
            let x = (lparam.0 as u16 as i16) as i32;
            let y = ((lparam.0 >> 16) as u16 as i16) as i32;
            let edge = scaled_edge_px(hwnd, 8);
            let hit = match (
                x < rect.left + edge,
                x >= rect.right - edge,
                y < rect.top + edge,
                y >= rect.bottom - edge,
            ) {
                (true, _, true, _) => HTTOPLEFT,
                (_, true, true, _) => HTTOPRIGHT,
                (true, _, _, true) => HTBOTTOMLEFT,
                (_, true, _, true) => HTBOTTOMRIGHT,
                (true, _, _, _) => HTLEFT,
                (_, true, _, _) => HTRIGHT,
                (_, _, true, _) => HTTOP,
                (_, _, _, true) => HTBOTTOM,
                _ => 0,
            };
            if hit != 0 {
                return LRESULT(hit as isize);
            }
            // Match the six-dot strip on the left edge of LiveView. Win32
            // starts the move from this hit area, not from the subtitle body.
            let inset = scaled_edge_px(hwnd, LIVE_CONTROLS_INSET);
            let handle_right =
                rect.left + scaled_edge_px(hwnd, LIVE_CONTROLS_INSET + LIVE_CONTROL_WIDTH);
            if on_live_drag_strip(rect.left, rect.top, rect.bottom, inset, handle_right, x, y) {
                return LRESULT(HTCAPTION as isize);
            }
            return LRESULT(HTCLIENT as isize);
        }
    }
    if message == WM_SETCURSOR
        && lparam.0 as u16 == HTCAPTION as u16
        && let Ok(cursor) = unsafe { LoadCursorW(None, IDC_SIZEALL) }
    {
        unsafe { SetCursor(Some(cursor)) };
        return LRESULT(1);
    }
    if message == WM_DISPLAYCHANGE {
        clamp_window_to_nearest_monitor(hwnd);
    }
    // SAFETY: `live_window_proc` is installed on this window with subclass id `subclass_id`.
    unsafe {
        if message == WM_NCDESTROY {
            let _ = RemoveWindowSubclass(hwnd, Some(live_window_proc), subclass_id);
        }
        DefSubclassProc(hwnd, message, wparam, lparam)
    }
}

pub(crate) fn set_pinned(window: &Window, pinned: bool) -> bool {
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return false;
    };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return false;
    };
    let hwnd = HWND(handle.hwnd.get() as *mut core::ffi::c_void);
    let result = unsafe {
        SetWindowPos(
            hwnd,
            Some(if pinned {
                HWND_TOPMOST
            } else {
                windows::Win32::UI::WindowsAndMessaging::HWND_NOTOPMOST
            }),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
    };
    if let Err(error) = result {
        tracing::warn!("set window pin: {error}");
        return false;
    }
    true
}

/// Opens the native color picker on the UI thread, using 0xRRGGBB colors.
/// Call outside GPUI updates so its modal loop can process events without an App borrow.
/// Cancellation (or a dialog error) leaves the caller's color unchanged.
pub(crate) fn choose_subtitle_color(owner_id: usize, current: u32) -> Option<u32> {
    #[repr(C)]
    struct ChooseColor {
        struct_size: u32,
        owner: HWND,
        instance: HINSTANCE,
        rgb_result: u32,
        custom_colors: *mut u32,
        flags: u32,
        custom_data: LPARAM,
        hook: Option<unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> usize>,
        template_name: *const u16,
    }

    #[link(name = "comdlg32")]
    unsafe extern "system" {
        fn ChooseColorW(color: *mut ChooseColor) -> i32;
    }

    if owner_id == 0 {
        return None;
    }
    // COLORREF stores red in the low byte; the app stores blue there.
    let swap_red_blue =
        |rgb: u32| ((rgb & 0xFF0000) >> 16) | (rgb & 0x00FF00) | ((rgb & 0x0000FF) << 16);
    let mut custom_colors = [0x00FFFFFFu32; 16];
    let mut color = ChooseColor {
        struct_size: std::mem::size_of::<ChooseColor>() as u32,
        owner: HWND(owner_id as *mut core::ffi::c_void),
        instance: HINSTANCE::default(),
        rgb_result: swap_red_blue(current),
        custom_colors: custom_colors.as_mut_ptr(),
        flags: 0x00000001 | 0x00000002 | 0x00000100, // CC_RGBINIT | CC_FULLOPEN | CC_ANYCOLOR
        custom_data: LPARAM(0),
        hook: None,
        template_name: core::ptr::null(),
    };

    // The custom color buffer stays valid for this synchronous call.
    if unsafe { ChooseColorW(&mut color) } == 0 {
        return None;
    }
    Some(swap_red_blue(color.rgb_result))
}

pub(crate) fn apply_window_style(window: &mut Window) {
    let handle = match window.window_handle() {
        Ok(handle) => handle,
        Err(err) => {
            tracing::warn!("no window handle for styling: {err}");
            return;
        }
    };

    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        return;
    };
    let hwnd = HWND(win32.hwnd.get() as *mut core::ffi::c_void);

    apply_window_icons(hwnd);

    // GPUI does not expose always-on-top; pin the popup above normal windows.
    let result = unsafe {
        SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
    };
    if let Err(err) = result {
        tracing::warn!("SetWindowPos(HWND_TOPMOST) failed: {err}");
    }

    unsafe {
        // GPUI draws the antialiased corners; avoid a second system outline.
        let corner: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_DONOTROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );

        let border_color: u32 = 0xFFFF_FFFE; // DWMWA_COLOR_NONE
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &border_color as *const _ as *const core::ffi::c_void,
            4,
        );
    }

    // Make the entire popup a client area. GPUI's normal titlebar handling
    // reserves non-client insets even for this undecorated overlay.
    unsafe {
        if !windows::Win32::UI::Shell::SetWindowSubclass(hwnd, Some(overlay_window_proc), 1, 0)
            .as_bool()
        {
            tracing::error!("could not install overlay non-client handler");
            return;
        }
        let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
            Some(hwnd),
            windows::Win32::UI::WindowsAndMessaging::WM_APP + 1,
            windows::Win32::Foundation::WPARAM(0),
            windows::Win32::Foundation::LPARAM(0),
        );
    }
}

fn apply_window_icons(hwnd: HWND) {
    // GPUI registers a class icon, but does not set both per-window icon sizes.
    // Its window instance is the current executable, which embeds app.rc's ID 1.
    let instance = unsafe { GetWindowLongPtrW(hwnd, GWLP_HINSTANCE) };
    if instance == 0 {
        tracing::warn!("no window instance for application icons");
        return;
    }
    let instance = HINSTANCE(instance as *mut core::ffi::c_void);
    for (kind, width, height) in [
        (ICON_BIG, SM_CXICON, SM_CYICON),
        (ICON_SMALL, SM_CXSMICON, SM_CYSMICON),
    ] {
        let icon = unsafe {
            LoadImageW(
                Some(instance),
                windows::core::PCWSTR(std::ptr::without_provenance::<u16>(1)),
                IMAGE_ICON,
                GetSystemMetrics(width),
                GetSystemMetrics(height),
                LR_SHARED,
            )
        };
        match icon {
            Ok(icon) => unsafe {
                // Shared resource icons remain valid and must not be destroyed.
                SendMessageW(
                    hwnd,
                    WM_SETICON,
                    Some(WPARAM(kind as usize)),
                    Some(LPARAM(icon.0 as isize)),
                );
            },
            Err(error) => tracing::warn!("failed to load application icon ({kind}): {error}"),
        }
    }
}

unsafe extern "system" fn overlay_window_proc(
    hwnd: HWND,
    message: u32,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
    subclass_id: usize,
    _reference_data: usize,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::Foundation::LRESULT;
    use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass};
    use windows::Win32::UI::WindowsAndMessaging::{WM_NCCALCSIZE, WM_NCDESTROY};

    if message == windows::Win32::UI::WindowsAndMessaging::WM_APP + 1 {
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE
                    | SWP_NOSIZE
                    | SWP_NOACTIVATE
                    | windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER
                    | windows::Win32::UI::WindowsAndMessaging::SWP_FRAMECHANGED,
            );
        }
        return LRESULT(0);
    }
    if message == windows::Win32::UI::WindowsAndMessaging::WM_NCHITTEST {
        use windows::Win32::UI::WindowsAndMessaging::*;
        unsafe {
            // Only resizable main windows get edge hit areas; settings remain fixed.
            let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
            if style & WS_THICKFRAME.0 != 0 {
                let mut rect = windows::Win32::Foundation::RECT::default();
                if GetWindowRect(hwnd, &mut rect).is_ok() {
                    let x = (lparam.0 as u16 as i16) as i32;
                    let y = ((lparam.0 >> 16) as u16 as i16) as i32;
                    let edge = scaled_edge_px(hwnd, 8);
                    let left = x < rect.left + edge;
                    let right = x >= rect.right - edge;
                    let top = y < rect.top + edge;
                    let bottom = y >= rect.bottom - edge;
                    let hit = match (left, right, top, bottom) {
                        (true, _, true, _) => HTTOPLEFT,
                        (_, true, true, _) => HTTOPRIGHT,
                        (true, _, _, true) => HTBOTTOMLEFT,
                        (_, true, _, true) => HTBOTTOMRIGHT,
                        (true, _, _, _) => HTLEFT,
                        (_, true, _, _) => HTRIGHT,
                        (_, _, true, _) => HTTOP,
                        (_, _, _, true) => HTBOTTOM,
                        _ => 0,
                    };
                    if hit != 0 {
                        return LRESULT(hit as isize);
                    }
                }
            }
        }
    }
    if message == WM_NCCALCSIZE {
        // Leave the proposed window rectangle intact: no system frame insets.
        return LRESULT(0);
    }
    if message == windows::Win32::UI::WindowsAndMessaging::WM_DISPLAYCHANGE {
        clamp_window_to_nearest_monitor(hwnd);
    }
    // SAFETY: `overlay_window_proc` is installed on this window with subclass id `subclass_id`.
    unsafe {
        if message == WM_NCDESTROY {
            let _ = RemoveWindowSubclass(hwnd, Some(overlay_window_proc), subclass_id);
        }
        DefSubclassProc(hwnd, message, wparam, lparam)
    }
}

/// The six-dot handle sits on the left edge; this mirrors its rendered strip.
fn on_live_drag_strip(
    left: i32,
    top: i32,
    bottom: i32,
    inset: i32,
    handle_right: i32,
    x: i32,
    y: i32,
) -> bool {
    (left + inset..handle_right).contains(&x) && (top + inset..bottom - inset).contains(&y)
}

/// Pull a window back onto the nearest visible monitor work area after display changes.
fn clamp_window_to_nearest_monitor(hwnd: HWND) {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, SWP_NOACTIVATE, SWP_NOZORDER};

    #[repr(C)]
    struct MonitorInfo {
        cb_size: u32,
        rc_monitor: RECT,
        rc_work: RECT,
        dw_flags: u32,
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn MonitorFromWindow(hwnd: HWND, dw_flags: u32) -> isize;
        fn GetMonitorInfoW(hmonitor: isize, lpmi: *mut MonitorInfo) -> i32;
    }

    const MONITOR_DEFAULTTONEAREST: u32 = 2;
    let mut rect = RECT::default();
    // SAFETY: `hwnd` is a valid window owned by this thread and `rect` is initialized.
    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
        return;
    }
    // SAFETY: `hwnd` is valid; `MONITOR_DEFAULTTONEAREST` always returns a monitor handle if one exists.
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    if monitor == 0 {
        return;
    }
    let mut info = MonitorInfo {
        cb_size: std::mem::size_of::<MonitorInfo>() as u32,
        rc_monitor: RECT::default(),
        rc_work: RECT::default(),
        dw_flags: 0,
    };
    // SAFETY: `monitor` is non-null and `info.cb_size` matches the struct size.
    if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
        return;
    }
    let work = info.rc_work;
    let (nx, ny, nw, nh) = clamp_rect_to_work(
        rect.left,
        rect.top,
        rect.right - rect.left,
        rect.bottom - rect.top,
        work.left,
        work.top,
        work.right,
        work.bottom,
    );
    if (nx, ny, nw, nh)
        != (
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
        )
    {
        // SAFETY: `hwnd` is valid and `SetWindowPos` only updates bounds without stealing focus.
        let _ = unsafe { SetWindowPos(hwnd, None, nx, ny, nw, nh, SWP_NOZORDER | SWP_NOACTIVATE) };
    }
}

#[allow(clippy::too_many_arguments)]
fn clamp_rect_to_work(
    left: i32,
    top: i32,
    width: i32,
    height: i32,
    work_left: i32,
    work_top: i32,
    work_right: i32,
    work_bottom: i32,
) -> (i32, i32, i32, i32) {
    let work_w = (work_right - work_left).max(1);
    let work_h = (work_bottom - work_top).max(1);
    let clamped_w = width.max(1).min(work_w);
    let clamped_h = height.max(1).min(work_h);
    let max_x = work_right - clamped_w;
    let max_y = work_bottom - clamped_h;
    let clamped_x = left.clamp(work_left, max_x);
    let clamped_y = top.clamp(work_top, max_y);
    (clamped_x, clamped_y, clamped_w, clamped_h)
}

fn scaled_edge_px(hwnd: HWND, logical_px: i32) -> i32 {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetDpiForWindow(hwnd: HWND) -> u32;
    }
    // SAFETY: `hwnd` is a valid window passed by Win32 into the subclass procedure.
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 {
        logical_px
    } else {
        ((logical_px as f32) * (dpi as f32 / 96.0)).round().max(4.0) as i32
    }
}

#[cfg(test)]
mod live_geometry_tests {
    use super::{clamp_rect_to_work, on_live_drag_strip};

    #[test]
    fn clamps_window_back_onto_primary_work_area() {
        assert_eq!(
            clamp_rect_to_work(2400, 100, 800, 600, 0, 0, 1920, 1040),
            (1120, 100, 800, 600)
        );
        assert_eq!(
            clamp_rect_to_work(-500, 900, 1000, 500, 0, 0, 1920, 1040),
            (0, 540, 1000, 500)
        );
        assert_eq!(
            clamp_rect_to_work(100, 100, 2500, 1500, 0, 0, 1920, 1040),
            (0, 0, 1920, 1040)
        );
    }

    #[test]
    fn drag_strip_is_on_the_left_edge_only() {
        let (left, top, bottom) = (100, 200, 300);
        let (inset, handle_right) = (8, 100 + 8 + 24);
        assert!(on_live_drag_strip(
            left,
            top,
            bottom,
            inset,
            handle_right,
            110,
            250
        ));
        // The right edge keeps its resize/buttons hit area.
        assert!(!on_live_drag_strip(
            left,
            top,
            bottom,
            inset,
            handle_right,
            500,
            250
        ));
        // Borders are left for resizing.
        assert!(!on_live_drag_strip(
            left,
            top,
            bottom,
            inset,
            handle_right,
            104,
            250
        ));
        assert!(!on_live_drag_strip(
            left,
            top,
            bottom,
            inset,
            handle_right,
            110,
            202
        ));
    }
}
