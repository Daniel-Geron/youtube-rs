//! The pop-out player: the video in a window of its own that stays on top of everything and
//! can be dragged to any monitor and resized. mpv's window is moved into it (and back), so
//! playback never restarts. A thin bar at the bottom has play/pause, the title and time,
//! "back to the app" and close; double-clicking the video also brings it back.

use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Mutex, OnceLock};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{DwmExtendFrameIntoClientArea, DwmSetWindowAttribute};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::MARGINS;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_SPACE};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::player::Wake;

/// What happened in the pop-out window, for the app to act on.
pub enum Event {
    /// put the video back into the app
    Back,
    /// stop the video and close the window
    Close,
    TogglePause,
    /// the window was moved or resized (screen rect: x, y, w, h)
    Moved([i32; 4]),
}

/// What the bar shows; the app updates it every frame.
#[derive(Clone, Default, PartialEq)]
pub struct Info {
    pub title: String,
    pub paused: bool,
    pub status: String,
}

static EVENTS: Mutex<Vec<Event>> = Mutex::new(Vec::new());
static INFO: Mutex<Option<Info>> = Mutex::new(None);
static WAKE: OnceLock<Wake> = OnceLock::new();
/// the mpv host window inside the pop-out
static HOST: AtomicIsize = AtomicIsize::new(0);

const BAR: i32 = 40;
const EDGE: i32 = 7;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn push(e: Event) {
    EVENTS.lock().unwrap_or_else(|e| e.into_inner()).push(e);
    if let Some(w) = WAKE.get() {
        w();
    }
}

/// Events since the last call.
pub fn take_events() -> Vec<Event> {
    std::mem::take(&mut *EVENTS.lock().unwrap_or_else(|e| e.into_inner()))
}

pub struct Popout {
    hwnd: HWND,
    main: HWND,
}

impl Popout {
    /// Opens the pop-out at `rect` (screen pixels; default: bottom right of the main monitor)
    /// and moves the video window `host` into it.
    pub fn open(host: isize, main: isize, rect: Option<[i32; 4]>, wake: Wake) -> Option<Popout> {
        let _ = WAKE.set(wake);
        unsafe {
            let class = wide("YoutubeRsPopout");
            let hinst = GetModuleHandleW(std::ptr::null());
            let mut wc: WNDCLASSW = std::mem::zeroed();
            wc.style = CS_DBLCLKS;
            wc.lpfnWndProc = Some(proc_);
            wc.hInstance = hinst;
            wc.lpszClassName = class.as_ptr();
            wc.hCursor = LoadCursorW(std::ptr::null_mut(), IDC_ARROW);
            wc.hbrBackground = GetStockObject(BLACK_BRUSH) as _;
            RegisterClassW(&wc); // fails harmlessly when already registered
            let [x, y, w, h] = rect.filter(|r| on_screen(*r)).unwrap_or_else(default_rect);
            let title = wide("YouTube");
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                class.as_ptr(),
                title.as_ptr(),
                // a thick frame keeps Windows' shadow, rounded corners and snapping; it's
                // drawn over by the client area (WM_NCCALCSIZE)
                WS_POPUP | WS_THICKFRAME | WS_CLIPCHILDREN,
                x,
                y,
                w,
                h,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                hinst,
                std::ptr::null(),
            );
            if hwnd.is_null() {
                return None;
            }
            let m = MARGINS { cxLeftWidth: 0, cxRightWidth: 0, cyTopHeight: 0, cyBottomHeight: 1 };
            DwmExtendFrameIntoClientArea(hwnd, &m);
            let round: u32 = 2; // DWMWCP_ROUND
            DwmSetWindowAttribute(hwnd, 33, &round as *const u32 as _, 4);
            HOST.store(host, Ordering::Relaxed);
            SetWindowRgn(host as HWND, std::ptr::null_mut(), 0);
            SetParent(host as HWND, hwnd);
            layout(hwnd);
            ShowWindow(host as HWND, SW_SHOWNA);
            SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_SHOWWINDOW);
            SetTimer(hwnd, 1, 250, None);
            Some(Popout { hwnd, main: main as HWND })
        }
    }

    /// Puts the video window back into the app's window (hidden until the app places it)
    /// and closes the pop-out.
    pub fn close(self) {
        unsafe {
            let host = HOST.swap(0, Ordering::Relaxed) as HWND;
            if !host.is_null() {
                ShowWindow(host, SW_HIDE);
                SetParent(host, self.main);
            }
            KillTimer(self.hwnd, 1);
            DestroyWindow(self.hwnd);
        }
        *INFO.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Updates the bar (repaints only when something changed).
    pub fn set_info(&self, info: Info) {
        let mut cur = INFO.lock().unwrap_or_else(|e| e.into_inner());
        if cur.as_ref() != Some(&info) {
            *cur = Some(info);
            unsafe {
                InvalidateRect(self.hwnd, std::ptr::null(), 0);
            }
        }
    }
}

