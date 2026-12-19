use crate::tr;
use std::{
    iter::once,
    mem::size_of,
    os::windows::ffi::OsStrExt,
    path::Path,
    sync::{mpsc, OnceLock},
    time::Duration,
};
use tauri::WebviewWindow;
use windows_sys::Win32::{
    Foundation::{HWND, RECT},
    Graphics::{
        Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS},
        Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST},
    },
    Storage::FileSystem::{MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH},
    UI::{
        Accessibility::{SetWinEventHook, HWINEVENTHOOK},
        Shell::{SHQueryUserNotificationState, ShellExecuteW, QUNS_RUNNING_D3D_FULL_SCREEN},
        WindowsAndMessaging::{
            DispatchMessageW, GetClassNameW, GetForegroundWindow, GetMessageW, GetShellWindow,
            GetWindowInfo, GetWindowRect, GetWindowThreadProcessId, IsZoomed, TranslateMessage,
            CHILDID_SELF, EVENT_OBJECT_LOCATIONCHANGE, EVENT_SYSTEM_FOREGROUND, MSG, OBJID_WINDOW,
            SW_SHOWNORMAL, WINDOWINFO, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WS_CAPTION,
        },
    },
};

/// Class names of the shell's desktop windows. They cover a monitor without
/// being maximised, so they would otherwise read as fullscreen.
const SHELL_DESKTOP_CLASSES: [&str; 2] = ["Progman", "WorkerW"];

// A single pending wakeup is enough: the worker reads the current state, not the
// geometry from an event that might already be obsolete.
static SENDER: OnceLock<mpsc::SyncSender<()>> = OnceLock::new();
const RECHECK_INTERVAL: Duration = Duration::from_secs(1);
const SETTLE_INTERVAL: Duration = Duration::from_millis(250);

