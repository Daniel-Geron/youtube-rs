//! Optional sign-in: your YouTube cookies, copied from Firefox if you're signed in there (via
//! yt-dlp's cookie reader), or from a sign-in window of Chrome, Edge or Brave (chromium.rs).
//! With them, YouTube's API returns *your* home feed, your
//! subscriptions and your "up next" picks, and what you watch here counts in your YouTube
//! history (so recommendations keep improving). The cookies stay in
//! %APPDATA%\youtube-rs\cookies.txt and are only ever sent to youtube.com.

use sha1::{Digest, Sha1};
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::RwLock;

pub const ORIGIN: &str = "https://www.youtube.com";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Account {
    pub cookies: Vec<(String, String)>,
    pub browser: String,
    /// The channel you use, when it isn't the account's main one (a "brand" channel): cookies
    /// only say which Google account it is, and YouTube takes the main channel unless each
    /// request names another by this id.
    pub page_id: String,
}

static ACCOUNT: RwLock<Option<Account>> = RwLock::new(None);

fn file() -> std::path::PathBuf {
    crate::store::data_dir().join("cookies.txt")
}

impl Account {
    fn get(&self, name: &str) -> Option<&str> {
        self.cookies.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    /// The `Cookie` and `Authorization` headers for an API request.
    pub fn headers(&self) -> (String, String) {
        let cookie = self.cookies.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("; ");
        let ts = chrono::Utc::now().timestamp();
        let hash = |v: &str| {
            let mut h = Sha1::new();
            h.update(format!("{ts} {v} {ORIGIN}"));
            let d = h.finalize();
            format!("{ts}_{}", d.iter().map(|b| format!("{b:02x}")).collect::<String>())
        };
        let mut auth = vec![];
        for (cookie_name, label) in [("SAPISID", "SAPISIDHASH"), ("__Secure-1PAPISID", "SAPISID1PHASH"), ("__Secure-3PAPISID", "SAPISID3PHASH")] {
            let v = self.get(cookie_name).or_else(|| if cookie_name == "SAPISID" { self.get("__Secure-3PAPISID") } else { None });
            if let Some(v) = v {
                auth.push(format!("{label} {}", hash(v)));
            }
        }
        (cookie, auth.join(" "))
    }
}

/// Reads a Netscape cookie file, keeping youtube.com's cookies.
fn parse(text: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vec![];
    for line in text.lines() {
        let line = line.strip_prefix("#HttpOnly_").unwrap_or(line);
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 7 || !(f[0] == "youtube.com" || f[0].ends_with(".youtube.com")) {
            continue;
        }
        let (k, v) = (f[5].to_string(), f[6].to_string());
        if let Some(e) = out.iter_mut().find(|(n, _)| *n == k) {
            e.1 = v;
        } else {
            out.push((k, v));
        }
    }
    out
}

/// Page ids are plain numbers; anything else mustn't end up in a request header.
pub fn is_page_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())
}

fn saved_page_id(text: &str) -> String {
    text.lines().find_map(|l| l.strip_prefix("# page id: ")).filter(|id| is_page_id(id)).unwrap_or("").to_string()
}

pub fn load() {
    let Ok(text) = std::fs::read_to_string(file()) else { return };
    let browser = text.lines().find_map(|l| l.strip_prefix("# browser: ")).unwrap_or("").to_string();
    let page_id = saved_page_id(&text);
    let a = Account { cookies: parse(&text), browser, page_id };
    if valid(&a.cookies) {
        *ACCOUNT.write().unwrap_or_else(|e| e.into_inner()) = Some(a);
    }
}

pub fn current() -> Option<Account> {
    ACCOUNT.read().unwrap_or_else(|e| e.into_inner()).clone()
}

pub fn signed_in() -> bool {
    ACCOUNT.read().unwrap_or_else(|e| e.into_inner()).is_some()
}

pub fn browser() -> String {
    ACCOUNT.read().unwrap_or_else(|e| e.into_inner()).as_ref().map(|a| a.browser.clone()).unwrap_or_default()
}

/// The page id of the channel you use; empty for the account's main channel.
pub fn page_id() -> String {
    ACCOUNT.read().unwrap_or_else(|e| e.into_inner()).as_ref().map(|a| a.page_id.clone()).unwrap_or_default()
}

/// Uses another of the account's channels from now on (empty: the main one).
pub fn set_page_id(id: &str) -> Result<(), String> {
    let a = current().ok_or("You're not signed in.")?;
    save(Account { page_id: id.to_string(), ..a })
}

/// A cookie file for yt-dlp (youtube.com's cookies only), when signed in. YouTube sometimes
/// answers "Sign in to confirm you're not a bot" to every anonymous request from a connection;
/// signed in, yt-dlp still gets the streams. A fresh copy per `user` (each yt-dlp run rewrites
/// the file it's given, so runs at the same time each get their own).
pub fn tool_cookie_file(user: &str) -> Option<std::path::PathBuf> {
    write_cookie_file(user, &current()?.cookies)
}

fn write_cookie_file(user: &str, cookies: &[(String, String)]) -> Option<std::path::PathBuf> {
    let mut text = String::from("# Netscape HTTP Cookie File\n");
    for (k, v) in cookies {
        text.push_str(&format!(".youtube.com\tTRUE\t/\tTRUE\t0\t{k}\t{v}\n"));
    }
    let path = crate::store::cache_dir().join(format!("cookies-{user}.txt"));
    std::fs::write(&path, text).ok()?;
    Some(path)
}