fn scale(hwnd: HWND) -> f32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 }
}

fn px(hwnd: HWND, v: i32) -> i32 {
    (v as f32 * scale(hwnd)).round() as i32
}

fn default_rect() -> [i32; 4] {
    unsafe {
        let mut wa: RECT = std::mem::zeroed();
        SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut wa as *mut RECT as _, 0);
        let (w, h) = (480, 270 + BAR);
        [wa.right - w - 24, wa.bottom - h - 24, w, h]
    }
}

/// True when a good part of the rect is on some monitor (monitors may have changed).
fn on_screen([x, y, w, h]: [i32; 4]) -> bool {
    unsafe {
        let r = RECT { left: x + w / 2 - 40, top: y, right: x + w / 2 + 40, bottom: y + 40.min(h) };
        !MonitorFromRect(&r, MONITOR_DEFAULTTONULL).is_null()
    }
}

fn client(hwnd: HWND) -> (i32, i32) {
    let mut r: RECT = unsafe { std::mem::zeroed() };
    unsafe { GetClientRect(hwnd, &mut r) };
    (r.right, r.bottom)
}

/// The video fills the window above the bar.
fn layout(hwnd: HWND) {
    let host = HOST.load(Ordering::Relaxed) as HWND;
    if host.is_null() {
        return;
    }
    let (w, h) = client(hwnd);
    unsafe {
        SetWindowPos(host, std::ptr::null_mut(), 0, 0, w, (h - px(hwnd, BAR)).max(1), SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Button {
    Play,
    Back,
    Close,
}

/// Bar buttons: (button, left x, right x) in client pixels.
fn buttons(hwnd: HWND) -> [(Button, i32, i32); 3] {
    let (w, _) = client(hwnd);
    let b = px(hwnd, 40);
    [(Button::Play, 0, b), (Button::Back, w - 2 * b, w - b), (Button::Close, w - b, w)]
}

fn button_at(hwnd: HWND, x: i32, y: i32) -> Option<Button> {
    let (_, h) = client(hwnd);
    if y < h - px(hwnd, BAR) {
        return None;
    }
    buttons(hwnd).iter().find(|(_, l, r)| x >= *l && x < *r).map(|b| b.0)
}

fn lparam_xy(l: LPARAM) -> (i32, i32) {
    ((l & 0xffff) as i16 as i32, ((l >> 16) & 0xffff) as i16 as i32)
}

unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            // no visible frame: the client area is the whole window
            WM_NCCALCSIZE if wp != 0 => 0,
            WM_NCHITTEST => {
                let (sx, sy) = lparam_xy(lp);
                let mut pt = POINT { x: sx, y: sy };
                ScreenToClient(hwnd, &mut pt);
                let (w, h) = client(hwnd);
                let e = px(hwnd, EDGE);
                let (l, r, t, b) = (pt.x < e, pt.x >= w - e, pt.y < e, pt.y >= h - e);
                let hit = match (l, r, t, b) {
                    (true, _, true, _) => HTTOPLEFT,
                    (_, true, true, _) => HTTOPRIGHT,
                    (true, _, _, true) => HTBOTTOMLEFT,
                    (_, true, _, true) => HTBOTTOMRIGHT,
                    (true, ..) => HTLEFT,
                    (_, true, ..) => HTRIGHT,
                    (_, _, true, _) => HTTOP,
                    (.., true) => HTBOTTOM,
                    // buttons are clicked; everything else drags the window
                    _ if button_at(hwnd, pt.x, pt.y).is_some() => HTCLIENT,
                    _ => HTCAPTION,
                };
                hit as LRESULT
            }
            WM_NCLBUTTONDBLCLK if wp == HTCAPTION as WPARAM => {
                push(Event::Back);
                0
            }
            WM_LBUTTONUP => {
                let (x, y) = lparam_xy(lp);
                match button_at(hwnd, x, y) {
                    Some(Button::Play) => push(Event::TogglePause),
                    Some(Button::Back) => push(Event::Back),
                    Some(Button::Close) => push(Event::Close),
                    None => {}
                }
                0
            }
            WM_SETCURSOR => {
                // the hand over buttons
                let mut pt: POINT = std::mem::zeroed();
                GetCursorPos(&mut pt);
                ScreenToClient(hwnd, &mut pt);
                if (lp & 0xffff) as u32 == HTCLIENT && button_at(hwnd, pt.x, pt.y).is_some() {
                    SetCursor(LoadCursorW(std::ptr::null_mut(), IDC_HAND));
                    return 1;
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_KEYDOWN => {
                match wp as u16 {
                    VK_SPACE => push(Event::TogglePause),
                    VK_ESCAPE => push(Event::Back),
                    _ => {}
                }
                0
            }
            WM_SIZE => {
                layout(hwnd);
                InvalidateRect(hwnd, std::ptr::null(), 0);
                0
            }
            WM_EXITSIZEMOVE => {
                let mut r: RECT = std::mem::zeroed();
                GetWindowRect(hwnd, &mut r);
                push(Event::Moved([r.left, r.top, r.right - r.left, r.bottom - r.top]));
                0
            }
            WM_GETMINMAXINFO => {
                let mm = &mut *(lp as *mut MINMAXINFO);
                mm.ptMinTrackSize = POINT { x: px(hwnd, 240), y: px(hwnd, 135 + BAR) };
                0
            }
            WM_CLOSE => {
                push(Event::Close);
                0
            }
            WM_TIMER => 0,
            WM_ERASEBKGND => 1,
            WM_PAINT => {
                paint(hwnd);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

unsafe fn paint(hwnd: HWND) {
    unsafe {
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let dc = BeginPaint(hwnd, &mut ps);
        let (w, h) = client(hwnd);
        let bar_h = px(hwnd, BAR);
        let top = h - bar_h;
        let bg = CreateSolidBrush(0x0021_2121);
        let bar = RECT { left: 0, top, right: w, bottom: h };
        FillRect(dc, &bar, bg);
        DeleteObject(bg as _);
        let info = INFO.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default();
        SetBkMode(dc, TRANSPARENT as _);
        let icons = font(hwnd, "Segoe Fluent Icons", 16, 400);
        let text = font(hwnd, "Segoe UI", 13, 600);
        let small = font(hwnd, "Segoe UI", 12, 400);
        let draw = |f: HFONT, s: &str, mut r: RECT, color: u32, flags: u32| {
            if s.is_empty() || r.right <= r.left {
                return;
            }
            SelectObject(dc, f as _);
            SetTextColor(dc, color);
            // null-terminated: an empty or unterminated buffer crashes DrawTextW
            let s = wide(s);
            DrawTextW(dc, s.as_ptr(), -1, &mut r, flags | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
        };
        let [(_, pl, pr), (_, bl, br), (_, cl, cr)] = buttons(hwnd);
        let white = 0x00ff_ffff;
        draw(icons, if info.paused { "\u{E768}" } else { "\u{E769}" }, RECT { left: pl, top, right: pr, bottom: h }, white, DT_CENTER);
        draw(icons, "\u{E73F}", RECT { left: bl, top, right: br, bottom: h }, white, DT_CENTER);
        draw(icons, "\u{E711}", RECT { left: cl, top, right: cr, bottom: h }, white, DT_CENTER);
        // title, and time at the right of it
        let mid = RECT { left: pr + px(hwnd, 4), top, right: bl - px(hwnd, 8), bottom: h };
        let mut sz: SIZE = std::mem::zeroed();
        SelectObject(dc, small as _);
        let st = wide(&info.status);
        if !info.status.is_empty() {
            GetTextExtentPoint32W(dc, st.as_ptr(), st.len() as i32 - 1, &mut sz);
        }
        let status_w = if mid.right - mid.left > sz.cx + px(hwnd, 80) { sz.cx } else { 0 };
        if status_w > 0 {
            draw(small, &info.status, RECT { left: mid.right - status_w, ..mid }, 0x00aa_aaaa, DT_RIGHT);
        }
        draw(text, &info.title, RECT { right: mid.right - status_w - px(hwnd, 10), ..mid }, white, DT_LEFT | DT_END_ELLIPSIS);
        for f in [icons, text, small] {
            DeleteObject(f as _);
        }
        EndPaint(hwnd, &ps);
    }
}

unsafe fn font(hwnd: HWND, face: &str, size: i32, weight: i32) -> HFONT {
    let face = wide(face);
    unsafe { CreateFontW(-px(hwnd, size), 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET as _, 0, 0, CLEARTYPE_QUALITY as _, 0, face.as_ptr()) }
}
