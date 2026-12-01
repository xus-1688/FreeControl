//! 投屏窗口的拖动与位置记忆（Windows）。
//!
//! ## 为什么需要这一层
//! scrcpy 的投屏窗口由 scrcpy 自己创建，不是本应用的 Tauri 窗口：既不能往它的标题栏里加按钮，
//! 也拿不到它的窗口句柄。这里按**子进程 PID** 用 `EnumWindows` 找到 SDL 窗口（类名
//! `SDL_app`），在不接管窗口的前提下做两件事：
//! - **悬浮按键条上的「移动窗口」**：按住左键拖动时由前端逐帧调用 [`move_window_drag`]，
//!   后端读系统光标、按位移 `SetWindowPos`。不用 WebView 的坐标换算，跨 DPI 屏幕也成立；
//! - **记住位置**：后台线程观察窗口位置，用户直接拖原生标题栏也会在停稳后写入配置
//!   （[`Tracker`] 先等启动期的窗口摆放稳定下来，只记之后的变化）；悬浮条拖动结束时
//!   直接写一次。下次连接由 `session::start_session` 以 `--window-x` / `--window-y` 恢复。
//!
//! 位置一律记**内容区左上角**的屏幕坐标（物理像素），与 scrcpy 的 `--window-x` /
//! `--window-y` 同口径。窗口外框（标题栏 / 边框）由系统向外扩张，不在记录范围内。
//!
//! ## 平台范围
//! 目前只有 Windows 有实现：其它平台不会创建悬浮按键条，移动命令也是空操作。位置记忆
//! 本身是平台无关的配置字段，后续接入时只需补各自的窗口查找实现。

use crate::ui_message::UserError;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::AppHandle;

/// 后台观察窗口位置的间隔。
const TRACK_TICK: Duration = Duration::from_millis(400);
/// 窗口出现后、位置连续不变的确认次数（避开启动期的尺寸 / 位置微调）。
const STABLE_TICKS: u32 = 4;
/// 基线建立后，位置连续不变的确认次数（避开拖动途中的一帧抖动）。
const MOVE_SETTLE_TICKS: u32 = 2;

/// 把窗口移到「当前光标 − 按下时光标」的位移处；返回拖动是否仍在进行。
///
/// 左键已经松开（例如指针在窗口外抬起、前端没收到 `pointerup`）时，后端就地结束并保存位置，
/// 返回 `false` —— 前端只需收尾，不必再调 [`end_window_drag`]。
#[tauri::command]
pub fn move_window_drag(app: AppHandle) -> Result<bool, UserError> {
    #[cfg(windows)]
    {
        imp::drag_step(&app)
    }
    #[cfg(not(windows))]
    {
        let _ = &app;
        Ok(false)
    }
}

/// 结束拖动并保存最终位置（幂等：没有进行中的拖动时是空操作）。
#[tauri::command]
pub fn end_window_drag(app: AppHandle) -> Result<(), UserError> {
    #[cfg(windows)]
    {
        imp::end(&app)
    }
    #[cfg(not(windows))]
    {
        let _ = &app;
        Ok(())
    }
}

/// 把某台设备正在运行的投屏窗口切到前台（托盘「快速打开设备」）。
#[tauri::command]
pub fn focus_window(app: AppHandle, device_id: String) -> Result<(), UserError> {
    #[cfg(windows)]
    {
        imp::focus(&app, &device_id)
    }
    #[cfg(not(windows))]
    {
        let _ = (&app, &device_id);
        Err(UserError::new(
            crate::ui_message::codes::WINDOW_FOCUS_UNAVAILABLE,
        ))
    }
}

/// 后台观察一个会话的投屏窗口，用户拖原生标题栏后把位置写进配置。
///
/// `exit` 是会话记录的退出标记（`Some` 后停止观察）；`--no-window` 会话由调用方跳过。
/// 窗口迟迟不出现、被最小化 / 最大化时都不记录：恢复后的位置才会被真正用上。
pub fn watch_window(app: AppHandle, device_id: String, pid: u32, exit: Arc<Mutex<Option<i32>>>) {
    #[cfg(windows)]
    {
        imp::watch(app, device_id, pid, exit);
    }
    #[cfg(not(windows))]
    {
        let _ = (app, device_id, pid, exit);
    }
}

/// 以调用方已经锁定的窗口开始拖动（悬浮按键条按前台窗口匹配目标）。
#[cfg(windows)]
pub(crate) fn begin_on(app: &AppHandle, device_id: &str, window: isize) -> Result<(), UserError> {
    imp::begin_on(app, device_id, window)
}

