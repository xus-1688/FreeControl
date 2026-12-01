//! 投屏窗口下方的悬浮按键条（Windows）。
//!
//! scrcpy 的投屏窗口不属于本应用，没法往里加按钮。这里单独创建一个小型、置顶、
//! 不抢焦点的窗口，只在**投屏窗口本身位于前台**时贴到它的内容区下方，提供
//! 「移动窗口」与音量 − / 音量 + / 电源四个按键；移动复用 `window_drag` 的拖动
//! 命令，按键经 `adb shell input keyevent` 发给该窗口对应的设备。
//!
//! 几何一律按**物理像素**计算（Win32 与 scrcpy 同一坐标系）；悬浮条的尺寸从它自己的
//! 窗口矩形读取，不写死逻辑尺寸，跨 DPI 屏由系统与 `SetWindowPos` 处理。
//!
//! 隐藏条件：投屏窗口不在前台（被其它窗口盖住、最小化、已关闭），或会话已结束。
//! 跟随线程每 [`TICK`] 检查一次；只在可见性变化时调用 `ShowWindow`，位置变化时才 `SetWindowPos`。
//! 悬浮条自身带 `WS_EX_NOACTIVATE`，点按钮不会把前台从投屏窗口抢走。
//!
//! 投屏窗口重新回到前台（悬浮条由隐藏转为显示）时，顺带向设备补发 `KEYCODE_WAKEUP`：
//! 手机息屏后画面是黑的，回到窗口时先点亮屏幕更符合直觉。用户显式指定了
//! `--turn-screen-off` / `--no-power-on`，或画面不来自主屏（摄像头 / 虚拟显示器 /
//! 其它 display）时不打扰。

use crate::ui_message::{codes, UserError};
use std::time::Duration;
use tauri::AppHandle;

/// 跟随线程的检查间隔：前台窗口变化要尽快反映，又不必每帧都查。
const TICK: Duration = Duration::from_millis(35);
/// 悬浮条的初始逻辑尺寸；实际物理尺寸随显示器 DPI 缩放，位置计算读窗口矩形。
const BAR_WIDTH: f64 = 208.0;
const BAR_HEIGHT: f64 = 48.0;

/// 悬浮条上的按键（与前端 `FloatingKey` 一一对应）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FloatingKey {
    VolumeDown,
    VolumeUp,
    Power,
}

impl FloatingKey {
    fn from_wire(value: &str) -> Option<Self> {
        match value {
            "volumeDown" => Some(Self::VolumeDown),
            "volumeUp" => Some(Self::VolumeUp),
            "power" => Some(Self::Power),
            _ => None,
        }
    }

    /// `input keyevent` 的取值。实机上音量方向与标准常量相反，故按实际效果对调：
    /// 音量 − 发 25，音量 + 发 24。
    fn keycode(self) -> &'static str {
        match self {
            Self::VolumeDown => "25",
            Self::VolumeUp => "24",
            Self::Power => "26",
        }
    }
}

/// 创建悬浮条窗口并启动跟随线程（Windows）；其它平台为空操作。
///
/// 失败只由调用方记日志：这是辅助功能，窗口建不出来不应影响应用启动。
pub fn start(app: &AppHandle) -> Result<(), String> {
    #[cfg(windows)]
    {
        imp::start(app)
    }
    #[cfg(not(windows))]
    {
        let _ = app;
        Ok(())
    }
}

/// scrcpy 目录里的 adb；环境未就绪或文件缺失时返回带说明的错误。
#[cfg(windows)]
fn adb_path(app: &AppHandle) -> Result<std::path::PathBuf, String> {
    let dir = crate::scrcpy::scrcpy_dir(app)?;
    let adb = dir.join(crate::assets::ADB_BIN);
    if !adb.is_file() {
        return Err(format!("未找到 {}", adb.display()));
    }
    Ok(adb)
}

