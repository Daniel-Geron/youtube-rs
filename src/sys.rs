//! Small Windows bits: file picker, single instance.

use windows_sys::Win32::Foundation::GetLastError;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetWindowTextW, SW_RESTORE, SetForegroundWindow, ShowWindow};

pub const TITLE: &str = "YouTube";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Picks a subscriptions export with the standard Windows "Open" dialog (blocking).
pub fn pick_file() -> Option<std::path::PathBuf> {
    use windows_sys::Win32::UI::Controls::Dialogs::*;
    let mut buf = vec![0u16; 4096];
    let filter: Vec<u16> = "Subscription exports\0*.csv;*.json;*.db\0All files\0*.*\0\0".encode_utf16().collect();
    let title = wide("Import subscriptions (Google Takeout subscriptions.csv, NewPipe or FreeTube export)");
    unsafe {
        let mut ofn: OPENFILENAMEW = std::mem::zeroed();
        ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        ofn.hwndOwner = crate::backend::HWND.load(std::sync::atomic::Ordering::Relaxed) as _;
        ofn.lpstrFile = buf.as_mut_ptr();
        ofn.nMaxFile = buf.len() as u32;
        ofn.lpstrFilter = filter.as_ptr();
        ofn.lpstrTitle = title.as_ptr();
        ofn.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_EXPLORER | OFN_NOCHANGEDIR;
        if GetOpenFileNameW(&mut ofn) == 0 {
            return None;
        }
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..end]).into())
}

/// Single-instance guard. Returns false if another window is already open (and brings that
/// one to the front).
pub fn claim_main_instance() -> bool {
    unsafe {
        let name = wide("youtube-rs-main-window");
        // the handle is deliberately never closed: it lives as long as the process
        let _ = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        if GetLastError() == windows_sys::Win32::Foundation::ERROR_ALREADY_EXISTS {
            let h = find_main_window();
            if !h.is_null() {
                ShowWindow(h, SW_RESTORE);
                SetForegroundWindow(h);
            }
            return false;
        }
        true
    }
}

/// The open app's window: "YouTube", or "<video> - YouTube" while one plays.
fn find_main_window() -> HWND {
    let class = wide("Window Class");
    let mut h: HWND = std::ptr::null_mut();
    unsafe {
        loop {
            h = FindWindowExW(std::ptr::null_mut(), h, class.as_ptr(), std::ptr::null());
            if h.is_null() {
                return h;
            }
            let mut buf = [0u16; 512];
            let n = GetWindowTextW(h, buf.as_mut_ptr(), buf.len() as i32).max(0) as usize;
            let t = String::from_utf16_lossy(&buf[..n]);
            if t == TITLE || t.ends_with(&format!(" - {TITLE}")) {
                return h;
            }
        }
    }
}

/// The main window's title (the taskbar and Alt+Tab show it).
pub fn set_title(title: &str) {
    let h = crate::backend::HWND.load(std::sync::atomic::Ordering::Relaxed);
    if h != 0 {
        let t = wide(title);
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::SetWindowTextW(h as HWND, t.as_ptr()) };
    }
}

fn placement_file() -> std::path::PathBuf {
    crate::store::data_dir().join("window.txt")
}

/// Remembers where the window is, how big, and whether it's maximized, for next time.
pub fn save_placement() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowPlacement, SW_SHOWMAXIMIZED, SW_SHOWMINIMIZED, WINDOWPLACEMENT, WPF_RESTORETOMAXIMIZED};
    let h = crate::backend::HWND.load(std::sync::atomic::Ordering::Relaxed);
    if h == 0 {
        return;
    }
    unsafe {
        let mut wp: WINDOWPLACEMENT = std::mem::zeroed();
        wp.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
        if GetWindowPlacement(h as HWND, &mut wp) == 0 {
            return;
        }
        let r = wp.rcNormalPosition;
        let max = wp.showCmd as i32 == SW_SHOWMAXIMIZED as i32 || (wp.showCmd as i32 == SW_SHOWMINIMIZED as i32 && wp.flags & WPF_RESTORETOMAXIMIZED != 0);
        let _ = std::fs::write(placement_file(), format!("{} {} {} {} {}", r.left, r.top, r.right, r.bottom, max as u8));
    }
}

/// Puts the window back where it was last time, when that's still on a screen.
pub fn restore_placement() {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromRect};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowPlacement, SW_SHOWMAXIMIZED, SW_SHOWNORMAL, SetWindowPlacement, WINDOWPLACEMENT};
    let h = crate::backend::HWND.load(std::sync::atomic::Ordering::Relaxed);
    let Ok(text) = std::fs::read_to_string(placement_file()) else { return };
    let n: Vec<i32> = text.split_whitespace().filter_map(|x| x.parse().ok()).collect();
    let [left, top, right, bottom, max] = n[..] else { return };
    let r = RECT { left, top, right, bottom };
    if h == 0 || right - left < 300 || bottom - top < 200 {
        return;
    }
    unsafe {
        // (a monitor that's gone since: Windows' own place instead)
        if MonitorFromRect(&r, MONITOR_DEFAULTTONULL).is_null() {
            return;
        }
        let mut wp: WINDOWPLACEMENT = std::mem::zeroed();
        wp.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
        if GetWindowPlacement(h as HWND, &mut wp) == 0 {
            return;
        }
        wp.rcNormalPosition = r;
        wp.flags = 0;
        wp.showCmd = if max != 0 { SW_SHOWMAXIMIZED as _ } else { SW_SHOWNORMAL as _ };
        // twice: moved onto a monitor with another scale, Windows resizes it to match; the
        // second time it's already there and keeps the size
        SetWindowPlacement(h as HWND, &wp);
        SetWindowPlacement(h as HWND, &wp);
    }
}