/// 按 PID 找可见的投屏窗口句柄（以 `isize` 返回，供悬浮按键条复用窗口查找）。
///
/// 只在 Windows 有实现；窗口可能是 SDL 类名，也可能是带标题的兜底窗口，判定与拖动一致。
#[cfg(windows)]
pub(crate) fn mirror_window(pid: u32) -> Option<isize> {
    imp::find_window(pid).map(|hwnd| hwnd as isize)
}

/// 启动期等待稳定、之后只记变化的窗口位置跟踪器（纯逻辑，便于单测）。
///
/// 直接记录「当前窗口位置」会把启动时 scrcpy 自己摆放的位置也写进去 —— 尤其当用户显式指定
/// `--window-x` / `--window-y` 或开了第二个窗口时，记忆会被这些临时位置覆盖。因此先等位置
/// 连续稳定 [`STABLE_TICKS`] 拍，把那一点当作**基线**（不写入）；之后只有偏离基线且稳定
/// [`MOVE_SETTLE_TICKS`] 拍的变化才返回，交由调用方保存。
#[derive(Debug, Default)]
struct Tracker {
    baseline: Option<(i32, i32)>,
    last: Option<(i32, i32)>,
    stable: u32,
    pending: Option<(i32, i32)>,
    pending_ticks: u32,
}

impl Tracker {
    fn reset(&mut self) {
        *self = Tracker::default();
    }

    /// 观察一拍；需要保存新位置时返回它。
    fn observe(&mut self, pos: (i32, i32)) -> Option<(i32, i32)> {
        let Some(baseline) = self.baseline else {
            if self.last == Some(pos) {
                self.stable += 1;
            } else {
                self.last = Some(pos);
                self.stable = 0;
            }
            if self.stable >= STABLE_TICKS {
                self.baseline = Some(pos);
                self.pending = None;
                self.pending_ticks = 0;
            }
            return None;
        };

        if pos == baseline {
            self.pending = None;
            self.pending_ticks = 0;
            return None;
        }
        if self.pending == Some(pos) {
            self.pending_ticks += 1;
        } else {
            self.pending = Some(pos);
            self.pending_ticks = 0;
        }
        if self.pending_ticks >= MOVE_SETTLE_TICKS {
            self.baseline = Some(pos);
            self.pending = None;
            self.pending_ticks = 0;
            return Some(pos);
        }
        None
    }
}

/// 把位置写进配置（设备已被删除时由[`crate::config::AppConfig::remove_device`]负责清理；
/// 这里不复活记录，只写映射本身）。位置没变时不落盘 —— 后台每 400ms 观察一次，
/// 不能每次都比较后写文件。
#[cfg(windows)]
fn remember(app: &AppHandle, device_id: &str, pos: (i32, i32)) {
    use crate::config;
    use crate::logger;
    use crate::AppState;
    use tauri::Manager;

    let state = app.state::<AppState>();
    {
        let cfg = state.config.lock().unwrap();
        if cfg
            .window_positions
            .get(device_id)
            .is_some_and(|p| (p.x, p.y) == pos)
        {
            return;
        }
    }
    let result = config::update_config_file(
        app,
        &state,
        |cfg| {
            cfg.window_positions.insert(
                device_id.to_string(),
                config::SavedWindowPosition { x: pos.0, y: pos.1 },
            );
            Ok::<(), String>(())
        },
        |e| e,
    );
    if let Err(e) = result {
        logger::warn(
            "session",
            format!("保存投屏窗口位置失败（{device_id}）：{e}"),
        );
    }
}

