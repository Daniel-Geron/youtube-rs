//! Windows' media controls (the volume flyout, the lock screen, keyboard media keys and
//! headset buttons), as ytm-rs does them: the video's title, channel and thumbnail, play /
//! pause, next and previous, and seeking. mpv's own are off (`--media-controls=no`): they
//! showed "mpv.exe" with the stream's URL as the title, and had no next or previous.

use std::ffi::c_void;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use souvlaki::{MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, MediaPosition, PlatformConfig, SeekDirection};

use crate::app::Msg;
use crate::player::Wake;

/// How far a seek without an amount of its own goes (fast forward / rewind buttons).
const SEEK_STEP: f64 = 10.0;
/// How far the position may drift from what Windows counts on its own before it's sent again.
const DRIFT: f64 = 1.5;

/// What a press asks of the player.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Press {
    Toggle,
    Play,
    Pause,
    Next,
    Previous,
    /// to this many seconds in
    SeekTo(f64),
    /// by this many seconds (negative: back)
    SeekBy(f64),
}

/// What was last told to Windows.
struct Sent {
    playing: bool,
    pos: f64,
    at: Instant,
}

pub struct Media {
    controls: MediaControls,
    /// the video shown: id, title, channel, length
    shown: Option<(String, String, String, u64)>,
    sent: Option<Sent>,
    resend: bool,
}

/// What a media control event asks for.
fn press(ev: MediaControlEvent) -> Option<Press> {
    let by = |dir: SeekDirection, secs: f64| if matches!(dir, SeekDirection::Forward) { secs } else { -secs };
    Some(match ev {
        MediaControlEvent::Toggle => Press::Toggle,
        MediaControlEvent::Play => Press::Play,
        MediaControlEvent::Pause | MediaControlEvent::Stop => Press::Pause,
        MediaControlEvent::Next => Press::Next,
        MediaControlEvent::Previous => Press::Previous,
        MediaControlEvent::SetPosition(MediaPosition(at)) => Press::SeekTo(at.as_secs_f64()),
        MediaControlEvent::Seek(dir) => Press::SeekBy(by(dir, SEEK_STEP)),
        MediaControlEvent::SeekBy(dir, d) => Press::SeekBy(by(dir, d.as_secs_f64())),
        _ => return None,
    })
}

impl Media {
    pub fn new(hwnd: isize, tx: Sender<Msg>, wake: Wake) -> Option<Self> {
        let config = PlatformConfig { display_name: "youtube-rs", dbus_name: "youtube_rs", hwnd: Some(hwnd as *mut c_void) };
        let mut controls = MediaControls::new(config).ok()?;
        controls
            .attach(move |ev| {
                if let Some(p) = press(ev) {
                    let _ = tx.send(Msg::Media(p));
                    wake();
                }
            })
            .ok()?;
        Some(Self { controls, shown: None, sent: None, resend: false })
    }

    /// Every frame: the video playing (id, title, channel), whether it plays, where it is
    /// and how long it is; `None` when no video is open.
    pub fn sync(&mut self, video: Option<(&str, &str, &str)>, playing: bool, pos: f64, len: f64) {
        let Some((id, title, channel)) = video else {
            if self.shown.take().is_some() {
                self.sent = None;
                let _ = self.controls.set_playback(MediaPlayback::Stopped);
            }
            return;
        };
        let secs = len.max(0.0).round() as u64;
        let same = self.shown.as_ref().is_some_and(|(i, t, c, l)| i == id && t == title && c == channel && *l == secs);
        if !same {
            let cover = crate::yt::is_video_id(id).then(|| format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg"));
            let _ = self.controls.set_metadata(MediaMetadata {
                title: Some(title),
                artist: Some(channel),
                album: None,
                cover_url: cover.as_deref(),
                duration: (secs > 0).then(|| Duration::from_secs(secs)),
            });
            self.shown = Some((id.to_string(), title.to_string(), channel.to_string(), secs));
            // Windows puts back the position it had before the new title: send it again.
            self.resend = true;
        }
        let now = Instant::now();
        if due(self.sent.as_ref(), self.resend, playing, pos, now) {
            self.resend = false;
            self.sent = Some(Sent { playing, pos, at: now });
            let progress = Some(MediaPosition(Duration::from_secs_f64(pos.max(0.0))));
            let _ = self.controls.set_playback(if playing { MediaPlayback::Playing { progress } } else { MediaPlayback::Paused { progress } });
        }
    }
}

/// Whether Windows needs telling: a new video, a pause or play, or the position somewhere
/// other than where it has counted on to by itself (a seek, a SponsorBlock skip).
fn due(sent: Option<&Sent>, resend: bool, playing: bool, pos: f64, now: Instant) -> bool {
    let Some(s) = sent else { return true };
    if resend || s.playing != playing {
        return true;
    }
    let expected = if playing { s.pos + now.duration_since(s.at).as_secs_f64() } else { s.pos };
    (pos - expected).abs() > DRIFT
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presses_from_the_os() {
        assert_eq!(press(MediaControlEvent::Toggle), Some(Press::Toggle));
        assert_eq!(press(MediaControlEvent::Stop), Some(Press::Pause));
        assert_eq!(press(MediaControlEvent::SetPosition(MediaPosition(Duration::from_secs(42)))), Some(Press::SeekTo(42.0)));
        assert_eq!(press(MediaControlEvent::Seek(SeekDirection::Backward)), Some(Press::SeekBy(-10.0)));
        assert_eq!(press(MediaControlEvent::SeekBy(SeekDirection::Forward, Duration::from_secs(30))), Some(Press::SeekBy(30.0)));
        assert_eq!(press(MediaControlEvent::Raise), None);
    }

    #[test]
    fn the_position_is_sent_only_when_it_drifts() {
        let t0 = Instant::now();
        let s = Sent { playing: true, pos: 10.0, at: t0 };
        let later = t0 + Duration::from_secs(5);
        assert!(!due(Some(&s), false, true, 15.2, later), "where Windows counted to");
        assert!(due(Some(&s), false, true, 60.0, later), "a seek");
        assert!(due(Some(&s), false, false, 15.0, later), "paused");
        assert!(due(None, false, true, 0.0, later), "nothing sent yet");
        assert!(due(Some(&s), true, true, 15.0, later), "a new title");
    }
}
