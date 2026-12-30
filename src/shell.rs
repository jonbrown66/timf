use std::cell::Cell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use anyhow::{Context, Result, anyhow};
use async_channel::{Receiver, Sender};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

const TRAY_MESSAGE: u32 = WM_APP + 1;
const EXIT_MESSAGE: u32 = WM_APP + 2;
const SHOW_MESSAGE: u32 = WM_APP + 3;
const CAPTURE_ID: usize = 1;
const LIVE_ID: usize = 2;
const PANEL_ID: usize = 3;
const LOCK_ID: usize = 4;
const QUIT_ID: usize = 5;
const PAUSE_ID: usize = 6;

// WNDCLASSW's generated binding requires GDI. These ABI declarations let the
// shell use the existing Windows features without adding a Cargo dependency.
#[repr(C)]
struct WindowClass {
    style: u32,
    procedure: Option<unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT>,
    class_extra: i32,
    window_extra: i32,
    instance: HINSTANCE,
    icon: HICON,
    cursor: HCURSOR,
    background: *mut c_void,
    menu_name: PCWSTR,
    class_name: PCWSTR,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn RegisterClassW(class: *const WindowClass) -> u16;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetModuleHandleW(name: PCWSTR) -> HINSTANCE;
}

const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
const AUTOSTART_VALUE: &str = "timf";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Check whether `timf` is registered to start automatically with Windows.
pub fn autostart_enabled() -> bool {
    use std::os::windows::process::CommandExt as _;
    std::process::Command::new("reg.exe")
        .args(["query", RUN_KEY, "/v", AUTOSTART_VALUE])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .is_ok_and(|out| out.status.success())
}

/// Enable or disable autostart via the current user's Run registry key.
pub fn set_autostart_enabled(enabled: bool) -> Result<()> {
    use std::os::windows::process::CommandExt as _;
    let mut cmd = std::process::Command::new("reg.exe");
    cmd.creation_flags(CREATE_NO_WINDOW);
    if enabled {
        let exe = std::env::current_exe().context("无法获取当前可执行文件路径")?;
        let quoted = format!("\"{}\"", exe.display());
        cmd.args([
            "add",
            RUN_KEY,
            "/v",
            AUTOSTART_VALUE,
            "/t",
            "REG_SZ",
            "/d",
            &quoted,
            "/f",
        ]);
    } else {
        cmd.args(["delete", RUN_KEY, "/v", AUTOSTART_VALUE, "/f"]);
    }
    let output = cmd.output().context("调用 reg.exe 失败")?;
    if output.status.success() || (!enabled && !autostart_enabled()) {
        return Ok(());
    }
    Err(anyhow!(
        "设置开机自启失败：{}",
        String::from_utf8_lossy(&output.stderr).trim()
    ))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellCommand {
    ToggleCapture,
    TogglePause,
    ToggleLive,
    ShowPanel,
    ToggleLock,
    Quit,
}

/// Keep this handle alive while shell commands are consumed. Dropping it asks
/// the shell thread to clean up; it never joins or waits on the UI thread.
pub struct ShellHandle {
    // Serialize posting with teardown so an HWND cannot be destroyed/reused
    // between checking its lifetime and sending the exit message.
    window: Arc<Mutex<Option<usize>>>,
}

impl Drop for ShellHandle {
    fn drop(&mut self) {
        let window = self.window.lock().unwrap_or_else(|err| err.into_inner());
        if let Some(raw) = *window {
            let hwnd = HWND(raw as *mut c_void);
            if let Err(err) =
                unsafe { PostMessageW(Some(hwnd), EXIT_MESSAGE, WPARAM(0), LPARAM(0)) }
            {
                tracing::warn!("failed to stop shell thread: {err}");
            }
        }
    }
}

/// Starts an independent Win32 message thread for the tray icon and menu.
/// Native initialization errors reach the caller before returning. Commands
/// are delivered without blocking the thread.
pub fn start() -> Result<(ShellHandle, Receiver<ShellCommand>)> {
    let (commands, receiver) = async_channel::unbounded();
    let (ready, initialized) = mpsc::sync_channel(1);
    let window = Arc::new(Mutex::new(None));
    let thread_window = Arc::clone(&window);
    std::thread::Builder::new()
        .name("timf-shell".into())
        .spawn(move || {
            let mut native = match NativeShell::new(commands, thread_window) {
                Ok(native) => native,
                Err(err) => {
                    let _ = ready.send(Err(err));
                    return;
                }
            };
            *native.window.lock().unwrap_or_else(|err| err.into_inner()) =
                Some(native.hwnd.0 as usize);
            if ready.send(Ok(())).is_err() {
                return;
            }
            native.run();
        })
        .context("spawn shell message thread")?;
    initialized
        .recv()
        .context("shell thread exited during initialization")??;
    Ok((ShellHandle { window }, receiver))
}

struct WindowState {
    commands: Sender<ShellCommand>,
    tray: NOTIFYICONDATAW,
    taskbar_created: u32,
    menu_open: Cell<bool>,
    closing: Cell<bool>,
}

impl WindowState {
    fn send(&self, id: usize) {
        let command = match id {
            CAPTURE_ID => ShellCommand::ToggleCapture,
            PAUSE_ID => ShellCommand::TogglePause,
            LIVE_ID => ShellCommand::ToggleLive,
            PANEL_ID => ShellCommand::ShowPanel,
            LOCK_ID => ShellCommand::ToggleLock,
            QUIT_ID => ShellCommand::Quit,
            _ => return,
        };
        if self.commands.try_send(command).is_err() {
            // The unbounded channel can only fail when its receiver is gone.
            unsafe { PostQuitMessage(0) };
        }
    }

    fn add_tray(&self) -> Result<()> {
        if !unsafe { Shell_NotifyIconW(NIM_ADD, &self.tray) }.as_bool() {
            // Shell_NotifyIconW does not promise a meaningful GetLastError.
            return Err(anyhow!("Shell_NotifyIconW(NIM_ADD) failed"));
        }
        Ok(())
    }

    fn show_menu(&self, hwnd: HWND) -> Result<()> {
        let menu = PopupMenu(unsafe { CreatePopupMenu() }?);
        for (id, label) in [
            (CAPTURE_ID, "开始 / 停止采集"),
            (PAUSE_ID, "暂停 / 继续采集"),
            (LIVE_ID, "开启 / 关闭实时字幕"),
            (PANEL_ID, "返回主页面"),
            (LOCK_ID, "锁定 / 解锁字幕"),
            (QUIT_ID, "退出"),
        ] {
            let label = wide(label);
            unsafe { AppendMenuW(menu.0, MF_STRING, id, PCWSTR(label.as_ptr())) }?;
        }
        let mut position = POINT::default();
        unsafe { GetCursorPos(&mut position) }?;
        // Required for a tray popup to dismiss when the user clicks elsewhere.
        let _ = unsafe { SetForegroundWindow(hwnd) };
        self.menu_open.set(true);
        let selected = unsafe {
            TrackPopupMenu(
                menu.0,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
                position.x,
                position.y,
                None,
                hwnd,
                None,
            )
        };
        self.menu_open.set(false);
        // TrackPopupMenu returns zero on ordinary cancellation.
        if !self.closing.get() {
            self.send(selected.0 as usize);
        }
        if let Err(err) = unsafe { PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0)) } {
            tracing::warn!("failed to finish tray menu: {err}");
        }
        Ok(())
    }
}

