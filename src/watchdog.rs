//! Notes what went wrong when the app crashes (a panic) or stops responding, in
//! `%LOCALAPPDATA%\youtube-rs\crash.log`, so it can be fixed afterwards: a crash leaves no
//! other trace, and a frozen window shows nothing of where it's stuck.

use std::io::Write;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

static MAIN: AtomicU32 = AtomicU32::new(0);

fn log_path() -> std::path::PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from).unwrap_or_else(|| ".".into());
    base.join("youtube-rs").join("crash.log")
}

fn write(text: &str) {
    let path = log_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // (kept small: the last report or so is what matters)
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > 400_000) {
        let _ = std::fs::rename(&path, path.with_extension("old.log"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
        let _ = writeln!(f, "==== {now}  youtube-rs {}\n{}\n", env!("CARGO_PKG_VERSION"), text.trim_end());
    }
}

/// Call once, on the thread that runs the window.
pub fn install() {
    MAIN.store(unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }, Ordering::Relaxed);
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let bt = std::backtrace::Backtrace::force_capture();
        write(&format!("crash in thread '{}': {info}\n{bt}", thread.name().unwrap_or("?")));
        default(info);
    }));
    let _ = std::thread::Builder::new().name("watchdog".into()).spawn(watch);
}

/// Every few seconds: does the window still answer? When it hasn't for 5 s, where the window's
/// thread is (and again if it's still stuck later), then how long it took to come back.
fn watch() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_NULL};
    let answers = |ms: u32| {
        let hwnd = crate::backend::HWND.load(Ordering::Relaxed);
        if hwnd == 0 {
            return true;
        }
        let mut res = 0usize;
        unsafe { SendMessageTimeoutW(hwnd as _, WM_NULL, 0, 0, SMTO_ABORTIFHUNG, ms, &mut res) != 0 }
    };
    loop {
        std::thread::sleep(Duration::from_secs(2));
        let start = Instant::now();
        if answers(5000) {
            continue;
        }
        let first = stack_text();
        let mut text = format!("not responding for {:.0} s; the window's thread was at:\n{first}", start.elapsed().as_secs_f64().max(5.0));
        let mut again = false;
        while !answers(1000) {
            if !again && start.elapsed() > Duration::from_secs(15) {
                again = true;
                let now = stack_text();
                text.push_str(&if now == first { "\nstill there after 15 s".to_string() } else { format!("\nafter 15 s:\n{now}") });
            }
            if start.elapsed() > Duration::from_secs(120) {
                break;
            }
        }
        let secs = start.elapsed().as_secs_f64();
        text.push_str(&if answers(1000) { format!("\nresponding again after {secs:.0} s") } else { format!("\nstill not responding after {secs:.0} s") });
        write(&text);
        while !answers(5000) {} // (one report per freeze)
    }
}

fn stack_text() -> String {
    let frames = main_stack();
    if frames.is_empty() {
        return "  (couldn't read it)".into();
    }
    let names = Symbols::new();
    frames.iter().map(|&a| format!("  {}", names.name(a))).collect::<Vec<_>>().join("\n")
}

/// The return addresses on the window thread's stack. It's paused for as long as this takes,
/// and nothing here allocates while it is (it could be holding the heap's lock).
fn main_stack() -> Vec<u64> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, CONTEXT_FULL_AMD64, GetThreadContext, RtlLookupFunctionEntry, RtlVirtualUnwind, UNW_FLAG_NHANDLER};
    use windows_sys::Win32::System::Threading::{OpenThread, ResumeThread, SuspendThread, THREAD_GET_CONTEXT, THREAD_QUERY_INFORMATION, THREAD_SUSPEND_RESUME};
    #[repr(C, align(16))]
    struct Ctx(CONTEXT);
    let id = MAIN.load(Ordering::Relaxed);
    if id == 0 {
        return vec![];
    }
    let mut frames = [0u64; 48];
    let mut n = 0;
    unsafe {
        let h = OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION, 0, id);
        if h.is_null() {
            return vec![];
        }
        if SuspendThread(h) != u32::MAX {
            let mut ctx: Ctx = std::mem::zeroed();
            ctx.0.ContextFlags = CONTEXT_FULL_AMD64;
            if GetThreadContext(h, &mut ctx.0) != 0 {
                let c = &mut ctx.0;
                while n < frames.len() && c.Rip != 0 {
                    frames[n] = c.Rip;
                    n += 1;
                    let mut base = 0u64;
                    let f = RtlLookupFunctionEntry(c.Rip, &mut base, std::ptr::null_mut());
                    if f.is_null() {
                        // a leaf function: the return address is on top of the stack
                        if c.Rsp == 0 {
                            break;
                        }
                        c.Rip = *(c.Rsp as *const u64);
                        c.Rsp += 8;
                    } else {
                        let (mut data, mut frame) = (std::ptr::null_mut(), 0u64);
                        RtlVirtualUnwind(UNW_FLAG_NHANDLER, base, c.Rip, f, c, &mut data, &mut frame, std::ptr::null_mut());
                    }
                }
            }
            ResumeThread(h);
        }
        CloseHandle(h);
    }
    frames[..n].to_vec()
}

