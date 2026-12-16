//! Signing in with Chrome, Edge or Brave. They encrypt their cookie file so that no other
//! program can read it, so instead of copying cookies from disk, the browser opens a window with
//! a profile of its own, kept for this app. You sign in there, and the browser hands over
//! that profile's YouTube cookies through its debugging connection (local to this computer, and
//! only open while that window is). Your normal profile isn't touched and can stay open.

use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const SIGN_IN: &str = "https://accounts.google.com/ServiceLogin?service=youtube&continue=https%3A%2F%2Fwww.youtube.com%2Fsignin%3Faction_handle_signin%3Dtrue%26next%3D%252F";

/// One at a time: a profile can only be open once.
static BUSY: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The browser's name and program, if `browser` is one of the Chromium ones.
fn known(browser: &str) -> Option<(&'static str, &'static str, &'static str)> {
    Some(match browser {
        "chrome" => ("Chrome", "chrome.exe", r"Google\Chrome\Application"),
        "edge" => ("Edge", "msedge.exe", r"Microsoft\Edge\Application"),
        "brave" => ("Brave", "brave.exe", r"BraveSoftware\Brave-Browser\Application"),
        _ => return None,
    })
}

pub fn is(browser: &str) -> bool {
    known(browser).is_some()
}

fn program(exe: &str, dir: &str) -> Option<PathBuf> {
    ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
        .iter()
        .filter_map(std::env::var_os)
        .map(|base| PathBuf::from(base).join(dir).join(exe))
        .find(|p| p.is_file())
}

fn profile(browser: &str) -> PathBuf {
    crate::store::data_dir().join(format!("browser-{browser}"))
}

/// Deletes the sign-in windows' profiles.
pub fn forget() {
    let _busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
    for b in ["chrome", "edge", "brave"] {
        // (a browser that just closed can hold its files a moment longer)
        for _ in 0..10 {
            if !profile(b).exists() || std::fs::remove_dir_all(profile(b)).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(300));
        }
    }
}

/// YouTube's cookies from the app's own profile in that browser. With `ask`, opens a window to
/// sign in (it closes by itself when done); without, reads them again out of sight.
pub fn cookies(browser: &str, ask: bool) -> Result<Vec<(String, String)>, String> {
    let (name, exe, dir) = known(browser).ok_or("Unknown browser.")?;
    let exe = program(exe, dir).ok_or(format!("{name} isn't installed."))?;
    let _busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
    if !ask && !profile(browser).exists() {
        return Err(format!("Sign in with {name} again."));
    }
    let port = TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).map_err(|e| e.to_string())?.port();
    let mut cmd = Command::new(exe);
    cmd.arg(format!("--user-data-dir={}", profile(browser).display()))
        .arg(format!("--remote-debugging-port={port}"))
        .args(["--no-first-run", "--no-default-browser-check", "--disable-sync", "--disable-extensions", "--disable-background-mode", "--disable-component-update", "--disk-cache-size=20000000"])
        // a session tied to this browser would end minutes after its cookies are copied
        .arg("--disable-features=DeviceBoundSessions,EnableBoundSessionCredentials");
    if ask {
        cmd.args(["--new-window", "--window-size=520,760", SIGN_IN]);
    } else {
        cmd.args(["--headless=new", "--mute-audio", crate::auth::ORIGIN]);
    }
    let child = cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).creation_flags(crate::tools::NO_WINDOW).spawn().map_err(|e| format!("Couldn't open {name}: {e}"))?;
    crate::player::kill_with_us(&child);
    let mut b = Browser { child, socket: None };
    b.connect(port).ok_or(format!("Couldn't connect to {name}. Try again, or use Firefox."))?;

    let start = Instant::now();
    let mut shown = false;
    let mut done = !ask;
    let mut seen: Option<Instant> = None;
    loop {
        std::thread::sleep(Duration::from_millis(700));
        let closed = || format!("The {name} window was closed before you were signed in.");
        // closing the window can leave the browser running without one (and it takes a moment
        // to open)
        if ask {
            let pages = b.pages().ok_or_else(closed)?;
            if pages.is_empty() && (shown || start.elapsed().as_secs() > 30) {
                return Err(closed());
            }
            shown |= !pages.is_empty();
            // Google goes on to YouTube once you're signed in (until then, cookies from an
            // earlier sign-in that has ended can still be there)
            done |= pages.iter().any(|p| p.starts_with(crate::auth::ORIGIN));
        }
        let got = b.youtube_cookies().ok_or_else(closed)?;
        let has = |n: &str| got.iter().any(|(k, _)| k == n);
        if done && (has("SAPISID") || has("__Secure-3PAPISID")) {
            // the last ones come a moment later, when youtube.com itself has loaded
            let since = seen.get_or_insert_with(Instant::now).elapsed();
            let settle = if ask { 2 } else { 6 };
            if since.as_secs() >= 15 || (has("LOGIN_INFO") && since.as_secs() >= settle) {
                return Ok(got);
            }
        } else if !ask && start.elapsed().as_secs() > 15 {
            return Err(format!("Sign in with {name} again."));
        }
        if start.elapsed().as_secs() > 15 * 60 {
            return Err("Signing in took too long. Try again.".into());
        }
    }
}

