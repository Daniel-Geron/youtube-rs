//! The app draws its own title bar: the window's client area is extended over the caption
//! (the system still draws the shadow and the side/bottom resize borders), and hit testing
//! tells Windows which parts of our top bar drag the window, which edge resizes it, and
//! where our maximize button is (so Windows 11 shows its snap layouts there).

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
use windows_sys::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT, TrackMouseEvent};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// Our title bar for this frame, in client pixels: the bar, the parts of it that are our own
/// controls (not for dragging), and the maximize button.
#[derive(Default)]
struct Caption {
    bar: Option<RECT>,
    controls: Vec<RECT>,
    max_button: Option<RECT>,
    max_hover: bool,
    max_down: bool,
    max_clicked: bool,
}

static CAPTION: Mutex<Caption> = Mutex::new(Caption { bar: None, controls: Vec::new(), max_button: None, max_hover: false, max_down: false, max_clicked: false });
static INSTALLED: AtomicBool = AtomicBool::new(false);
static WINDOW: AtomicIsize = AtomicIsize::new(0);
static CTX: Mutex<Option<egui::Context>> = Mutex::new(None);

pub fn install(hwnd: isize, ctx: &egui::Context) {
    if std::env::var_os("YT_NATIVE_FRAME").is_some() {
        return;
    }
    *CTX.lock().unwrap_or_else(|e| e.into_inner()) = Some(ctx.clone());
    WINDOW.store(hwnd, Ordering::Relaxed);
    unsafe {
        if SetWindowSubclass(hwnd as HWND, Some(proc), 0x7974_7266, 0) == 0 {
            return;
        }
        INSTALLED.store(true, Ordering::Relaxed);
        // have Windows measure the frame again, with the caption gone
        SetWindowPos(hwnd as HWND, std::ptr::null_mut(), 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

/// Whether the app draws the title bar (and its window buttons).
pub fn custom() -> bool {
    INSTALLED.load(Ordering::Relaxed)
}

fn to_rect(r: egui::Rect, ppp: f32) -> RECT {
    RECT { left: (r.left() * ppp).floor() as i32, top: (r.top() * ppp).floor() as i32, right: (r.right() * ppp).ceil() as i32, bottom: (r.bottom() * ppp).ceil() as i32 }
}

/// Called each frame the top bar is drawn: `bar` drags the window except over `controls`.
pub fn set_caption(ctx: &egui::Context, bar: egui::Rect, controls: &[egui::Rect], max_button: Option<egui::Rect>) {
    let ppp = ctx.pixels_per_point();
    let mut c = CAPTION.lock().unwrap_or_else(|e| e.into_inner());
    c.bar = Some(to_rect(bar, ppp));
    c.controls = controls.iter().map(|r| to_rect(*r, ppp)).collect();
    c.max_button = max_button.map(|r| to_rect(r, ppp));
}

/// No title bar this frame (full screen).
pub fn clear_caption() {
    let mut c = CAPTION.lock().unwrap_or_else(|e| e.into_inner());
    c.bar = None;
    c.controls.clear();
    c.max_button = None;
    c.max_hover = false;
}

/// The maximize button's hover state and a click on it (Windows sends those to the frame,
/// not to egui, because the button is where Windows 11 shows the snap layouts).
pub fn max_button_state() -> (bool, bool) {
    let mut c = CAPTION.lock().unwrap_or_else(|e| e.into_inner());
    (c.max_hover, std::mem::take(&mut c.max_clicked))
}

pub fn maximized() -> bool {
    unsafe { IsZoomed(WINDOW.load(Ordering::Relaxed) as HWND) != 0 }
}

pub fn minimize() {
    unsafe { ShowWindow(WINDOW.load(Ordering::Relaxed) as HWND, SW_MINIMIZE) };
}

pub fn toggle_maximize() {
    let h = WINDOW.load(Ordering::Relaxed) as HWND;
    unsafe { ShowWindow(h, if IsZoomed(h) != 0 { SW_RESTORE } else { SW_MAXIMIZE }) };
}

pub fn close() {
    unsafe { PostMessageW(WINDOW.load(Ordering::Relaxed) as HWND, WM_CLOSE, 0, 0) };
}

fn repaint() {
    if let Some(c) = CTX.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        c.request_repaint();
    }
}

fn inside(r: &RECT, p: &POINT) -> bool {
    p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, _: usize, _: usize) -> LRESULT {
    unsafe {
        let captioned = (GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_CAPTION) == WS_CAPTION;
        match msg {
            WM_NCCALCSIZE if wparam != 0 && captioned => {
                // keep the side and bottom borders Windows computes; take the top for ourselves
                let params = &mut *(lparam as *mut NCCALCSIZE_PARAMS);
                let top = params.rgrc[0].top;
                let r = DefSubclassProc(hwnd, msg, wparam, lparam);
                params.rgrc[0].top = top;
                if IsZoomed(hwnd) != 0 {
                    // maximized windows reach past the screen by their frame's thickness
                    let dpi = GetDpiForWindow(hwnd);
                    params.rgrc[0].top += GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
                }
                return r;
            }
            WM_NCHITTEST if captioned => {
                let r = DefSubclassProc(hwnd, msg, wparam, lparam);
                if r != HTCLIENT as LRESULT {
                    return r;
                }
                let mut p = POINT { x: (lparam & 0xffff) as i16 as i32, y: ((lparam >> 16) & 0xffff) as i16 as i32 };
                ScreenToClient(hwnd, &mut p);
                let dpi = GetDpiForWindow(hwnd);
                let edge = GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
                if IsZoomed(hwnd) == 0 && p.y < edge {
                    let mut cr = std::mem::zeroed::<RECT>();
                    GetClientRect(hwnd, &mut cr);
                    return if p.x < edge * 2 {
                        HTTOPLEFT
                    } else if p.x >= cr.right - edge * 2 {
                        HTTOPRIGHT
                    } else {
                        HTTOP
                    } as LRESULT;
                }
                let c = CAPTION.lock().unwrap_or_else(|e| e.into_inner());
                if c.max_button.as_ref().is_some_and(|m| inside(m, &p)) {
                    return HTMAXBUTTON as LRESULT;
                }
                if c.bar.as_ref().is_some_and(|b| inside(b, &p)) && !c.controls.iter().any(|k| inside(k, &p)) {
                    return HTCAPTION as LRESULT;
                }
                return r;
            }
            WM_NCMOUSEMOVE => {
                let on = wparam == HTMAXBUTTON as usize;
                let mut c = CAPTION.lock().unwrap_or_else(|e| e.into_inner());
                if on && !c.max_hover {
                    let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE | TME_NONCLIENT, hwndTrack: hwnd, dwHoverTime: 0 };
                    TrackMouseEvent(&mut t);
                }
                if c.max_hover != on {
                    c.max_hover = on;
                    if !on {
                        c.max_down = false;
                    }
                    drop(c);
                    repaint();
                }
            }
            WM_NCMOUSELEAVE | WM_MOUSEMOVE => {
                let mut c = CAPTION.lock().unwrap_or_else(|e| e.into_inner());
                if c.max_hover {
                    c.max_hover = false;
                    c.max_down = false;
                    drop(c);
                    repaint();
                }
            }
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if wparam == HTMAXBUTTON as usize => {
                CAPTION.lock().unwrap_or_else(|e| e.into_inner()).max_down = true;
                return 0;
            }
            WM_NCLBUTTONUP if wparam == HTMAXBUTTON as usize => {
                let mut c = CAPTION.lock().unwrap_or_else(|e| e.into_inner());
                if std::mem::take(&mut c.max_down) {
                    c.max_clicked = true;
                }
                drop(c);
                repaint();
                return 0;
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}