/// 发送悬浮条上的一个按键；目标取当前位于前台的投屏窗口对应的设备。
#[tauri::command]
pub async fn press_floating_key(app: AppHandle, key: String) -> Result<(), UserError> {
    let parsed = FloatingKey::from_wire(&key)
        .ok_or_else(|| UserError::new(codes::INTERNAL).with_detail(format!("未知按键：{key}")))?;
    #[cfg(windows)]
    {
        let Some(connection_id) = imp::target_connection() else {
            return Err(UserError::new(codes::KEY_BAR_NO_TARGET));
        };
        let adb = adb_path(&app)
            .map_err(|e| UserError::new(codes::KEY_BAR_UNSUPPORTED).with_detail(e))?;
        let code = parsed.keycode();
        // adb 可能因设备卡顿等上几秒；放到阻塞线程，避免拖住 IPC。
        let sent = tauri::async_runtime::spawn_blocking(move || {
            let args = [
                "-s",
                connection_id.as_str(),
                "shell",
                "input",
                "keyevent",
                code,
            ];
            crate::device::run_captured(&adb, &args, Duration::from_secs(6))
        })
        .await;
        match sent {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(e)) => Err(UserError::new(codes::KEY_BAR_SEND_FAILED).with_detail(e)),
            Err(e) => Err(UserError::new(codes::KEY_BAR_SEND_FAILED).with_detail(e.to_string())),
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (&app, parsed);
        Err(UserError::new(codes::KEY_BAR_UNSUPPORTED))
    }
}

/// 从悬浮条开始拖动它下方的投屏窗口；移动、结束复用 `window_drag` 的命令。
///
/// 与按键一样，目标必须是**此刻**仍在前台的投屏窗口，避免前台刚切走时误拖别的窗口。
#[tauri::command]
pub fn begin_floating_drag(app: AppHandle) -> Result<(), UserError> {
    #[cfg(windows)]
    {
        let (device_id, window) =
            imp::target_for_drag().ok_or_else(|| UserError::new(codes::KEY_BAR_NO_TARGET))?;
        crate::window_drag::begin_on(&app, &device_id, window)
    }
    #[cfg(not(windows))]
    {
        let _ = app;
        Err(UserError::new(codes::KEY_BAR_UNSUPPORTED))
    }
}

/// 回到前台时是否补发唤醒键：只有镜像主屏、且用户没有显式要求息屏 / 不上电时才点亮。
#[cfg(windows)]
fn wakes_screen_on_show(args: &[String]) -> bool {
    !args.iter().any(|arg| {
        arg == "--turn-screen-off"
            || arg == "--no-power-on"
            || arg == "--video-source=camera"
            || arg.starts_with("--new-display")
            || arg.starts_with("--display-id=")
    })
}

/// 屏幕 / 内容区矩形（物理像素；右、下为开区间）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

/// 悬浮条左上角的屏幕坐标。
///
/// 优先居中贴在内容区下方；下方放不下（窗口贴着任务栏 / 全屏）时改为内容区底部内侧，
/// 最后整体夹到显示器工作区里 —— 多屏的负坐标同样成立。
fn place(client: Rect, bar_w: i32, bar_h: i32, work: Rect, gap: i32) -> (i32, i32) {
    let bar_w = bar_w.max(1);
    let bar_h = bar_h.max(1);
    let gap = gap.max(0);
    let center_x = client.left + (client.right - client.left - bar_w) / 2;
    let below = client.bottom + gap;
    let y = if below + bar_h <= work.bottom {
        below
    } else {
        client.bottom - bar_h - gap
    };
    // 工作区比悬浮条还小时贴着左上角，不产生越界的空区间。
    let max_x = (work.right - bar_w).max(work.left);
    let max_y = (work.bottom - bar_h).max(work.top);
    (center_x.clamp(work.left, max_x), y.clamp(work.top, max_y))
}

