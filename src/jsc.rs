//! YouTube's player JavaScript challenges. Stream URLs from YouTube's web API carry an `n`
//! value that the stream server only accepts after it went through a function hidden in the
//! player script (2.7 MB, new version every few days). yt-dlp's solver (`ejs/`, run with
//! node) cuts that function out once per player version; it's kept in the cache folder, and
//! each video then needs one quick node run (~0.1 s) instead of yt-dlp's ~4 s.

use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const LIB: &str = include_str!("ejs/lib.min.js");
const CORE: &str = include_str!("ejs/core.min.js");

/// A YouTube player version, ready to answer challenges.
#[derive(Clone, Debug)]
pub struct Player {
    pub id: String,
    /// the "signature timestamp" the API wants to hear which player will decode the URLs
    pub sts: u64,
    /// the cut-down script (just the challenge functions)
    script: PathBuf,
}

/// The current player version (looked up at most every 30 minutes).
pub fn player() -> Result<Player, String> {
    static CUR: Mutex<Option<(Instant, Player)>> = Mutex::new(None);
    // held while preparing: other lookups wait instead of preparing the same player again
    static REFRESHING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let mut cur = CUR.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, p)) = cur.as_ref() {
        // a while old: still used, while a check for a newer version runs in the background
        // (so no video waits for it)
        if at.elapsed() > Duration::from_secs(30 * 60) && !REFRESHING.swap(true, std::sync::atomic::Ordering::Relaxed) {
            std::thread::spawn(|| {
                if let Ok(p) = current_id().and_then(|id| prepare(&id)) {
                    *CUR.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), p));
                }
                REFRESHING.store(false, std::sync::atomic::Ordering::Relaxed);
            });
        }
        if at.elapsed() < Duration::from_secs(6 * 3600) {
            return Ok(p.clone());
        }
    }
    let id = current_id()?;
    let p = prepare(&id)?;
    *cur = Some((Instant::now(), p.clone()));
    Ok(p)
}

/// Gets the player ready ahead of time (at start-up), so the first video doesn't wait for it.
pub fn warm_up() {
    if crate::auth::signed_in() && crate::tools::node().is_some() {
        // (also finds out, off the UI thread, whether node can be locked down)
        std::thread::spawn(|| {
            let _ = player();
        });
    }
}

fn get(url: &str) -> Result<String, String> {
    let mut r = crate::yt::agent().get(url).call().map_err(|e| e.to_string())?;
    if r.status() != 200 {
        return Err(format!("HTTP {}", r.status().as_u16()));
    }
    r.body_mut().with_config().limit(16 << 20).read_to_string().map_err(|e| e.to_string())
}

/// The player version YouTube serves right now (the embed API names it).
fn current_id() -> Result<String, String> {
    let api = get("https://www.youtube.com/iframe_api")?.replace('\\', "");
    let at = api.find("/s/player/").ok_or("no player version")? + "/s/player/".len();
    let id: String = api[at..].chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
    if id.len() < 6 {
        return Err("no player version".into());
    }
    Ok(id)
}

/// The number after `signatureTimestamp:` (or `sts:`) in the player script.
fn find_sts(js: &str) -> Option<u64> {
    for key in ["signatureTimestamp:", "sts:"] {
        for (i, _) in js.match_indices(key) {
            let digits: String = js[i + key.len()..].trim_start().chars().take_while(|c| c.is_ascii_digit()).collect();
            if (5..=8).contains(&digits.len()) {
                return digits.parse().ok();
            }
        }
    }
    None
}

fn node() -> Result<&'static std::path::Path, String> {
    crate::tools::node().ok_or_else(|| "node isn't installed".to_string())
}