/// Function names and source lines for addresses (from the .pdb next to the exe, when there
/// is one; else module + offset). A session of its own, apart from the one Rust's backtraces use.
struct Symbols(windows_sys::Win32::Foundation::HANDLE);

impl Symbols {
    fn new() -> Symbols {
        use windows_sys::Win32::System::Diagnostics::Debug::{SYMOPT_DEFERRED_LOADS, SYMOPT_LOAD_LINES, SYMOPT_UNDNAME, SymInitializeW, SymSetOptions};
        use windows_sys::Win32::System::Threading::{GetCurrentProcessId, OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ};
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, 0, GetCurrentProcessId());
            SymSetOptions(SYMOPT_UNDNAME | SYMOPT_DEFERRED_LOADS | SYMOPT_LOAD_LINES);
            if !h.is_null() && SymInitializeW(h, std::ptr::null(), 1) == 0 {
                windows_sys::Win32::Foundation::CloseHandle(h);
                return Symbols(std::ptr::null_mut());
            }
            Symbols(h)
        }
    }

    fn name(&self, addr: u64) -> String {
        use windows_sys::Win32::System::Diagnostics::Debug::{IMAGEHLP_LINEW64, SYMBOL_INFOW, SymFromAddrW, SymGetLineFromAddrW64};
        let wide = |p: *const u16, len: usize| unsafe { String::from_utf16_lossy(std::slice::from_raw_parts(p, len)) };
        let mut out = module_offset(addr);
        if self.0.is_null() {
            return out;
        }
        unsafe {
            #[repr(C)]
            struct Info {
                info: SYMBOL_INFOW,
                more: [u16; 300],
            }
            let mut s: Info = std::mem::zeroed();
            s.info.SizeOfStruct = std::mem::size_of::<SYMBOL_INFOW>() as u32;
            s.info.MaxNameLen = 300;
            let mut disp = 0u64;
            if SymFromAddrW(self.0, addr, &mut disp, &mut s.info) != 0 {
                let len = (s.info.NameLen as usize).min(300);
                out = format!("{} ({out})", wide(s.info.Name.as_ptr(), len));
                let mut line: IMAGEHLP_LINEW64 = std::mem::zeroed();
                line.SizeOfStruct = std::mem::size_of::<IMAGEHLP_LINEW64>() as u32;
                let mut d = 0u32;
                if SymGetLineFromAddrW64(self.0, addr, &mut d, &mut line) != 0 && !line.FileName.is_null() {
                    let mut len = 0;
                    while *line.FileName.add(len) != 0 && len < 1000 {
                        len += 1;
                    }
                    let file = wide(line.FileName, len);
                    let short = file.rsplit(['\\', '/']).take(2).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("/");
                    out.push_str(&format!(" {short}:{}", line.LineNumber));
                }
            }
        }
        out
    }
}

impl Drop for Symbols {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                windows_sys::Win32::System::Diagnostics::Debug::SymCleanup(self.0);
                windows_sys::Win32::Foundation::CloseHandle(self.0);
            }
        }
    }
}

/// `module.dll+0x1234`.
fn module_offset(addr: u64) -> String {
    use windows_sys::Win32::System::LibraryLoader::{GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW, GetModuleHandleExW};
    unsafe {
        let mut m = std::ptr::null_mut();
        if GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, addr as usize as *const u16, &mut m) == 0 {
            return format!("0x{addr:x}");
        }
        let mut buf = [0u16; 260];
        let len = GetModuleFileNameW(m, buf.as_mut_ptr(), buf.len() as u32) as usize;
        let path = String::from_utf16_lossy(&buf[..len]);
        let name = path.rsplit('\\').next().unwrap_or("?").to_string();
        format!("{name}+0x{:x}", addr - m as u64)
    }
}