pub fn replace_file(source: &Path, destination: &Path) -> std::io::Result<()> {
    let source: Vec<u16> = source.as_os_str().encode_wide().chain(once(0)).collect();
    let destination: Vec<u16> = destination
        .as_os_str()
        .encode_wide()
        .chain(once(0))
        .collect();
    let result = unsafe {
        MoveFileExW(
            source.as_ptr(),
            destination.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if result == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub fn reveal_in_file_manager(path: &Path) -> Result<(), String> {
    let operation: Vec<u16> = "open".encode_utf16().chain(once(0)).collect();
    let path: Vec<u16> = path.as_os_str().encode_wide().chain(once(0)).collect();
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            operation.as_ptr(),
            path.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    let status = result as isize;
    if status <= 32 {
        Err(tr!(
            "Unable to open File Explorer (ShellExecuteW error {status})",
            status = status
        ))
    } else {
        Ok(())
    }
}

/// Reveals a window that Agent Cat hid itself.
///
/// Goes through the runtime rather than calling `ShowWindow` here. The runtime
/// keeps visibility in a window flag and only applies it when that flag changes,
/// so showing a window behind its back leaves the flag reporting "hidden" and the
/// next hide is then skipped as a no-op, which made the tray toggle take three
/// clicks. The cost is that `SW_SHOW` activates the window, so this does take
/// keyboard focus on Windows.
pub fn reveal_window(window: &WebviewWindow) -> Result<(), String> {
    window.show().map_err(|error| error.to_string())
}

/// Watches shell window events and forwards fullscreen transitions.
///
/// `EVENT_SYSTEM_FOREGROUND` covers switching windows, while a narrow
/// `EVENT_OBJECT_LOCATIONCHANGE` hook covers going fullscreen in place: pressing
/// F11 or starting a video resizes the current window without changing which
/// window is in the foreground.
pub fn start_fullscreen_observer<F>(on_change: F) -> Result<(), String>
where
    F: Fn(bool) + Send + 'static,
{
    let (sender, receiver) = mpsc::sync_channel(1);
    SENDER
        .set(sender)
        .map_err(|_| tr!("The fullscreen observer is already running"))?;
    std::thread::Builder::new()
        .name("agent-cat-fullscreen".into())
        .spawn(move || observe_fullscreen(receiver, fullscreen_state, on_change))
        .map_err(|error| {
            tr!(
                "Failed to start the fullscreen observer thread: {error}",
                error = error
            )
        })?;
    std::thread::Builder::new()
        .name("agent-cat-winevent".into())
        .spawn(observe_window_events)
        .map_err(|error| {
            tr!(
                "Failed to start the fullscreen event thread: {error}",
                error = error
            )
        })?;
    Ok(())
}

// Foreground/resize events can precede the final DWM bounds or the switch to
// exclusive Direct3D. Recheck once after a burst, and periodically even when
// hooks installed successfully: a mode switch can produce no window event at all.
fn observe_fullscreen(
    events: mpsc::Receiver<()>,
    mut sample: impl FnMut() -> Option<bool>,
    mut on_change: impl FnMut(bool),
) {
    let mut reported = None;
    let mut timeout = RECHECK_INTERVAL;
    loop {
        if let Some(fullscreen) = sample() {
            if reported != Some(fullscreen) {
                reported = Some(fullscreen);
                on_change(fullscreen);
            }
        }
        match events.recv_timeout(timeout) {
            Ok(()) => {
                // Bound expensive shell queries during drags and skip intermediate frames.
                std::thread::sleep(Duration::from_millis(100));
                timeout = SETTLE_INTERVAL;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => timeout = RECHECK_INTERVAL,
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn observe_window_events() {
    // Each hook watches a single event id; spanning both would subscribe to
    // every event in between and flood the callback. Agent Cat's own windows are
    // skipped because the status bubble repositions on every agent event.
    let foreground = unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            std::ptr::null_mut(),
            Some(window_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        )
    };
    let location = unsafe {
        SetWinEventHook(
            EVENT_OBJECT_LOCATIONCHANGE,
            EVENT_OBJECT_LOCATIONCHANGE,
            std::ptr::null_mut(),
            Some(window_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        )
    };
    // The worker still samples periodically if either or both hooks fail.
    if foreground.is_null() && location.is_null() {
        return;
    }
    // Out-of-context hooks deliver events through this thread's message queue.
    let mut message = MSG::default();
    while unsafe { GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) } > 0 {
        unsafe {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

unsafe extern "system" fn window_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    // Location changes arrive for every window on the desktop, but only the
    // foreground window can become fullscreen.
    if event == EVENT_OBJECT_LOCATIONCHANGE
        && (id_object != OBJID_WINDOW
            || id_child as u32 != CHILDID_SELF
            || hwnd != unsafe { GetForegroundWindow() })
    {
        return;
    }
    if let Some(sender) = SENDER.get() {
        let _ = sender.try_send(());
    }
}

fn fullscreen_state() -> Option<bool> {
    // An exclusive Direct3D surface can keep an ordinary window rectangle.
    if shell_reports_fullscreen() {
        return Some(true);
    }
    let hwnd = unsafe { GetForegroundWindow() };
    // A focus handoff or one of our own windows says nothing about the app
    // behind it. Periodic samples must respect WINEVENT_SKIPOWNPROCESS too.
    let mut pid = 0;
    if hwnd.is_null()
        || unsafe { GetWindowThreadProcessId(hwnd, &mut pid) } == 0
        || pid == std::process::id()
    {
        return None;
    }
    Some(foreground_covers_monitor(hwnd))
}

fn shell_reports_fullscreen() -> bool {
    let mut state = 0;
    // A failure only means the shell could not answer, which is not fullscreen.
    let result = unsafe { SHQueryUserNotificationState(&mut state) };
    // Only an exclusive Direct3D surface is a fullscreen signal by itself.
    // `QUNS_PRESENTATION_MODE` and `QUNS_BUSY` also cover presentation settings,
    // which can be enabled while no window is fullscreen, so those states are left
    // to the foreground coverage check instead of hiding the pet on their own.
    result >= 0 && state == QUNS_RUNNING_D3D_FULL_SCREEN
}

/// Reports whether the window is the shell's desktop surface.
///
/// Clicking the desktop makes it the foreground window, and it spans the whole
/// monitor without being maximised, so it has to be excluded before the frame
/// comparison or every click on the desktop would look like fullscreen.
fn is_shell_desktop_window(hwnd: HWND) -> bool {
    if hwnd == unsafe { GetShellWindow() } {
        return true;
    }
    let mut buffer = [0u16; 64];
    let length = unsafe { GetClassNameW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32) };
    if length <= 0 {
        return false;
    }
    let class = String::from_utf16_lossy(&buffer[..length as usize]);
    SHELL_DESKTOP_CLASSES
        .iter()
        .any(|name| class.eq_ignore_ascii_case(name))
}

fn foreground_covers_monitor(hwnd: HWND) -> bool {
    if is_shell_desktop_window(hwnd) {
        return false;
    }
    let Some(monitor) = monitor_info(hwnd) else {
        return false;
    };
    if unsafe { IsZoomed(hwnd) } != 0 {
        // Browsers and borderless games can retain WS_MAXIMIZE in fullscreen.
        // Compare the client area in screen coordinates, not the resize border.
        let mut info = WINDOWINFO {
            cbSize: size_of::<WINDOWINFO>() as u32,
            ..Default::default()
        };
        return unsafe { GetWindowInfo(hwnd, &mut info) } != 0
            && maximised_covers_monitor(&info, &monitor);
    }
    window_frame(hwnd)
        .is_some_and(|frame| super::rect_covers(edges(&frame), edges(&monitor.rcMonitor)))
}

fn maximised_covers_monitor(window: &WINDOWINFO, monitor: &MONITORINFO) -> bool {
    let screen = edges(&monitor.rcMonitor);
    // Without a reserved taskbar, even a normal maximised browser with custom
    // title-bar rendering can have a screen-sized client area.
    let captioned = window.dwStyle & WS_CAPTION == WS_CAPTION;
    super::rect_covers(edges(&window.rcClient), screen)
        && !(captioned && super::rect_covers(edges(&monitor.rcWork), screen))
}

fn edges(rect: &RECT) -> super::frame::Edges {
    (
        f64::from(rect.left),
        f64::from(rect.top),
        f64::from(rect.right),
        f64::from(rect.bottom),
    )
}

fn window_frame(hwnd: HWND) -> Option<RECT> {
    // Extended frame bounds exclude the invisible resize border.
    let mut frame = RECT::default();
    let result = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
            (&mut frame as *mut RECT).cast(),
            size_of::<RECT>() as u32,
        )
    };
    if result >= 0 {
        return Some(frame);
    }
    let mut fallback = RECT::default();
    (unsafe { GetWindowRect(hwnd, &mut fallback) } != 0).then_some(fallback)
}

fn monitor_info(hwnd: HWND) -> Option<MONITORINFO> {
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    if monitor.is_null() {
        return None;
    }
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    (unsafe { GetMonitorInfoW(monitor, &mut info) } != 0).then_some(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The desktop spans the monitor without being maximised, so it has to be
    /// excluded or every click on it would read as fullscreen.
    #[test]
    fn recognises_the_shell_desktop_window() {
        let shell = unsafe { GetShellWindow() };
        if shell.is_null() {
            // A session without an interactive desktop exposes no shell window.
            return;
        }
        assert!(is_shell_desktop_window(shell));
        assert!(!is_shell_desktop_window(std::ptr::null_mut()));
    }

    #[test]
    fn maximised_fullscreen_uses_the_client_area_on_its_own_monitor() {
        let screen = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1080,
        };
        let work = RECT {
            bottom: 1040,
            ..screen
        };
        let mut monitor = MONITORINFO {
            rcMonitor: screen,
            rcWork: work,
            ..Default::default()
        };
        let mut window = WINDOWINFO {
            rcClient: screen,
            ..Default::default()
        };
        assert!(maximised_covers_monitor(&window, &monitor));
        window.rcClient = work;
        assert!(!maximised_covers_monitor(&window, &monitor));
        window.rcClient = RECT {
            left: 0,
            right: 1920,
            ..screen
        };
        assert!(!maximised_covers_monitor(&window, &monitor));

        monitor.rcWork = screen;
        window.rcClient = screen;
        assert!(maximised_covers_monitor(&window, &monitor));
        window.dwStyle = WS_CAPTION;
        assert!(!maximised_covers_monitor(&window, &monitor));
    }

    #[test]
    fn rechecks_after_an_early_event_and_recovers_without_an_exit_event() {
        let (sender, receiver) = mpsc::sync_channel(1);
        sender.try_send(()).unwrap();
        // Startup, early resize, settled video, missed exit. Only one event.
        let mut samples = [Some(false), Some(false), Some(true), Some(false)].into_iter();
        let mut changes = Vec::new();
        let mut sender = Some(sender);
        observe_fullscreen(
            receiver,
            || {
                let state = samples.next().unwrap();
                if samples.len() == 0 {
                    sender.take();
                }
                state
            },
            |state| changes.push(state),
        );
        assert_eq!(changes, [false, true, false]);
    }
}