/// node's permission switch (`--permission` since node 22.13 / 23.5, `--experimental-permission`
/// in 20 and early 22). Without one, node is too old to run YouTube's script safely, and the
/// slower yt-dlp way is used instead.
fn sandbox_flag() -> Result<&'static str, String> {
    static FLAG: std::sync::OnceLock<Option<&'static str>> = std::sync::OnceLock::new();
    let node = node()?;
    FLAG.get_or_init(|| {
        ["--permission", "--experimental-permission"].into_iter().find(|f| {
            Command::new(node)
                .args([f, "-e", "0"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(crate::tools::NO_WINDOW)
                .status()
                .is_ok_and(|s| s.success())
        })
    })
    .ok_or_else(|| "node is too old (needs 20 or newer)".to_string())
}

/// node, allowed to read `read` and write `write` and nothing else.
fn sandboxed(read: &std::path::Path, write: Option<&std::path::Path>) -> Result<Command, String> {
    let mut cmd = Command::new(node()?);
    cmd.arg(sandbox_flag()?);
    let mut allow = std::ffi::OsString::from("--allow-fs-read=");
    allow.push(read);
    cmd.arg(allow);
    if let Some(w) = write {
        let mut allow = std::ffi::OsString::from("--allow-fs-write=");
        allow.push(w);
        cmd.arg(allow);
    }
    Ok(cmd)
}

/// Cuts a player version's challenge functions out of its script (once; kept on disk).
fn prepare(id: &str) -> Result<Player, String> {
    let dir = crate::store::cache_dir();
    let script = dir.join(format!("jsc-{id}.js"));
    let sts_file = dir.join(format!("jsc-{id}.sts"));
    if let (true, Some(sts)) = (script.is_file(), std::fs::read_to_string(&sts_file).ok().and_then(|s| s.trim().parse().ok())) {
        return Ok(Player { id: id.into(), sts, script });
    }
    // the TV player: what yt-dlp uses too (all variants of a version answer the same)
    let js = get(&format!("https://www.youtube.com/s/player/{id}/tv-player-ias.vflset/tv-player-ias.js"))?;
    let sts = find_sts(&js).ok_or("no signature timestamp in the player")?;
    let runner = dir.join("jsc-prepare.mjs");
    let code = format!(
        "{LIB}\nglobalThis.require = (n) => lib.lib[n];\n{CORE}\nconst fs = process.getBuiltinModule('fs');\nconst r = jsc.default(JSON.parse(fs.readFileSync(0, 'utf8')));\nif (!r.preprocessed_player) throw new Error('no solution');\nfs.writeFileSync(process.argv[2], r.preprocessed_player);\n"
    );
    std::fs::write(&runner, code).map_err(|e| e.to_string())?;
    let tmp = dir.join(format!("jsc-{id}.tmp"));
    let mut child = sandboxed(&runner, Some(&tmp))?
        .arg(&runner)
        .arg(&tmp)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .creation_flags(crate::tools::NO_WINDOW)
        .spawn()
        .map_err(|e| e.to_string())?;
    let input = serde_json::json!({ "type": "player", "player": js, "requests": [], "output_preprocessed": true }).to_string();
    let wrote = child.stdin.take().map(|mut i| i.write_all(input.as_bytes()));
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(&runner);
    if !out.status.success() || !matches!(wrote, Some(Ok(()))) {
        let _ = std::fs::remove_file(&tmp);
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("player challenge: {}", err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("failed")));
    }
    std::fs::rename(&tmp, &script).map_err(|e| e.to_string())?;
    std::fs::write(&sts_file, sts.to_string()).map_err(|e| e.to_string())?;
    // older versions' scripts aren't needed any more
    for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with("jsc-") && !name.contains(id) {
            let _ = std::fs::remove_file(e.path());
        }
    }
    Ok(Player { id: id.into(), sts, script })
}

/// The stream server's answer to `n` (what the player would turn it into).
pub fn solve_n(p: &Player, n: &str) -> Result<String, String> {
    // the cut-down script fills in `_result.n` and `_result.sig`
    const RUN: &str = "const fs=require('fs');const r={n:null,sig:null};Function('_result',fs.readFileSync(process.argv[1],'utf8'))(r);process.stdout.write(String(r.n(process.argv[2])));";
    let out = sandboxed(&p.script, None)?
        .args(["-e", RUN])
        .arg(&p.script)
        .arg(n)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(crate::tools::NO_WINDOW)
        .output()
        .map_err(|e| e.to_string())?;
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() || s.is_empty() || s.contains(char::is_whitespace) || s == n {
        return Err("couldn't solve the player challenge".into());
    }
    Ok(s)
}

/// `url` with its `/n/<value>/` path part solved.
pub fn solve_url(p: &Player, url: &str) -> Result<String, String> {
    let Some(at) = url.find("/n/") else { return Ok(url.to_string()) };
    let start = at + 3;
    let end = url[start..].find('/').map_or(url.len(), |e| start + e);
    let solved = solve_n(p, &url[start..end])?;
    Ok(format!("{}{}{}", &url[..start], solved, &url[end..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sts_is_found() {
        assert_eq!(find_sts("a,signatureTimestamp:20795,b"), Some(20795));
        assert_eq!(find_sts("x={sts: 1234567}"), Some(1234567));
        assert_eq!(find_sts("sts:12,signatureTimestamp:99"), None);
    }

    #[test]
    #[ignore]
    fn solves_live() {
        let t = Instant::now();
        let p = player().unwrap();
        println!("player {} sts {} in {:?}", p.id, p.sts, t.elapsed());
        let t = Instant::now();
        println!("{} in {:?}", solve_n(&p, "zQn-87wUJfnlEYx5i").unwrap(), t.elapsed());
    }
}