#[cfg(windows)]
mod imp {
    use super::{remember, Tracker, TRACK_TICK};
    use crate::logger;
    use crate::session;
    use std::sync::{Arc, Mutex};
    use tauri::AppHandle;
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, EnumWindows, GetClassNameW, GetCursorPos, GetWindowRect,
        GetWindowTextLengthW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible,
        IsZoomed, SetForegroundWindow, SetWindowPos, ShowWindow, SWP_NOACTIVATE, SWP_NOSIZE,
        SWP_NOZORDER, SW_RESTORE,
    };

    /// SDL 在 Windows 上的窗口类名 —— scrcpy 的投屏窗口就是它。
    const SDL_CLASS: &str = "SDL_app";

    /// 一次进行中的拖动。只保存屏幕坐标；窗口句柄按 `isize` 存（`HWND` 不是 `Send`）。
    struct ActiveDrag {
        device_id: String,
        hwnd: isize,
        cursor_x: i32,
        cursor_y: i32,
        window_x: i32,
        window_y: i32,
    }

    /// 全局只有一只鼠标，因此同一时刻最多一次拖动。
    static ACTIVE: Mutex<Option<ActiveDrag>> = Mutex::new(None);

    fn unavailable(detail: impl Into<String>) -> crate::ui_message::UserError {
        crate::ui_message::UserError::new(crate::ui_message::codes::WINDOW_MOVE_UNAVAILABLE)
            .with_detail(detail)
    }

    fn focus_unavailable(detail: impl Into<String>) -> crate::ui_message::UserError {
        crate::ui_message::UserError::new(crate::ui_message::codes::WINDOW_FOCUS_UNAVAILABLE)
            .with_detail(detail)
    }

    fn cursor_pos() -> Option<(i32, i32)> {
        let mut point = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
        // SAFETY: 传入指向栈上 `POINT` 的指针，调用期间一直有效。
        if unsafe { GetCursorPos(&mut point) } == 0 {
            return None;
        }
        Some((point.x, point.y))
    }

    fn client_origin(hwnd: HWND) -> Option<(i32, i32)> {
        let mut point = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
        // SAFETY: `hwnd` 来自 `find_window`；`ClientToScreen` 只读句柄、写这个 `POINT`。
        if unsafe { ClientToScreen(hwnd, &mut point) } == 0 {
            return None;
        }
        Some((point.x, point.y))
    }

    fn window_origin(hwnd: HWND) -> Option<(i32, i32)> {
        let mut rect = windows_sys::Win32::Foundation::RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: 同上，只写栈上的 `RECT`。
        if unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
            return None;
        }
        Some((rect.left, rect.top))
    }

    /// 左键当前是否按下（高位置位 = 按下）。
    fn left_button_down() -> bool {
        // SAFETY: 无参数副作用地读取键状态。
        unsafe { GetAsyncKeyState(VK_LBUTTON as i32) < 0 }
    }

    fn is_minimized_or_maximized(hwnd: HWND) -> bool {
        // SAFETY: 只读窗口状态。
        let (iconic, zoomed) = unsafe { (IsIconic(hwnd), IsZoomed(hwnd)) };
        iconic != 0 || zoomed != 0
    }

    fn is_alive(hwnd: HWND) -> bool {
        // SAFETY: 只读句柄是否仍指向一个窗口。
        unsafe { IsWindow(hwnd) != 0 }
    }

    struct Search {
        pid: u32,
        found: HWND,
        fallback: HWND,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> i32 {
        // SAFETY: `lparam` 是 `find_window` 栈上 `Search` 的指针，`EnumWindows` 同步回调，
        // 期间该指针一直有效。
        let search = unsafe { &mut *(lparam as *mut Search) };
        let mut pid = 0u32;
        // SAFETY: 只是写栈上变量。
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid != search.pid {
            return 1; // 继续枚举
        }
        // SAFETY: 只读窗口可见性。
        if unsafe { IsWindowVisible(hwnd) } == 0 {
            return 1;
        }
        let mut buf = [0u16; 64];
        // SAFETY: 缓冲区与长度匹配。
        let n = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
        if n <= 0 {
            return 1;
        }
        if String::from_utf16_lossy(&buf[..n as usize]) == SDL_CLASS {
            search.found = hwnd;
            return 0; // 已找到，停止枚举
        }
        // 兜底：SDL 的类名随版本可能变化。scrcpy 进程里带标题的可见顶层窗口只可能是
        // 投屏窗口（它以 CREATE_NO_WINDOW 启动，不存在控制台窗口），先记下第一个。
        // SAFETY: 只读窗口标题长度。
        if search.fallback.is_null() && unsafe { GetWindowTextLengthW(hwnd) } > 0 {
            search.fallback = hwnd;
        }
        1
    }

    /// 按进程 PID 找可见的 SDL 窗口（scrcpy 的投屏窗口）。
    pub(super) fn find_window(pid: u32) -> Option<HWND> {
        let mut search = Search {
            pid,
            found: std::ptr::null_mut(),
            fallback: std::ptr::null_mut(),
        };
        // SAFETY: 回调只访问这个栈上结构；`EnumWindows` 在返回前同步执行完毕。
        unsafe {
            EnumWindows(Some(enum_proc), &mut search as *mut Search as LPARAM);
        }
        let found = if search.found.is_null() {
            search.fallback
        } else {
            search.found
        };
        (!found.is_null()).then_some(found)
    }

    /// 结束这次拖动并保存窗口最终的内容区原点。
    fn finish(app: &AppHandle, drag: &ActiveDrag) {
        let hwnd = drag.hwnd as HWND;
        if !is_alive(hwnd) || is_minimized_or_maximized(hwnd) {
            return;
        }
        if let Some(pos) = client_origin(hwnd) {
            remember(app, &drag.device_id, pos);
        }
    }

    /// 以调用方已经锁定的窗口开始拖动。
    ///
    /// 悬浮按键条按前台窗口匹配目标：同一设备可能开了多个投屏窗口，
    /// 这里必须拖它下方的那个，而不是该设备"最近一个"会话的窗口。
    pub(super) fn begin_on(
        app: &AppHandle,
        device_id: &str,
        hwnd: isize,
    ) -> Result<(), crate::ui_message::UserError> {
        start(app, device_id, hwnd as HWND)
    }

    /// 把设备最近一次运行中的投屏窗口切到前台；最小化时先还原。
    pub(super) fn focus(
        app: &AppHandle,
        device_id: &str,
    ) -> Result<(), crate::ui_message::UserError> {
        use tauri::Manager;
        let state = app.state::<crate::AppState>();
        let record = session::active_record(&state, device_id)
            .ok_or_else(|| focus_unavailable("该设备没有运行中的投屏窗口"))?;
        let hwnd = find_window(record.pid).ok_or_else(|| {
            focus_unavailable("尚未找到投屏窗口（可能正在打开，或本次会话使用了 --no-window）")
        })?;
        // SAFETY: hwnd 来自 find_window，调用前已确认属于该会话；这几个 Win32 调用只改变
        // 窗口的显示与前台状态，不接管窗口所有权。
        unsafe {
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
            BringWindowToTop(hwnd);
            SetForegroundWindow(hwnd);
        }
        Ok(())
    }

    fn start(
        app: &AppHandle,
        device_id: &str,
        hwnd: HWND,
    ) -> Result<(), crate::ui_message::UserError> {
        if !is_alive(hwnd) {
            return Err(unavailable("投屏窗口已关闭"));
        }
        if is_minimized_or_maximized(hwnd) {
            return Err(unavailable("投屏窗口已最小化或最大化，请先还原窗口"));
        }
        let (cursor_x, cursor_y) = cursor_pos().ok_or_else(|| unavailable("读取光标位置失败"))?;
        let (window_x, window_y) =
            window_origin(hwnd).ok_or_else(|| unavailable("读取投屏窗口位置失败"))?;

        // 上一次拖动没有正常收尾（前端丢了 pointerup）：先把那次的位置存下来。
        let stale = ACTIVE.lock().unwrap().take();
        if let Some(previous) = stale {
            finish(app, &previous);
        }
        *ACTIVE.lock().unwrap() = Some(ActiveDrag {
            device_id: device_id.to_string(),
            hwnd: hwnd as isize,
            cursor_x,
            cursor_y,
            window_x,
            window_y,
        });
        Ok(())
    }

    pub(super) fn drag_step(app: &AppHandle) -> Result<bool, crate::ui_message::UserError> {
        // 先判定是否该结束：窗口没了、或左键已松开。
        let finished = {
            let mut guard = ACTIVE.lock().unwrap();
            match guard.as_ref() {
                None => return Ok(false),
                Some(drag) => {
                    let alive = is_alive(drag.hwnd as HWND);
                    if !alive || !left_button_down() {
                        guard.take()
                    } else {
                        None
                    }
                }
            }
        };
        if let Some(drag) = finished {
            finish(app, &drag);
            return Ok(false);
        }

        let cursor = cursor_pos().ok_or_else(|| unavailable("读取光标位置失败"))?;
        // 两次加锁之间前端可能已经调了 `end_window_drag`（pointerup 与在途的移动请求并发）：
        // 那时拖动已经结束，不再移动窗口。
        let target = {
            let guard = ACTIVE.lock().unwrap();
            guard.as_ref().map(|drag| {
                (
                    drag.hwnd as HWND,
                    drag.window_x + (cursor.0 - drag.cursor_x),
                    drag.window_y + (cursor.1 - drag.cursor_y),
                )
            })
        };
        let Some((hwnd, x, y)) = target else {
            return Ok(false);
        };
        // SAFETY: 句柄刚刚被确认有效；只改位置，不动尺寸 / 层级 / 激活状态。
        let moved = unsafe {
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                x,
                y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
        };
        if moved == 0 {
            let stale = ACTIVE.lock().unwrap().take();
            if let Some(drag) = stale {
                finish(app, &drag);
            }
            return Err(unavailable("移动投屏窗口失败"));
        }
        Ok(true)
    }

    pub(super) fn end(app: &AppHandle) -> Result<(), crate::ui_message::UserError> {
        let active = ACTIVE.lock().unwrap().take();
        if let Some(drag) = active {
            finish(app, &drag);
        }
        Ok(())
    }

    pub(super) fn watch(
        app: AppHandle,
        device_id: String,
        pid: u32,
        exit: Arc<Mutex<Option<i32>>>,
    ) {
        std::thread::spawn(move || {
            let mut tracker = Tracker::default();
            loop {
                if exit.lock().unwrap().is_some() {
                    break;
                }
                let Some(hwnd) = find_window(pid) else {
                    tracker.reset();
                    std::thread::sleep(TRACK_TICK);
                    continue;
                };
                if is_minimized_or_maximized(hwnd) {
                    // 还原 / 取消最大化会带来一次不是用户拖动的位置变化，重新取基线。
                    tracker.reset();
                    std::thread::sleep(TRACK_TICK);
                    continue;
                }
                if let Some(pos) = client_origin(hwnd) {
                    if let Some(changed) = tracker.observe(pos) {
                        remember(&app, &device_id, changed);
                        logger::log(
                            crate::logger::LEVEL_INFO,
                            "window",
                            &format!(
                                "已记住投屏窗口位置（{device_id}）：({}, {})",
                                changed.0, changed.1
                            ),
                        );
                    }
                }
                std::thread::sleep(TRACK_TICK);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{Tracker, MOVE_SETTLE_TICKS, STABLE_TICKS};

    /// 启动期窗口被 scrcpy 摆放的过程不能被当成用户拖动。
    #[test]
    fn launch_adjustments_become_the_baseline_not_a_saved_position() {
        let mut tracker = Tracker::default();
        let mut ticks = Vec::new();
        // 启动后的几次位置调整：一直不稳定，不产生记录。
        for pos in [(10, 10), (10, 10), (200, 10), (200, 10), (200, 120)] {
            ticks.push(tracker.observe(pos));
        }
        assert!(ticks.iter().all(Option::is_none));

        // 停稳到基线之后，仍然没有可保存的位置。
        for _ in 0..=STABLE_TICKS {
            assert_eq!(tracker.observe((200, 120)), None);
        }
        // 基线就是最后稳定的那一点：之后偏离它才算是用户拖动。
        assert_eq!(tracker.baseline, Some((200, 120)));
    }

    #[test]
    fn a_settled_move_after_the_baseline_is_returned_once() {
        let mut tracker = Tracker::default();
        stabilize(&mut tracker, (200, 120));

        // 拖动途中位置一直变：不保存中间点。
        assert_eq!(tracker.observe((210, 120)), None);
        assert_eq!(tracker.observe((220, 120)), None);
        // 停稳：连续 MOVE_SETTLE_TICKS 拍后才保存，并且只返回一次。
        let settled = (300, 400);
        let mut saved = None;
        for _ in 0..=MOVE_SETTLE_TICKS {
            saved = tracker.observe(settled).or(saved);
        }
        assert_eq!(saved, Some(settled));
        assert_eq!(tracker.observe(settled), None);
    }

    #[test]
    fn a_single_frame_jitter_recovers_to_the_old_baseline() {
        let mut tracker = Tracker::default();
        stabilize(&mut tracker, (200, 120));

        assert_eq!(tracker.observe((500, 500)), None);
        // 又回到基线：抖动被丢弃，不保存。
        assert_eq!(tracker.observe((200, 120)), None);
        assert_eq!(tracker.observe((200, 120)), None);
        assert_eq!(tracker.baseline, Some((200, 120)));
    }

    #[test]
    fn reset_forgets_the_baseline() {
        let mut tracker = Tracker::default();
        stabilize(&mut tracker, (200, 120));
        tracker.reset();
        assert_eq!(tracker.baseline, None);
        // 重新稳定后只取新基线，不把重置前后的差异当成一次拖动。
        assert_eq!(tracker.observe((600, 600)), None);
        for _ in 0..=STABLE_TICKS {
            assert_eq!(tracker.observe((600, 600)), None);
        }
        assert_eq!(tracker.baseline, Some((600, 600)));
    }

    fn stabilize(tracker: &mut Tracker, pos: (i32, i32)) {
        for _ in 0..=STABLE_TICKS {
            assert_eq!(tracker.observe(pos), None);
        }
        assert_eq!(tracker.baseline, Some(pos));
    }
}