/// A cookie file for yt-dlp from a sign-in window of `browser` (a Chromium one), without
/// signing this app in. The caller deletes it.
pub fn window_cookie_file(browser: &str) -> Result<std::path::PathBuf, String> {
    let cookies = crate::chromium::cookies(browser, true)?;
    if !signed_in() {
        crate::chromium::forget();
    }
    write_cookie_file("import", &cookies).ok_or("Couldn't save the cookies.".into())
}

pub fn sign_out() {
    for e in std::fs::read_dir(crate::store::cache_dir()).into_iter().flatten().flatten() {
        if e.file_name().to_string_lossy().starts_with("cookies-") {
            let _ = std::fs::remove_file(e.path());
        }
    }
    *ACCOUNT.write().unwrap_or_else(|e| e.into_inner()) = None;
    let _ = std::fs::remove_file(file());
    std::thread::spawn(crate::chromium::forget);
}

/// YouTube stopped taking the cookies `used` (the browser renewed its session, which ends
/// the copy's after a few days): copies them again from the same browser, quietly, at most
/// once every 10 minutes. True when there are newer cookies to retry with (also when another
/// request already got them).
pub fn refresh(used: &Account) -> bool {
    static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    match current() {
        Some(now) if now.cookies != used.cookies => return true,
        None => return false,
        _ => {}
    }
    if used.browser.is_empty() || last.is_some_and(|t| t.elapsed().as_secs() < 600) {
        return false;
    }
    *last = Some(std::time::Instant::now());
    copy_cookies(&used.browser, false).is_ok() && current().is_some_and(|now| now.cookies != used.cookies)
}

/// Signs in with a browser: Firefox's YouTube cookies, or a sign-in window of the others.
pub fn sign_in(browser: &str) -> Result<(), String> {
    copy_cookies(browser, true)?;
    // signed in to another Google account: the channel used before isn't one of its channels
    let id = page_id();
    if !id.is_empty() && crate::yt::identities().is_ok_and(|l| !l.is_empty() && !l.iter().any(|c| c.page_id == id)) {
        set_page_id("")?;
    }
    Ok(())
}

/// `ask`: a Chromium browser may open its sign-in window.
fn copy_cookies(browser: &str, ask: bool) -> Result<(), String> {
    let cookies = if crate::chromium::is(browser) { crate::chromium::cookies(browser, ask)? } else { from_disk(browser)? };
    // (newer cookies, same channel)
    save(Account { cookies, browser: browser.to_string(), page_id: page_id() })
}

/// The YouTube cookies of a browser where you're signed in, read from its files.
fn from_disk(browser: &str) -> Result<Vec<(String, String)>, String> {
    let exe = crate::tools::ytdlp().ok_or("yt-dlp isn't installed.")?;
    let tmp = std::env::temp_dir().join(format!("youtube-rs-cookies-{}.txt", std::process::id()));
    let mut cmd = Command::new(exe);
    cmd.args(["--cookies-from-browser", browser, "--cookies"])
        .arg(&tmp)
        .args(["--skip-download", "--flat-playlist", "-I", "0", "--no-warnings", "https://www.youtube.com/feed/history"]);
    let out = cmd.stdin(Stdio::null()).creation_flags(crate::tools::NO_WINDOW).output().map_err(|e| e.to_string())?;
    let text = std::fs::read_to_string(&tmp).unwrap_or_default();
    let _ = std::fs::remove_file(&tmp);
    let cookies = parse(&text);
    if !valid(&cookies) {
        let err = String::from_utf8_lossy(&out.stderr);
        if let Some(l) = err.lines().rev().find(|l| l.contains("ERROR")) {
            return Err(l.replace("ERROR: ", ""));
        }
        return Err(format!("You don't seem to be signed in to YouTube in {browser}."));
    }
    Ok(cookies)
}

fn valid(cookies: &[(String, String)]) -> bool {
    cookies.iter().any(|(k, _)| k == "SAPISID" || k == "__Secure-3PAPISID")
}

fn save(a: Account) -> Result<(), String> {
    let mut save = format!("# Netscape HTTP Cookie File\n# browser: {}\n", a.browser);
    if !a.page_id.is_empty() {
        save.push_str(&format!("# page id: {}\n", a.page_id));
    }
    for (k, v) in &a.cookies {
        save.push_str(&format!(".youtube.com\tTRUE\t/\tTRUE\t0\t{k}\t{v}\n"));
    }
    let _ = std::fs::create_dir_all(crate::store::data_dir());
    std::fs::write(file(), save).map_err(|e| e.to_string())?;
    *ACCOUNT.write().unwrap_or_else(|e| e.into_inner()) = Some(a);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cookie_file() {
        let t = "# Netscape\n.youtube.com\tTRUE\t/\tTRUE\t0\tSAPISID\tabc\n#HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t0\tSID\tx\n.google.com\tTRUE\t/\tTRUE\t0\tNID\tz\n";
        let c = parse(t);
        assert_eq!(c, vec![("SAPISID".into(), "abc".into()), ("SID".into(), "x".into())]);
        let a = Account { cookies: c, browser: "firefox".into(), page_id: String::new() };
        let (cookie, auth) = a.headers();
        assert_eq!(cookie, "SAPISID=abc; SID=x");
        assert!(auth.starts_with("SAPISIDHASH "));
    }

    #[test]
    fn reads_saved_page_id() {
        assert_eq!(saved_page_id("# browser: edge\n# page id: 123456789\n"), "123456789");
        assert_eq!(saved_page_id("# browser: edge\n"), "");
        assert_eq!(saved_page_id("# page id: 12 34\n"), "");
    }
}
