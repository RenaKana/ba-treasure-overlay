use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::SetForegroundWindow};

// Only the opt-in launcher connects a window; ordinary launches keep the picker.
#[tauri::command]
pub fn take_launch_target() -> Result<Option<i64>, String> {
    static TAKEN: AtomicBool = AtomicBool::new(false);
    if !std::env::args_os().any(|arg| arg == "--connect-jp") || TAKEN.swap(true, Ordering::Relaxed) {
        return Ok(None);
    }
    let windows = super::list_windows()?;
    let mut games = windows.iter().filter(|w| w.title.trim() == "ブルーアーカイブ");
    if let (Some(game), None) = (games.next(), games.next()) {
        // Request focus once, as part of the user's explicit resume action.
        // Windows may keep another foreground window; normal capture then waits.
        let _ = unsafe { SetForegroundWindow(HWND(game.hwnd as *mut _)) };
        return Ok(Some(game.hwnd));
    }
    Err("无法唯一确定日服游戏窗口，请选择窗口并连接".into())
}