struct PopupMenu(HMENU);

impl Drop for PopupMenu {
    fn drop(&mut self) {
        if let Err(err) = unsafe { DestroyMenu(self.0) } {
            tracing::warn!("failed to destroy tray menu: {err}");
        }
    }
}

struct NativeShell {
    hwnd: HWND,
    instance: HINSTANCE,
    class_name: Vec<u16>,
    class_registered: bool,
    state: Box<WindowState>,
    tray_added: bool,
    window: Arc<Mutex<Option<usize>>>,
}

impl NativeShell {
    fn new(commands: Sender<ShellCommand>, window: Arc<Mutex<Option<usize>>>) -> Result<Self> {
        static NEXT_CLASS: AtomicUsize = AtomicUsize::new(1);
        let instance = unsafe { GetModuleHandleW(PCWSTR::null()) };
        if instance.0.is_null() {
            return Err(windows::core::Error::from_thread()).context("get shell module handle");
        }
        let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        if taskbar_created == 0 {
            return Err(windows::core::Error::from_thread()).context("register TaskbarCreated");
        }
        let icon = unsafe {
            LoadIconW(
                Some(instance),
                PCWSTR(std::ptr::without_provenance::<u16>(1)),
            )
        }
        .context("load shell icon resource 1")?;
        let mut native = Self {
            hwnd: HWND::default(),
            instance,
            class_name: wide(&format!(
                "TimfShell-{}-{}",
                std::process::id(),
                NEXT_CLASS.fetch_add(1, Ordering::Relaxed)
            )),
            class_registered: false,
            state: Box::new(WindowState {
                commands,
                tray: NOTIFYICONDATAW {
                    cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                    uID: 1,
                    uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
                    uCallbackMessage: TRAY_MESSAGE,
                    hIcon: icon,
                    ..Default::default()
                },
                taskbar_created,
                menu_open: Cell::new(false),
                closing: Cell::new(false),
            }),
            tray_added: false,
            window,
        };
        let class = WindowClass {
            style: 0,
            procedure: Some(window_proc),
            class_extra: 0,
            window_extra: 0,
            instance,
            icon,
            cursor: HCURSOR::default(),
            background: std::ptr::null_mut(),
            menu_name: PCWSTR::null(),
            class_name: PCWSTR(native.class_name.as_ptr()),
        };
        if unsafe { RegisterClassW(&class) } == 0 {
            return Err(windows::core::Error::from_thread()).context("register shell window class");
        }
        native.class_registered = true;
        // Hidden top-level windows receive Explorer's TaskbarCreated broadcast;
        // message-only windows do not. WS_VISIBLE is deliberately absent.
        native.hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                PCWSTR(native.class_name.as_ptr()),
                w!("Timf Shell"),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance),
                None,
            )
        }
        .context("create hidden shell window")?;
        unsafe {
            SetWindowLongPtrW(
                native.hwnd,
                GWLP_USERDATA,
                (&*native.state as *const WindowState) as isize,
            );
        }
        native.state.tray.hWnd = native.hwnd;
        let tooltip = wide("TIMF 实时字幕");
        native.state.tray.szTip[..tooltip.len()].copy_from_slice(&tooltip);
        native.state.add_tray()?;
        native.tray_added = true;
        Ok(native)
    }

    fn run(&mut self) {
        let mut message = MSG::default();
        loop {
            let status = unsafe { GetMessageW(&mut message, None, 0, 0) }.0;
            if status == -1 {
                let err = windows::core::Error::from_thread();
                tracing::warn!("shell message loop failed: {err}");
                break;
            }
            if status == 0 {
                break;
            }
            unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
}

impl Drop for NativeShell {
    fn drop(&mut self) {
        *self.window.lock().unwrap_or_else(|err| err.into_inner()) = None;
        if self.tray_added && !unsafe { Shell_NotifyIconW(NIM_DELETE, &self.state.tray) }.as_bool()
        {
            tracing::warn!("failed to remove shell tray icon");
        }
        if !self.hwnd.0.is_null() {
            unsafe { SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0) };
            if let Err(err) = unsafe { DestroyWindow(self.hwnd) } {
                tracing::warn!("failed to destroy shell window: {err}");
            }
        }
        if self.class_registered
            && let Err(err) =
                unsafe { UnregisterClassW(PCWSTR(self.class_name.as_ptr()), Some(self.instance)) }
        {
            tracing::warn!("failed to unregister shell window class: {err}");
        }
        // LoadIconW returns a shared resource icon; it must not be destroyed.
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let state = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const WindowState;
    if !state.is_null() {
        // The boxed state lives until after DestroyWindow. Only immutable
        // references cross nested menu dispatch; mutable flags use Cell.
        let state = unsafe { &*state };
        if message == state.taskbar_created {
            if let Err(err) = state.add_tray() {
                tracing::warn!("failed to restore tray after Explorer restart: {err:#}");
            }
            return LRESULT(0);
        }
        match message {
            EXIT_MESSAGE | WM_CLOSE => {
                state.closing.set(true);
                if state.menu_open.get()
                    && let Err(err) = unsafe { EndMenu() }
                {
                    tracing::warn!("failed to close tray menu: {err}");
                }
                unsafe { PostQuitMessage(0) };
                return LRESULT(0);
            }
            SHOW_MESSAGE => {
                state.send(PANEL_ID);
                return LRESULT(0);
            }
            TRAY_MESSAGE if wparam.0 == 1 => {
                match lparam.0 as u32 {
                    WM_LBUTTONDBLCLK => state.send(PANEL_ID),
                    WM_RBUTTONUP | WM_CONTEXTMENU if !state.menu_open.get() => {
                        if let Err(err) = state.show_menu(hwnd) {
                            tracing::warn!("failed to show tray menu: {err:#}");
                        }
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
            _ => {}
        }
    }
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

/// Ask an already-running instance's hidden shell window to show the main panel.
pub fn notify_existing_instance() {
    if let Ok(hwnd) = unsafe { FindWindowW(PCWSTR::null(), w!("Timf Shell")) }
        && !hwnd.0.is_null()
    {
        let _ = unsafe { PostMessageW(Some(hwnd), SHOW_MESSAGE, WPARAM(0), LPARAM(0)) };
    }
}