/// (Started as administrator, Chrome starts itself again as a normal user and the first process
/// ends: whether it's open shows from the connection, not from `child`.)
struct Browser {
    child: Child,
    socket: Option<TcpStream>,
}

impl Drop for Browser {
    fn drop(&mut self) {
        // closed properly, so it saves the profile's cookies
        let _ = self.call("Browser.close");
        if let Some(mut s) = self.socket.take() {
            // the connection ends when the browser has (at most 10 s)
            while receive(&mut s).is_ok() {}
        }
        for _ in 0..30 {
            if !matches!(self.child.try_wait(), Ok(None)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Browser {
    fn connect(&mut self, port: u16) -> Option<()> {
        let start = Instant::now();
        while start.elapsed().as_secs() < 30 {
            std::thread::sleep(Duration::from_millis(250));
            let Ok(mut r) = ureq::get(format!("http://127.0.0.1:{port}/json/version")).call() else { continue };
            let v: Value = serde_json::from_str(&r.body_mut().read_to_string().ok()?).ok()?;
            let path = v["webSocketDebuggerUrl"].as_str()?.splitn(4, '/').nth(3)?.to_string();
            let mut s = TcpStream::connect(("127.0.0.1", port)).ok()?;
            s.set_read_timeout(Some(Duration::from_secs(10))).ok()?;
            write!(s, "GET /{path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: eW91dHViZS1ycy1zaWduaQ==\r\nSec-WebSocket-Version: 13\r\n\r\n").ok()?;
            let mut head = vec![];
            while !head.ends_with(b"\r\n\r\n") {
                let mut b = [0];
                s.read_exact(&mut b).ok()?;
                head.push(b[0]);
            }
            if !head.starts_with(b"HTTP/1.1 101") {
                return None;
            }
            self.socket = Some(s);
            return Some(());
        }
        None
    }

    fn call(&mut self, method: &str) -> Option<Value> {
        let s = self.socket.as_mut()?;
        send(s, json!({ "id": 1, "method": method }).to_string().as_bytes()).ok()?;
        loop {
            let v: Value = serde_json::from_slice(&receive(s).ok()?).ok()?;
            if v["id"] == 1 {
                return v.get("result").cloned();
            }
        }
    }

    /// The open tabs' addresses.
    fn pages(&mut self) -> Option<Vec<String>> {
        let v = self.call("Target.getTargets")?;
        Some(v["targetInfos"].as_array()?.iter().filter(|t| t["type"] == "page").map(|t| t["url"].as_str().unwrap_or_default().to_string()).collect())
    }

    fn youtube_cookies(&mut self) -> Option<Vec<(String, String)>> {
        let v = self.call("Storage.getCookies")?;
        Some(youtube_only(&v))
    }
}

fn youtube_only(v: &Value) -> Vec<(String, String)> {
    let mut out = vec![];
    for c in v["cookies"].as_array().into_iter().flatten() {
        let (Some(domain), Some(k), Some(v)) = (c["domain"].as_str(), c["name"].as_str(), c["value"].as_str()) else { continue };
        if domain == "youtube.com" || domain.ends_with(".youtube.com") {
            out.push((k.to_string(), v.to_string()));
        }
    }
    out
}

/// One text message, as a WebSocket client sends it (always "masked"; a mask of zeros will do).
fn send(s: &mut impl Write, text: &[u8]) -> std::io::Result<()> {
    let mut f = vec![0x81];
    if text.len() < 126 {
        f.push(0x80 | text.len() as u8);
    } else {
        f.push(0x80 | 126);
        f.extend((text.len() as u16).to_be_bytes());
    }
    f.extend([0; 4]);
    f.extend(text);
    s.write_all(&f)
}

/// The next text message (which can come in several pieces).
fn receive(s: &mut impl Read) -> std::io::Result<Vec<u8>> {
    let mut msg = vec![];
    loop {
        let mut h = [0; 2];
        s.read_exact(&mut h)?;
        let len = match h[1] & 0x7f {
            126 => {
                let mut b = [0; 2];
                s.read_exact(&mut b)?;
                u16::from_be_bytes(b) as u64
            }
            127 => {
                let mut b = [0; 8];
                s.read_exact(&mut b)?;
                u64::from_be_bytes(b)
            }
            n => n as u64,
        };
        let mut part = vec![];
        s.by_ref().take(len).read_to_end(&mut part)?;
        match h[0] & 0x0f {
            0 | 1 => msg.extend(part),
            8 => return Err(std::io::ErrorKind::ConnectionAborted.into()),
            _ => continue,
        }
        if h[0] & 0x80 != 0 {
            return Ok(msg);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_messages_in_pieces() {
        let mut data = vec![0x89, 0, 0x01, 2, b'a', b'b', 0x80, 126, 0, 200];
        data.extend([b'c'; 200]);
        let m = receive(&mut &data[..]).unwrap();
        assert_eq!(m.len(), 202);
        assert!(m.starts_with(b"abc"));
    }

    #[test]
    fn keeps_only_youtube_cookies() {
        let v = json!({ "cookies": [
            { "domain": ".youtube.com", "name": "SID", "value": "x" },
            { "domain": ".google.com", "name": "SID", "value": "no" },
            { "domain": ".notyoutube.com", "name": "SID", "value": "no" },
        ] });
        assert_eq!(youtube_only(&v), vec![("SID".to_string(), "x".to_string())]);
    }
}
