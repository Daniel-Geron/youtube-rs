//! The subscription feed, built from each channel's public RSS feed (no sign-in needed).
//! Falls back to the channel's Videos tab when a feed can't be read.

use crate::yt::{ChannelItem, Item, Video};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

pub enum FeedEvent {
    Progress(usize, usize),
    Done(Vec<Video>),
}

fn tag<'a>(s: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let i = s.find(open)? + open.len();
    let j = s[i..].find(close)? + i;
    Some(&s[i..j])
}

fn unescape(s: &str) -> String {
    s.replace("&quot;", "\"").replace("&#39;", "'").replace("&apos;", "'").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

pub fn parse_rss(xml: &str, ch: &ChannelItem) -> Vec<Video> {
    let mut out = vec![];
    for entry in xml.split("<entry>").skip(1) {
        let Some(id) = tag(entry, "<yt:videoId>", "</yt:videoId>") else { continue };
        let title = tag(entry, "<title>", "</title>").map(unescape).unwrap_or_default();
        let published = tag(entry, "<published>", "</published>").unwrap_or("");
        let ts = chrono::DateTime::parse_from_rfc3339(published).map(|d| d.timestamp()).unwrap_or(0);
        let views = tag(entry, "<media:statistics views=\"", "\"").and_then(|v| v.parse::<i64>().ok());
        let author = tag(entry, "<name>", "</name>").map(unescape).unwrap_or_else(|| ch.name.clone());
        out.push(Video {
            id: id.to_string(),
            title,
            channel: if ch.name.is_empty() { author } else { ch.name.clone() },
            channel_id: ch.id.clone(),
            views: views.map(|v| format!("{} views", crate::ext::compact(v))).unwrap_or_default(),
            ts,
            short: entry.contains("youtube.com/shorts/"),
            ..Default::default()
        });
    }
    out
}

fn fetch_channel(ch: &ChannelItem) -> Vec<Video> {
    let url = format!("https://www.youtube.com/feeds/videos.xml?channel_id={}", ch.id);
    if let Ok(xml) = crate::yt::get_text(&url) {
        let v = parse_rss(&xml, ch);
        if !v.is_empty() {
            return v;
        }
    }
    // RSS is sometimes down; the channel page works too (no exact dates, though)
    match crate::yt::channel(&ch.id, crate::yt::ChannelTab::Videos) {
        Ok(c) => c
            .videos
            .items
            .into_iter()
            .filter_map(|i| if let Item::Video(v) = i { Some(v) } else { None })
            .take(15)
            .enumerate()
            .map(|(i, mut v)| {
                v.ts = approx_ts(&v.published) - i as i64;
                v
            })
            .collect(),
        Err(_) => vec![],
    }
}

/// "3 days ago" → an approximate unix time.
pub fn approx_ts(rel: &str) -> i64 {
    let now = chrono::Utc::now().timestamp();
    let rel = rel.trim_start_matches("Streamed ").trim_start_matches("Premiered ");
    let mut it = rel.split_whitespace();
    let n = it.next().and_then(|n| n.parse::<i64>().ok()).unwrap_or(0);
    let unit = it.next().unwrap_or("");
    let secs = match unit.trim_end_matches('s') {
        "second" => 1,
        "minute" => 60,
        "hour" => 3600,
        "day" => 86400,
        "week" => 7 * 86400,
        "month" => 30 * 86400,
        "year" => 365 * 86400,
        _ => return 0,
    };
    now - n * secs
}

/// "2 hours ago" style text for a unix time.
pub fn ago(ts: i64) -> String {
    if ts <= 0 {
        return String::new();
    }
    let d = (chrono::Utc::now().timestamp() - ts).max(0);
    let (n, unit) = match d {
        0..60 => (d, "second"),
        60..3600 => (d / 60, "minute"),
        3600..86400 => (d / 3600, "hour"),
        86400..604800 => (d / 86400, "day"),
        604800..2592000 => (d / 604800, "week"),
        2592000..31536000 => (d / 2592000, "month"),
        _ => (d / 31536000, "year"),
    };
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

pub fn refresh(subs: Vec<ChannelItem>, tx: Sender<FeedEvent>, wake: impl Fn() + Send + Sync + 'static) {
    std::thread::spawn(move || {
        let wake = Arc::new(wake);
        let total = subs.len();
        let queue = Arc::new(Mutex::new(subs));
        let results = Arc::new(Mutex::new(Vec::<Video>::new()));
        let done = Arc::new(Mutex::new(0usize));
        let mut threads = vec![];
        for _ in 0..8.min(total.max(1)) {
            let (queue, results, done, tx, wake) = (queue.clone(), results.clone(), done.clone(), tx.clone(), wake.clone());
            threads.push(std::thread::spawn(move || {
                loop {
                    let Some(ch) = queue.lock().unwrap_or_else(|e| e.into_inner()).pop() else { break };
                    let vids = fetch_channel(&ch);
                    results.lock().unwrap_or_else(|e| e.into_inner()).extend(vids);
                    let mut d = done.lock().unwrap_or_else(|e| e.into_inner());
                    *d += 1;
                    let _ = tx.send(FeedEvent::Progress(*d, total));
                    wake();
                }
            }));
        }
        for t in threads {
            let _ = t.join();
        }
        let mut all = std::mem::take(&mut *results.lock().unwrap_or_else(|e| e.into_inner()));
        all.sort_by(|a, b| b.ts.cmp(&a.ts));
        let mut seen = std::collections::HashSet::new();
        all.retain(|v| seen.insert(v.id.clone()));
        let _ = tx.send(FeedEvent::Done(all));
        wake();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rss() {
        let xml = r#"<feed><entry><id>yt:video:abc</id><yt:videoId>abcdefghijk</yt:videoId><title>A &amp; B</title>
            <link rel="alternate" href="https://www.youtube.com/shorts/abcdefghijk"/><author><name>Chan</name></author>
            <published>2026-12-03T14:32:58+00:00</published><media:statistics views="12345"/></entry></feed>"#;
        let ch = ChannelItem { id: "UCx".into(), name: "Chan".into(), ..Default::default() };
        let v = parse_rss(xml, &ch);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].title, "A & B");
        assert!(v[0].short);
        assert_eq!(v[0].views, "12K views");
        assert!(v[0].ts > 0);
    }
}