#[cfg(windows)]
mod imp {
    use super::{place, Rect, BAR_HEIGHT, BAR_WIDTH, TICK};
    use crate::session;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};
    use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::{
        ClientToScreen, GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetAncestor, GetClientRect, GetForegroundWindow, GetWindowLongPtrW, GetWindowRect,
        GetWindowThreadProcessId, SetWindowLongPtrW, SetWindowPos, ShowWindow, GA_ROOT,
        GWL_EXSTYLE, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOSIZE, SW_HIDE, SW_SHOWNOACTIVATE,
        WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    };

    /// 当前悬浮条绑定的投屏窗口与设备标识（跟随线程维护，按键 / 拖动命令读取）。
    #[derive(Clone)]
    struct Target {
        window: isize,
        device_id: String,
        connection_id: String,
        /// 投屏窗口回到前台时是否补发唤醒键（显式息屏 / 画面不来自主屏时为 false）。
        wake_on_show: bool,
    }

    static TARGET: Mutex<Option<Target>> = Mutex::new(None);

    /// 必须**此刻**仍是前台的投屏窗口，避免前台刚切走、点击迟到的竞态。
    fn foreground_target() -> Option<Target> {
        let target = TARGET.lock().unwrap().clone()?;
        // SAFETY: 只读当前前台窗口句柄。
        let foreground = unsafe { GetForegroundWindow() };
        if foreground.is_null() || foreground as isize != target.window {
            return None;
        }
        Some(target)
    }

    /// 按键目标：前台投屏窗口对应的设备连接标识。
    pub(super) fn target_connection() -> Option<String> {
        foreground_target().map(|t| t.connection_id)
    }

    /// 拖动目标：前台投屏窗口的窗口句柄与设备 id。
    pub(super) fn target_for_drag() -> Option<(String, isize)> {
        foreground_target().map(|t| (t.device_id, t.window))
    }

    pub(super) fn start(app: &AppHandle) -> Result<(), String> {
        let bar = WebviewWindowBuilder::new(app, "keybar", WebviewUrl::App("keybar.html".into()))
            .title("FreeControl")
            .inner_size(BAR_WIDTH, BAR_HEIGHT)
            .decorations(false)
            .transparent(true)
            .shadow(false)
            .always_on_top(true)
            .skip_taskbar(true)
            .focused(false)
            .focusable(false)
            .resizable(false)
            .maximizable(false)
            .minimizable(false)
            .closable(false)
            .visible(false)
            .background_color(tauri::window::Color(0, 0, 0, 0))
            .build()
            .map_err(|e| format!("创建悬浮按键条失败：{e}"))?;
        let hwnd = bar
            .hwnd()
            .map_err(|e| format!("读取悬浮按键条窗口失败：{e}"))?
            .0 as isize;
        // `focusable(false)` 已带 WS_EX_NOACTIVATE；再补 WS_EX_TOOLWINDOW，
        // 确保它不出现在任务栏与 Alt+Tab 列表里。
        // SAFETY: 窗口刚创建且仍存活，只读写它自己的扩展样式。
        unsafe {
            let ex = GetWindowLongPtrW(hwnd as HWND, GWL_EXSTYLE);
            SetWindowLongPtrW(
                hwnd as HWND,
                GWL_EXSTYLE,
                ex | (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE) as isize,
            );
        }
        let app = app.clone();
        std::thread::Builder::new()
            .name("key-bar".into())
            .spawn(move || run(app, hwnd))
            .map_err(|e| format!("启动悬浮按键条线程失败：{e}"))?;
        Ok(())
    }

    fn run(app: AppHandle, bar: isize) {
        let state = app.state::<crate::AppState>();
        let bar = bar as HWND;
        let mut shown = false;
        let mut cached: Option<Target> = None;
        let mut last_pid = 0u32;
        let mut last_lookup: Option<Instant> = None;
        // 上次摆放的位置：窗口没动时不必每拍都 `SetWindowPos`（会白白触发 WM_WINDOWPOSCHANGED）。
        let mut last_pos: Option<(i32, i32)> = None;
        // 上次补发唤醒键的时间：快速反复切换前台时不必每次都拉起 adb。
        let mut last_wake: Option<Instant> = None;
        loop {
            std::thread::sleep(TICK);
            let foreground = unsafe { GetForegroundWindow() };
            if !foreground.is_null() && is_bar_window(foreground, bar) {
                // 悬浮条自己成为前台（NOACTIVATE 下正常不会发生）：保持现状，
                // 免得点击过程中的一帧把它藏掉。
                continue;
            }
            let Some(pid) = foreground_pid(foreground) else {
                hide(&mut shown, bar);
                continue;
            };

            // 前台 PID 变了才值得查会话表；另外每秒复核一次，兜住「窗口先出现、
            // 会话记录随后才登记」的短暂竞态。
            let now = Instant::now();
            let stale = last_lookup.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(1));
            if pid != last_pid || stale {
                cached = find_target(&state, pid);
                last_pid = pid;
                last_lookup = Some(now);
                *TARGET.lock().unwrap() = cached.clone();
            }

            let Some(target) = cached.as_ref() else {
                hide(&mut shown, bar);
                continue;
            };
            // 只跟随投屏窗口本身：scrcpy 的其它窗口（例如错误对话框）拿到前台时藏起来。
            if target.window as HWND != foreground {
                hide(&mut shown, bar);
                continue;
            }
            let mirror = target.window as HWND;
            let (Some(client), Some(bar_rect), Some(work)) =
                (client_rect(mirror), window_rect(bar), work_rect(mirror))
            else {
                hide(&mut shown, bar);
                continue;
            };
            let bar_w = bar_rect.right - bar_rect.left;
            let bar_h = bar_rect.bottom - bar_rect.top;
            if bar_w <= 0 || bar_h <= 0 {
                hide(&mut shown, bar);
                continue;
            }
            // 间距随窗口尺寸缩放（40 逻辑像素高时约 7 物理像素）。
            let (x, y) = place(client, bar_w, bar_h, work, (bar_h / 6).max(4));
            let was_hidden = !shown;
            if was_hidden || last_pos != Some((x, y)) {
                // 先摆好再显示，避免在上一位置闪一帧。
                // SAFETY: 两个句柄均来自本进程或刚查到的存活窗口；不改变尺寸、不激活。
                unsafe {
                    SetWindowPos(bar, HWND_TOPMOST, x, y, 0, 0, SWP_NOACTIVATE | SWP_NOSIZE);
                    if was_hidden {
                        ShowWindow(bar, SW_SHOWNOACTIVATE);
                        shown = true;
                    }
                }
                // 回到窗口时点亮屏幕；两秒内反复切换前台不重复发。
                if was_hidden
                    && target.wake_on_show
                    && last_wake.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(2))
                {
                    last_wake = Some(now);
                    wake_screen(&app, &target.connection_id);
                }
                last_pos = Some((x, y));
            }
        }
    }

    fn hide(shown: &mut bool, bar: HWND) {
        if *shown {
            // SAFETY: 句柄在启动时取得，进程退出前一直有效。
            unsafe {
                ShowWindow(bar, SW_HIDE);
            }
            *shown = false;
        }
        TARGET.lock().unwrap().take();
    }

    fn is_bar_window(window: HWND, bar: HWND) -> bool {
        if window == bar {
            return true;
        }
        // SAFETY: 只读窗口的根句柄。
        unsafe { GetAncestor(window, GA_ROOT) == bar }
    }

    fn foreground_pid(window: HWND) -> Option<u32> {
        if window.is_null() {
            return None;
        }
        let mut pid = 0u32;
        // SAFETY: 写栈上变量。
        unsafe { GetWindowThreadProcessId(window, &mut pid) };
        (pid != 0).then_some(pid)
    }

    /// 前台 PID 对应的会话与投屏窗口；窗口还没出现时返回 `None`（下一拍再找）。
    fn find_target(state: &crate::AppState, pid: u32) -> Option<Target> {
        let record = session::running_records(state)
            .into_iter()
            .find(|r| r.pid == pid)?;
        let window = crate::window_drag::mirror_window(pid)?;
        let wake_on_show = super::wakes_screen_on_show(&record.args);
        Some(Target {
            window,
            device_id: record.device_id,
            connection_id: record.connection_id,
            wake_on_show,
        })
    }

    /// 投屏窗口回到前台时点亮设备屏幕。
    ///
    /// `KEYCODE_WAKEUP` 只负责亮屏，屏幕已亮时是无害的空操作；放到独立线程发送，
    /// 不拖住 35ms 的跟随循环。
    fn wake_screen(app: &AppHandle, connection_id: &str) {
        let adb = match super::adb_path(app) {
            Ok(adb) => adb,
            Err(e) => {
                crate::logger::warn("keybar", format!("点亮屏幕失败：{e}"));
                return;
            }
        };
        let connection_id = connection_id.to_string();
        std::thread::spawn(move || {
            let args = [
                "-s",
                connection_id.as_str(),
                "shell",
                "input",
                "keyevent",
                "224",
            ];
            if let Err(e) = crate::device::run_captured(&adb, &args, Duration::from_secs(6)) {
                crate::logger::warn("keybar", format!("点亮屏幕失败：{e}"));
            }
        });
    }

    fn rect_of(rect: RECT) -> Rect {
        Rect {
            left: rect.left,
            top: rect.top,
            right: rect.right,
            bottom: rect.bottom,
        }
    }

    /// 投屏窗口的内容区（屏幕坐标）。
    fn client_rect(hwnd: HWND) -> Option<Rect> {
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: 写栈上矩形。
        if unsafe { GetClientRect(hwnd, &mut rect) } == 0 {
            return None;
        }
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        if width <= 0 || height <= 0 {
            return None;
        }
        let mut origin = POINT { x: 0, y: 0 };
        // SAFETY: 写栈上点。
        if unsafe { ClientToScreen(hwnd, &mut origin) } == 0 {
            return None;
        }
        Some(Rect {
            left: origin.x,
            top: origin.y,
            right: origin.x + width,
            bottom: origin.y + height,
        })
    }

    /// 窗口外框（悬浮条没有装饰，外框即内容区）。
    fn window_rect(hwnd: HWND) -> Option<Rect> {
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: 写栈上矩形。
        if unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
            return None;
        }
        Some(rect_of(rect))
    }

    /// 投屏窗口所在显示器的工作区（不含任务栏）。
    fn work_rect(hwnd: HWND) -> Option<Rect> {
        // SAFETY: 只读窗口所在显示器。
        let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        if monitor.is_null() {
            return None;
        }
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            rcMonitor: RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            },
            rcWork: RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            },
            dwFlags: 0,
        };
        // SAFETY: `info.cbSize` 已按要求填好，函数只写这个结构。
        if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
            return None;
        }
        Some(rect_of(info.rcWork))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn places_centered_below_the_client_area() {
        let client = rect(100, 100, 500, 400);
        let work = rect(0, 0, 1920, 1040);
        assert_eq!(place(client, 132, 40, work, 6), (234, 406));
    }

    #[test]
    fn falls_back_inside_the_bottom_edge_when_no_room_below() {
        let client = rect(100, 700, 500, 1020);
        let work = rect(0, 0, 1920, 1040);
        assert_eq!(place(client, 132, 40, work, 6), (234, 974));
    }

    #[test]
    fn supports_monitors_with_negative_origin() {
        let client = rect(-1800, 100, -1400, 400);
        let work = rect(-1920, 0, 0, 1040);
        assert_eq!(place(client, 132, 40, work, 6), (-1666, 406));
    }

    #[test]
    fn clamps_to_the_work_area() {
        let client = rect(700, 100, 900, 300);
        let work = rect(0, 0, 800, 600);
        assert_eq!(place(client, 132, 40, work, 6), (668, 306));
    }

    #[test]
    fn keeps_the_bar_inside_a_work_area_smaller_than_itself() {
        let client = rect(0, 0, 100, 20);
        let work = rect(0, 0, 100, 30);
        assert_eq!(place(client, 132, 40, work, 6), (0, 0));
    }

    #[cfg(windows)]
    #[test]
    fn wakes_the_screen_only_for_plain_display_windows() {
        let args = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(wakes_screen_on_show(&args(&[])));
        assert!(wakes_screen_on_show(&args(&[
            "--no-audio",
            "--window-x=10",
        ])));
        assert!(!wakes_screen_on_show(&args(&["--turn-screen-off"])));
        assert!(!wakes_screen_on_show(&args(&["--no-power-on"])));
        assert!(!wakes_screen_on_show(&args(&["--video-source=camera"])));
        assert!(!wakes_screen_on_show(&args(&["--new-display"])));
        assert!(!wakes_screen_on_show(&args(&["--new-display=1920x1080"])));
        assert!(!wakes_screen_on_show(&args(&["--display-id=2"])));
    }

    #[test]
    fn maps_wire_names_to_android_keycodes() {
        assert_eq!(
            FloatingKey::from_wire("volumeDown").unwrap().keycode(),
            "25"
        );
        assert_eq!(FloatingKey::from_wire("volumeUp").unwrap().keycode(), "24");
        assert_eq!(FloatingKey::from_wire("power").unwrap().keycode(), "26");
        assert_eq!(FloatingKey::from_wire("volume"), None);
    }
}
