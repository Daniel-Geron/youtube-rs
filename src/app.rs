//! App state, navigation, background requests and keyboard shortcuts. Drawing lives in
//! `views.rs` (pages) and `watch.rs` (the player and the watch page).

use crate::backend;
use crate::ext::{self, Branding, SegAction, Segment, Votes};
use crate::feed::{self, FeedEvent};
use crate::images::{Images, Pool};
use crate::player::{Options, Player, Wake};
use crate::store::{self, Feed, Library, Settings, ThemePref};
use crate::theme::{self, Pal};
use crate::tools::{self, DlEvent, Format};
use crate::yt::{self, Channel, ChannelItem, ChannelTab, Comments, Item, Link, Playlist, SearchFilter, Video, Watch};
use egui::Key;
use serde_json::json;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

pub enum Page {
    Home,
    Search(SearchPage),
    Watch,
    Channel(ChannelPage),
    Playlist(PlaylistPage),
    History(String),
    WatchLater,
    Subscriptions,
    Downloads,
    Settings,
    /// your YouTube playlists (signed in)
    Playlists,
}

impl Page {
    pub fn same_kind(&self, o: &Page) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(o)
    }
}

pub struct SearchPage {
    pub query: String,
    pub filter: SearchFilter,
    pub page: yt::Page,
    pub seq: u64,
    pub loading: bool,
    pub more_seq: u64,
    pub error: Option<String>,
    /// YouTube's chips for this search, the one picked, and the "All" results kept while
    /// another chip's show
    pub chips: Vec<yt::Chip>,
    pub chip: usize,
    pub all: Option<yt::Page>,
}

pub struct ChannelPage {
    pub id: String,
    pub tab: ChannelTab,
    pub data: Option<Channel>,
    pub seq: u64,
    pub loading: bool,
    pub more_seq: u64,
    pub error: Option<String>,
    /// what's typed in the channel's search box
    pub query: String,
}

pub struct PlaylistPage {
    pub id: String,
    pub data: Option<Playlist>,
    pub seq: u64,
    pub loading: bool,
    pub more_seq: u64,
    pub error: Option<String>,
}

/// The video that is playing (or was last opened) and everything loaded for it.
pub struct Now {
    pub video: Video,
    pub watch: Option<Watch>,
    pub watch_error: Option<String>,
    pub votes: Option<Votes>,
    pub segments: Vec<Segment>,
    pub comments: Option<Comments>,
    pub comments_loading: bool,
    pub comments_newest: bool,
    pub replies: HashMap<usize, Comments>,
    /// threads whose next replies are on their way
    pub replies_more: std::collections::HashSet<usize>,
    pub desc_open: bool,
    pub related_loading: bool,
    /// the related videos' chip picked ("All", "From <channel>", "Related"…) and the "All"
    /// list, kept while another chip shows
    pub related_chip: usize,
    pub related_all: Option<yt::Page>,
    pub list: Option<String>,
    pub ended_seen: u64,
    pub last_pos_save: Instant,
    /// signed in: pings that put this video in your YouTube history
    pub tracking: Option<yt::Tracking>,
    pub last_track_ping: Instant,
    /// furthest point reached
    pub max_time: f64,
    /// signed in: your rating of it
    pub liked: Option<bool>,
    pub transcript: Option<Transcript>,
}

/// The transcript panel, made from a caption track.
#[derive(Default)]
pub struct Transcript {
    /// (language, name, url, auto-generated), and the one shown
    pub tracks: Vec<(String, String, String, bool)>,
    pub track: usize,
    pub lines: Option<Result<Vec<(f64, String)>, String>>,
    pub search: String,
    /// the line that was current, to scroll along when that changes
    pub last_line: Option<usize>,
    pub scroll_to: Option<f32>,
}

/// How long the next video waits after one ends.
pub const UP_NEXT: Duration = Duration::from_secs(6);

/// Which feed from your account: `App::feeds[FEED_…]`.
pub const FEED_RECS: usize = 0;
pub const FEED_SUBS: usize = 1;
pub const FEED_HISTORY: usize = 2;
pub const FEED_PLAYLISTS: usize = 3;

/// A feed from your account (recommendations, subscriptions, history, playlists), with
/// infinite scroll.
#[derive(Default)]
pub struct AccountFeed {
    pub page: yt::Page,
    pub loading: bool,
    pub more_loading: bool,
    pub error: Option<String>,
    pub loaded_at: Option<Instant>,
    /// last frame it was on screen
    pub shown_at: Option<Instant>,
    /// back from a video, or with Back: shown as it was left, however old
    keep: bool,
    /// loading more failed this many times in a row
    fails: u32,
    /// this many pages in a row had nothing new to show
    dry: u32,
    /// recommendations: YouTube's list ended, and was asked for again
    past_end: bool,
    /// recommendations: the videos whose related ones were added since
    seeds: std::collections::HashSet<String>,
    /// not to load more before this
    retry_at: Option<Instant>,
    /// Home's topic chips ("All", "Gaming", "Music"…), the one picked, the one the page shows
    /// and the one being loaded
    pub chips: Vec<yt::Chip>,
    pub chip: usize,
    pub page_chip: usize,
    loading_chip: usize,
}

impl AccountFeed {
    /// Call when the feed is drawn. True when it should be (re)loaded: never loaded yet, or
    /// over five minutes old when you come back to it (not while you're looking at it, so
    /// the grid doesn't shift under you, nor after `keep_place`).
    pub fn needs_load(&mut self) -> bool {
        let keep = std::mem::take(&mut self.keep) && !self.page.items.is_empty();
        let returning = !keep && self.shown_at.is_none_or(|t| t.elapsed() > Duration::from_secs(2));
        self.shown_at = Some(Instant::now());
        if self.loading {
            return false;
        }
        match self.loaded_at {
            None => self.error.is_none(),
            Some(t) => returning && t.elapsed() > Duration::from_secs(5 * 60),
        }
    }

    /// Going back to the feed: the next time it's drawn it's not reloaded for its age, so the
    /// videos, and where you were in them, are as you left them.
    fn keep_place(&mut self) {
        self.keep = true;
    }

    /// What a (re)load asks for: the picked topic chip's list. None: the feed itself, which is
    /// what the first chip stands for, whatever YouTube gave it.
    fn first_page(&self) -> Option<More> {
        self.chips.get(self.chip).filter(|_| self.chip > 0).and_then(|c| c.token.clone()).map(More::Token)
    }

    /// Whether scrolling to the end loads more. The recommendations don't end (see
    /// `next_page`), but they do stop when nothing new comes for a while.
    pub fn has_more(&self, kind: usize) -> bool {
        if kind != FEED_RECS || self.page_chip != 0 {
            return self.page.cont.is_some();
        }
        self.loaded_at.is_some() && !self.page.items.is_empty() && !self.gave_up()
    }

    fn gave_up(&self) -> bool {
        self.fails >= 5 || self.dry >= MAX_DRY
    }

    /// What to say when recommendations stop.
    fn end_note(&self) -> &'static str {
        if self.fails > 0 { "Couldn't load more videos. Scroll up and back down to try again." } else { "No more new videos right now." }
    }

    /// Scrolled away from the end: coming back to it tries again.
    pub fn left_the_end(&mut self) {
        if self.gave_up() {
            (self.fails, self.dry, self.retry_at) = (0, 0, None);
        }
    }

    /// Where more comes from: the list's next page; for recommendations past the last one, the
    /// list from the top again (YouTube picks anew), then what's related to the videos in it.
    fn next_page(&mut self, kind: usize) -> Option<More> {
        if let Some(t) = &self.page.cont {
            return Some(More::Token(t.clone()));
        }
        // (a topic chip's list ends where YouTube's does)
        if kind != FEED_RECS || self.page_chip != 0 {
            return None;
        }
        if !self.past_end {
            self.past_end = true;
            return Some(More::Home);
        }
        let id = self.page.items.iter().find_map(|i| if let Item::Video(v) = i { (!v.short && !self.seeds.contains(&v.id)).then(|| v.id.clone()) } else { None });
        let Some(id) = id else {
            // every one was used: the end after all
            self.dry = MAX_DRY;
            return None;
        };
        self.seeds.insert(id.clone());
        Some(More::Related(id))
    }

    fn video_ids(&self) -> std::collections::HashSet<String> {
        self.page.items.iter().filter_map(|i| if let Item::Video(v) = i { Some(v.id.clone()) } else { None }).collect()
    }

    /// Adds the next page, without the videos already there; `fresh`: some of it will show
    /// (it's not all hidden by the settings). After a failure it's tried again a bit later.
    fn add_more(&mut self, kind: usize, r: Result<yt::Page, String>, fresh: bool) {
        self.retry_at = None;
        match r {
            Ok(p) => {
                self.fails = 0;
                self.dry = if fresh { 0 } else { self.dry + 1 };
                let ids = self.video_ids();
                self.page.items.extend(p.items.into_iter().filter(|i| !matches!(i, Item::Video(v) if ids.contains(&v.id))));
                // the same list again, or page after page of hidden videos: on to the next source
                let stuck = kind == FEED_RECS && !fresh && (self.past_end || self.dry >= 5);
                self.page.cont = p.cont.filter(|_| !stuck);
                if kind == FEED_SUBS {
                    newest_first(&mut self.page.items);
                }
            }
            Err(_) => {
                self.fails += 1;
                // the place in the list may have expired
                if self.fails >= 4 {
                    self.page.cont = None;
                }
                self.retry_at = Some(Instant::now() + Duration::from_secs(1 << self.fails.min(4)));
            }
        }
    }
}

/// Pages in a row with nothing new before recommendations stop.
const MAX_DRY: u32 = 12;

/// Where a feed's next videos come from.
#[derive(Debug, PartialEq)]
enum More {
    Token(String),
    Home,
    Related(String),
}

pub enum Msg {
    Search(u64, Result<yt::Page, String>),
    More(u64, Result<yt::Page, String>),
    Watch(String, Result<Watch, String>),
    Related(String, Result<yt::Page, String>),
    RelatedChip(String, usize, Result<yt::Page, String>),
    SearchChip(u64, Result<yt::Page, String>),
    /// a channel's About (its id)
    About(String, Result<yt::About, String>),
    Votes(String, Option<Votes>),
    Segments(String, Vec<Segment>),
    Comments(String, Result<Comments, String>, bool),
    /// a thread's replies: the first ones, or (true) the next ones
    Replies(String, usize, Result<Comments, String>, bool),
    Channel(u64, Result<Channel, String>),
    Playlist(u64, Result<Playlist, String>),
    Branding(String, Branding),
    /// (video, caption track url, lines)
    Transcript(String, String, Result<Vec<(f64, String)>, String>),
    ShortChannel(String, Option<String>),
    Suggest(String, Vec<String>),
    OpenChannel(Result<String, String>),
    Feed(FeedEvent),
    Dl(DlEvent),
    Imported(Result<Vec<(String, String)>, String>),
    SubInfo(String, String, String),
    /// (subscriptions feed?, more?, result)
    /// (these four start with the `account_turn` they were asked in)
    Account(u64, usize, bool, Result<yt::Page, String>),
    SignedIn(Result<(), String>),
    Tracking(String, Option<yt::Tracking>),
    Me(u64, Result<yt::Me, String>),
    MyChannels(u64, Result<Vec<ChannelItem>, String>),
    /// your account's own channels, to switch between
    Identities(u64, Result<Vec<yt::Me>, String>),
    /// a change to your account failed
    AccountError(String),
    /// your notifications (account turn, list and what to say when there are none)
    Notifications(u64, Result<(Vec<yt::Notification>, String), String>),
    Unseen(u64, Result<u32, String>),
    /// the "Save to" list for a video
    SaveOptions(String, Result<Vec<yt::SaveOption>, String>),
    /// (video, title, privacy, the new playlist's id)
    PlaylistCreated(String, String, String, Result<String, String>),
    /// a media key, headset button or Windows' media flyout
    Media(crate::media::Press),
}

/// The sleep timer: pause at a time, or when this video ends.
#[derive(Clone, Copy, PartialEq)]
pub enum Sleep {
    At(Instant),
    EndOfVideo,
}

pub enum Act {
    Play(Video, Option<f64>, Option<String>),
    Channel(String),
    ChannelUrl(String),
    Playlist(String),
    Search(String),
    Go(Page),
    Back,
    Forward,
    Download(Video, Format),
    /// stops a download and takes it off the list
    CancelDownload(u64),
    RetryDownload(u64),
    Undo,
    /// doesn't play the next video after all
    CancelNext,
    ToggleWatchLater(Video),
    /// a playlist in a random order, from this video of it
    Shuffle(Video, String),
    /// signed in: load your notifications
    Notifications,
    /// signed in: load the "Save to" list for a video
    SaveOptions(Video),
    /// (video, playlist id, its title, add)
    SaveTo(Video, String, String, bool),
    /// (video, title, privacy)
    CreatePlaylist(Video, String, String),
    /// plays after the current video (`true`: before the rest of the queue)
    Queue(Video, bool),
    /// a video, and whether to stop recommending its whole channel
    NotInterested(Video, bool),
    MarkWatched(String),
    Subscribe(ChannelItem),
    Unsubscribe(String),
    Copy(String),
    Browser(String),
    Seek(f64),
    /// open the transcript (a caption track's index, or usize::MAX for the usual one), or close it
    Transcript(Option<usize>),
    LoadComments(bool),
    MoreComments,
    Replies(usize),
    MoreReplies(usize),
    PlayNext,
    PlayPrevious,
    /// the video into its own always-on-top window, and back
    PopOut,
    PopIn,
    /// a live stream from its beginning (true) or at the live edge
    LiveFromStart(bool),
    ImportFile,
    ImportBrowser(&'static str),
    RefreshFeed,
    Theme(ThemePref),
    SignIn(&'static str),
    SignOut,
    /// uses another of your account's channels, by its page id (empty: the main one)
    SwitchChannel(String),
    RefreshAccount(usize),
    /// like (`Some(true)`), dislike or clear the rating of the playing video
    Rate(Option<bool>),
}

/// What a toast's Undo button brings back.
pub enum Undo {
    Subscription(ChannelItem),
    /// a Watch later video and its place in the list
    Later(Video, usize),
    History(Vec<store::HistoryEntry>, HashMap<String, (f64, f64)>),
}

pub struct DlJob {
    pub id: u64,
    pub video: Video,
    pub title: String,
    /// "4.2 MiB/s • 0:12 left"
    pub speed: String,
    pub cancel: tools::Cancel,
    pub format: Format,
    pub progress: f32,
    pub converting: bool,
    pub done: Option<PathBuf>,
    pub error: Option<String>,
}

pub struct App {
    pub ctx: egui::Context,
    pub pal: Pal,
    pub settings: Settings,
    pub lib: Library,
    pub feed: Feed,
    pub feed_progress: Option<(usize, usize)>,
    pub feed_unwatched: bool,
    pub settings_dirty: bool,
    /// how far Ctrl+wheel has turned toward the next zoom level
    zoom_wheel: f32,
    pub lib_dirty: bool,
    pub last_save: Instant,
    pub images: Images,
    pub pool: Pool,
    pub player: Option<Player>,
    pub player_error: Option<String>,
    pub page: Page,
    pub back: Vec<Page>,
    /// pages left with Back, for Forward
    pub forward: Vec<Page>,
    pub search_text: String,
    pub search_focus: bool,
    /// the page on screen and when it appeared (it fades in)
    pub page_key: String,
    pub page_since: f64,
    /// how far the page on screen has faded in (0..1)
    pub page_fade: f32,
    pub suggestions: Vec<String>,
    pub sugg_for: String,
    pub sugg_at: Instant,
    pub tx: Sender<Msg>,
    rx: Receiver<Msg>,
    pub wake: Wake,
    pub seq: u64,
    pub now: Option<Now>,
    pub fullscreen: bool,
    pub brand: HashMap<String, Option<Branding>>,
    /// when DeArrow was asked about the videos it hasn't answered for yet
    brand_since: HashMap<String, Instant>,
    /// DeArrow's requests, apart from the thumbnails' so neither waits for the other
    brand_pool: Pool,
    /// titles as capitalized (raw → shown), for the capitalization they were made with
    titles: (store::TitleFormat, HashMap<String, String>),
    /// channel names of Shorts that came without one (`None`: asked for, or not known)
    short_channels: HashMap<String, Option<String>>,
    pub downloads: Vec<DlJob>,
    pub toast: Option<(String, Instant)>,
    /// what the toast's Undo button does
    pub undo: Option<Undo>,
    /// the video ended and the next one starts in a few seconds (since when)
    pub up_next: Option<Instant>,
    /// what you asked to play next, in order: before the playlist and autoplay
    pub queue: Vec<Video>,
    pub sleep: Option<Sleep>,
    /// the related videos' column scrolls back to its top (where the transcript opened)
    pub related_to_top: bool,
    /// Shorts: the ones Up / Down go through (the shelf or grid the one playing came from),
    /// whether its comments are open beside it, and the wheel turned toward the next one
    pub shorts_seq: Vec<Video>,
    pub shorts_comments: bool,
    pub shorts_wheel: f32,
    /// signed in: the "Save to" list for a video (its id, your playlists)
    pub save_menu: Option<(String, Option<Result<Vec<yt::SaveOption>, String>>)>,
    /// the "New playlist" form: title, privacy
    pub new_playlist: (String, &'static str),
    /// signed in: your notifications, how many are new, and when that was asked
    pub notifications: Option<Result<(Vec<yt::Notification>, String), String>>,
    /// channels' About, by channel id (None while it loads)
    pub abouts: HashMap<String, Option<Result<yt::About, String>>>,
    pub unseen: u32,
    unseen_asked: Option<Instant>,
    /// the playlist plays in a random order / starts over at its end
    pub shuffle: bool,
    pub loop_list: bool,
    /// shuffle: the playlist's videos played since it was turned on, and the order's seed
    shuffle_played: std::collections::HashSet<String>,
    shuffle_seed: u64,
    /// the window's title as last set
    window_title: String,
    /// Home's "Continue watching" was closed (until the app is opened again)
    pub continue_closed: bool,
    /// the next video starts where the last one was (the mini player), instead of opening
    /// the watch page
    keep_page: bool,
    /// the sidebar over the page (the watch page, narrow windows)
    pub drawer: bool,
    /// the keyboard shortcuts are showing
    pub show_keys: bool,
    /// the suggestion picked with the arrow keys
    pub sugg_sel: Option<usize>,
    pub subs_filter: String,
    pub mouse_moved: Instant,
    pub last_mouse: egui::Pos2,
    /// speed before "R" reset (pressing R again goes back to it, like Video Speed Controller)
    pub speed_before_reset: Option<f64>,
    pub importing: bool,
    pub missing: Vec<&'static str>,
    pub sidebar_open: bool,
    pub on_top: bool,
    pub settings_section: usize,
    pub video_rect: Option<egui::Rect>,
    pub video_holes: Vec<egui::Rect>,
    /// full screen: the bars, to be drawn by mpv over the video (see-through), and where the
    /// video window starts (pixels); `overlay_video` while they are
    pub overlay_rects: Vec<egui::Rect>,
    /// the seek bar's preview popup in full screen, drawn by mpv on top of the bars
    pub seek_tip: Option<egui::Rect>,
    pub overlay_origin: [i32; 2],
    pub overlay_video: bool,
    /// the video's rounded corners: radius (points) at the top and the bottom, 0 for square
    pub video_round: [f32; 2],
    /// the corners to smooth, in pixels (see `place_video`), and how they look
    pub corners: Option<crate::watch::Corners>,
    /// the video's size in the last frame (pixels): no smoothing while it changes
    pub corner_size: [i32; 2],
    corner_parts: Vec<([i32; 4], Vec<u8>)>,
    /// "Most replayed" over the bottom of the video while the seek bar is hovered (a picture
    /// for mpv, placed in the video window)
    pub heat_overlay: Option<([i32; 4], Vec<u8>)>,
    /// where the comments start in the watch page's column
    pub comments_y: Option<f32>,
    /// the controls sit in the ambient glow: see-through, so it shows
    pub controls_in_glow: bool,
    /// this frame's backdrop tint (for soft edges painted in the page's own background)
    pub backdrop: Option<crate::look::Backdrop>,
    /// ambient mode: the glow shown (fading from `glow_from` to `glow_to`, keyed by what it's
    /// from, since `glow_since`)
    pub glow_key: String,
    pub glow_from: Option<std::sync::Arc<crate::images::Glow>>,
    pub glow_to: Option<std::sync::Arc<crate::images::Glow>>,
    pub glow_shown: Option<std::sync::Arc<crate::images::Glow>>,
    pub glow_since: f64,
    pub signed_in: bool,
    pub signing_in: bool,
    /// signed in: your name and picture
    pub me: Option<yt::Me>,
    /// your account's channels: the main one and any brand channels
    pub identities: Vec<yt::Me>,
    /// goes up when the account or channel changes: answers for the one before are dropped
    pub account_turn: u64,
    /// Home when signed in: 0 = recommended, 1 = subscriptions
    pub home_tab: usize,
    pub feeds: [AccountFeed; 4],
    /// History shows this app's own list instead of your YouTube history
    pub history_local: bool,
    /// the pop-out player window, when the video is in it
    pub popout: Option<crate::popout::Popout>,
    /// videos played this session, most recent last (so "next" never bounces back)
    pub played: Vec<String>,
    /// Previous / Next (media keys): what played before this one, and what you went back from
    pub prev_videos: Vec<(Video, Option<String>)>,
    pub next_videos: Vec<(Video, Option<String>)>,
    /// the playlist being played, kept while the next video's page loads
    pub playlist: Option<yt::WatchPlaylist>,
    pub prefetched: std::collections::HashSet<String>,
    /// the thumbnail under the mouse, since when
    pub hovering: Option<(String, Instant)>,
    pub warmed: bool,
    /// Windows' media controls, once the window is there (`None` after trying: unavailable)
    pub media: Option<crate::media::Media>,
    pub media_tried: bool,
}

/// What , and . do: alone they step a frame (mpv's command for it), with Shift (< and >) they
/// change the speed by this much. Shift is asked about first: a check for the plain key takes
/// the key with Shift held too.
fn comma_period(i: &mut egui::InputState) -> (Option<&'static str>, Option<f64>) {
    let (mut frame, mut quarter) = (None, None);
    for (key, step, d) in [(Key::Comma, "frame-back-step", -0.25), (Key::Period, "frame-step", 0.25)] {
        if i.consume_key(egui::Modifiers::SHIFT, key) {
            quarter = Some(d);
        } else if i.consume_key(egui::Modifiers::NONE, key) {
            frame = Some(step);
        }
    }
    (frame, quarter)
}

/// The speed shown in the video's corner: nothing at normal speed or with the overlay off.
pub fn speed_label(on: bool, speed: f64) -> String {
    if on && (speed - 1.0).abs() >= 0.005 { format!("{speed:.2}×") } else { String::new() }
}

/// Audio and video files the app plays (as the Downloads page lists them).
pub fn is_media_file(p: &std::path::Path) -> bool {
    let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    matches!(ext.as_str(), "mp3" | "m4a" | "opus" | "ogg" | "wav" | "flac" | "mp4" | "webm" | "mkv" | "mov")
}

/// For testing the crash log only: `YT_TEST_FAIL=freeze` stops the window for 8 s and `crash`
/// crashes the app, 8 s after start.
fn test_failure() {
    use std::sync::OnceLock;
    static AT: OnceLock<Option<(Instant, String)>> = OnceLock::new();
    static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let Some((at, what)) = AT.get_or_init(|| std::env::var("YT_TEST_FAIL").ok().map(|w| (Instant::now(), w))) else { return };
    if at.elapsed() < Duration::from_secs(8) || DONE.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    match what.as_str() {
        "freeze" => std::thread::sleep(Duration::from_secs(8)),
        "crash" => panic!("test crash"),
        _ => {}
    }
}

impl App {
    /// Loads a channel's About (every link, when it joined, its views) once.
    pub fn load_about(&mut self, id: &str, token: &str) {
        if token.is_empty() || matches!(self.abouts.get(id), Some(None | Some(Ok(_)))) {
            return;
        }
        self.abouts.insert(id.to_string(), None);
        let (id, token) = (id.to_string(), token.to_string());
        spawn(&self.tx, &self.wake, move || {
            let r = yt::channel_about(&token);
            Msg::About(id, r)
        });
    }
}

pub fn spawn(tx: &Sender<Msg>, wake: &Wake, f: impl FnOnce() -> Msg + Send + 'static) {
    let (tx, wake) = (tx.clone(), wake.clone());
    std::thread::spawn(move || {
        let _ = tx.send(f());
        wake();
    });
}

impl App {
    pub fn new(ctx: &egui::Context) -> App {
        theme::setup_fonts(ctx);
        theme::setup_style(ctx);
        let (tx, rx) = channel();
        let c2 = ctx.clone();
        let wake: Wake = Arc::new(move || c2.request_repaint());
        let pool = Pool::new(6);
        crate::images::prune_cache();
        let settings = store::load_settings();
        let mut lib = store::load_library();
        lib.history.retain(|h| yt::is_video_id(&h.video.id));
        let feed = store::load_feed();
        let mut app = App {
            ctx: ctx.clone(),
            pal: theme::pal(true),
            images: Images::new(ctx, pool.clone()),
            pool,
            settings,
            lib,
            feed,
            feed_progress: None,
            feed_unwatched: false,
            settings_dirty: false,
            zoom_wheel: 0.0,
            lib_dirty: false,
            last_save: Instant::now(),
            player: None,
            player_error: None,
            page: Page::Home,
            back: vec![],
            forward: vec![],
            search_text: String::new(),
            search_focus: false,
            page_key: String::new(),
            page_since: 0.0,
            page_fade: 1.0,
            suggestions: vec![],
            sugg_for: String::new(),
            sugg_at: Instant::now(),
            tx,
            rx,
            wake,
            seq: 0,
            now: None,
            fullscreen: false,
            brand: HashMap::new(),
            brand_since: HashMap::new(),
            brand_pool: Pool::new(6),
            titles: (store::TitleFormat::Off, HashMap::new()),
            short_channels: HashMap::new(),
            downloads: vec![],
            toast: None,
            undo: None,
            up_next: None,
            queue: vec![],
            sleep: None,
            related_to_top: false,
            shorts_seq: vec![],
            shorts_comments: false,
            shorts_wheel: 0.0,
            save_menu: None,
            new_playlist: (String::new(), "PRIVATE"),
            notifications: None,
            abouts: HashMap::new(),
            unseen: 0,
            unseen_asked: None,
            shuffle: false,
            loop_list: false,
            shuffle_played: Default::default(),
            shuffle_seed: 0,
            window_title: String::new(),
            continue_closed: false,
            keep_page: false,
            drawer: false,
            show_keys: false,
            sugg_sel: None,
            subs_filter: String::new(),
            mouse_moved: Instant::now(),
            last_mouse: egui::Pos2::ZERO,
            speed_before_reset: None,
            importing: false,
            missing: tools::missing(),
            sidebar_open: true,
            on_top: false,
            settings_section: 0,
            video_rect: None,
            video_holes: vec![],
            overlay_rects: vec![],
            seek_tip: None,
            overlay_origin: [0, 0],
            overlay_video: false,
            video_round: [0.0; 2],
            corners: None,
            corner_size: [0, 0],
            corner_parts: vec![],
            heat_overlay: None,
            comments_y: None,
            controls_in_glow: false,
            backdrop: None,
            glow_key: String::new(),
            glow_from: None,
            glow_to: None,
            glow_shown: None,
            glow_since: 0.0,
            signed_in: false,
            signing_in: false,
            me: None,
            identities: vec![],
            account_turn: 0,
            home_tab: 0,
            feeds: Default::default(),
            history_local: false,
            popout: None,
            played: vec![],
            prev_videos: vec![],
            next_videos: vec![],
            playlist: None,
            prefetched: Default::default(),
            hovering: None,
            warmed: false,
            media: None,
            media_tried: false,
        };
        crate::auth::load();
        crate::jsc::warm_up();
        app.signed_in = crate::auth::signed_in();
        if app.signed_in {
            // last session's Home, shown at once while the fresh one loads
            for k in [FEED_RECS, FEED_SUBS] {
                app.feeds[k].page.items = load_feed_cache(k).into_iter().map(Item::Video).collect();
            }
            newest_first(&mut app.feeds[FEED_SUBS].page.items);
            app.load_account_info();
        }
        app.apply_theme();
        if app.settings.always_on_top {
            app.set_on_top(true);
        }
        // refresh the feed if it's older than 20 minutes
        if !app.lib.subs.is_empty() && chrono::Utc::now().timestamp() - app.feed.updated > 20 * 60 {
            app.refresh_feed();
        }
        app.fill_missing_avatars();
        // command line: a YouTube link or search, `--page settings|subs|history|playlists`
        let args: Vec<String> = std::env::args().skip(1).collect();
        let mut i = 0;
        while i < args.len() {
            match args[i].as_str() {
                "--page" => {
                    i += 1;
                    let p = match args.get(i).map(String::as_str) {
                        Some("settings") => Some(Page::Settings),
                        Some("subs") => Some(Page::Subscriptions),
                        Some("history") => Some(Page::History(String::new())),
                        Some("playlists") => Some(Page::Playlists),
                        Some("later") => Some(Page::WatchLater),
                        Some("downloads") => Some(Page::Downloads),
                        _ => None,
                    };
                    if let Some(p) = p {
                        app.page = p;
                    }
                }
                "--search" => {
                    i += 1;
                    if let Some(q) = args.get(i).cloned() {
                        app.act(Act::Search(q));
                    }
                }
                "--section" => {
                    i += 1;
                    app.settings_section = args.get(i).and_then(|s| s.parse().ok()).unwrap_or(0);
                }
                // a video or audio file: plays it
                a if std::path::Path::new(a).is_file() => {
                    if let Ok(f) = std::path::absolute(a) {
                        app.play(Video::from_file(&f), None, None);
                    }
                }
                a if a.contains("youtu") => {
                    app.act(Act::Search(a.to_string()));
                }
                _ => {}
            }
            i += 1;
        }
        // testing only: open full screen with the controls and a toast pinned on screen
        if std::env::var_os("YT_TEST_FS").is_some() && app.now.is_some() {
            app.set_fullscreen(true);
            app.mouse_moved = Instant::now() + Duration::from_secs(60);
            app.toast = Some(("Toast over the video".into(), Instant::now() + Duration::from_secs(60)));
        }
        app
    }

    pub fn next_seq(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    pub fn apply_theme(&self) {
        self.ctx.set_theme(match self.settings.theme {
            ThemePref::Dark => egui::ThemePreference::Dark,
            ThemePref::Light => egui::ThemePreference::Light,
            ThemePref::System => egui::ThemePreference::System,
        });
    }

    pub fn toast(&mut self, s: impl Into<String>) {
        self.toast = Some((s.into(), Instant::now()));
        self.undo = None;
    }

    /// A toast with an Undo button.
    pub fn toast_undo(&mut self, s: impl Into<String>, undo: Undo) {
        self.toast(s);
        self.undo = Some(undo);
    }

    /// How long the toast on screen stays (seconds): longer with something to click.
    pub fn toast_secs(&self) -> f32 {
        if self.undo.is_some() { 7.0 } else { 3.0 }
    }

    pub fn set_sleep(&mut self, s: Option<Sleep>) {
        self.sleep = s;
        match s {
            Some(Sleep::At(at)) => {
                let mins = (at.saturating_duration_since(Instant::now()).as_secs_f64() / 60.0).round();
                self.toast(format!("Sleep timer: pausing in {mins:.0} minutes"));
                let wake = self.wake.clone();
                std::thread::spawn(move || {
                    // (a minimized window draws nothing that would wake us up)
                    std::thread::sleep(at.saturating_duration_since(Instant::now()) + Duration::from_millis(50));
                    wake();
                });
            }
            Some(Sleep::EndOfVideo) => self.toast("Sleep timer: pausing at the end of this video"),
            None => self.toast("Sleep timer off"),
        }
    }

    /// Opens the transcript of what's playing (or switches its language), or closes it.
    fn open_transcript(&mut self, track: Option<usize>) {
        let Some(track) = track else {
            if let Some(n) = &mut self.now {
                n.transcript = None;
            }
            return;
        };
        let Some(id) = self.now.as_ref().map(|n| n.video.id.clone()) else { return };
        let mut tracks = self.player.as_ref().map(|p| p.snapshot(|s| if s.video_id == id { s.all_subs.clone() } else { vec![] })).unwrap_or_default();
        if tracks.is_empty() {
            tracks = crate::streams::caption_tracks(&id);
        }
        let Some(n) = &mut self.now else { return };
        let search = n.transcript.take().map(|t| t.search).unwrap_or_default();
        if tracks.is_empty() {
            n.transcript = Some(Transcript { lines: Some(Err("This video has no captions to make a transcript from.".into())), search, ..Default::default() });
            return;
        }
        let i = if track < tracks.len() { track } else { crate::player::pick_sub(&tracks).unwrap_or(0) };
        let url = tracks[i].2.clone();
        n.transcript = Some(Transcript { tracks, track: i, search, ..Default::default() });
        self.related_to_top = true;
        let (tx, wake) = (self.tx.clone(), self.wake.clone());
        std::thread::spawn(move || {
            let r = crate::streams::transcript(&url);
            let _ = tx.send(Msg::Transcript(id, url, r));
            wake();
        });
    }

    /// Plays the playlist in a random order: each video once, then (looping) a new round.
    pub fn set_shuffle(&mut self, on: bool) {
        self.shuffle = on;
        self.shuffle_played.clear();
        if let Some(n) = &self.now {
            self.shuffle_played.insert(n.video.id.clone());
        }
        self.shuffle_seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64);
    }

    pub fn set_on_top(&mut self, on: bool) {
        self.on_top = on;
        self.ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(if on { egui::WindowLevel::AlwaysOnTop } else { egui::WindowLevel::Normal }));
    }

    // ------------------------------------------------------------------ DeArrow

    /// Title to show for a video: DeArrow's when there is one (and it's turned on), capitalized
    /// as the settings say.
    pub fn title_of<'a>(&mut self, v: &'a Video) -> std::borrow::Cow<'a, str> {
        if !v.on_youtube() {
            return std::borrow::Cow::Borrowed(&v.title);
        }
        let custom = if self.settings.dearrow_titles { self.brand_of(&v.id).flatten().and_then(|b| b.title.clone()) } else { None };
        let how = self.settings.title_format;
        if custom.is_none() && how == store::TitleFormat::Off {
            return std::borrow::Cow::Borrowed(&v.title);
        }
        let raw = custom.as_deref().unwrap_or(&v.title);
        if self.titles.0 != how {
            self.titles = (how, HashMap::new());
        }
        if let Some(t) = self.titles.1.get(raw) {
            return std::borrow::Cow::Owned(t.clone());
        }
        let t = crate::titlefmt::format(raw, how);
        if self.titles.1.len() > 5000 {
            self.titles.1.clear();
        }
        self.titles.1.insert(raw.to_string(), t.clone());
        std::borrow::Cow::Owned(t)
    }

    /// The thumbnails to try for a video, best first, as DeArrow picks them: the frame the
    /// community chose; or, if nobody chose one, a frame from the video (from DeArrow's
    /// thumbnail server if it has made that one, else one YouTube took itself); and YouTube's
    /// thumbnail last. Empty while DeArrow is being asked (briefly: the clickbait thumbnail
    /// isn't flashed first).
    pub fn thumb_choices(&mut self, v: &Video) -> Vec<String> {
        let original = v.thumb_url();
        if !self.settings.dearrow_thumbs || !v.on_youtube() {
            return vec![original];
        }
        let b = match self.brand_of(&v.id) {
            Some(Some(b)) => b.clone(),
            Some(None) => {
                let waited = self.brand_since.get(&v.id).is_some_and(|t| t.elapsed() > Duration::from_millis(1500));
                return if waited { vec![original] } else { vec![] };
            }
            None => return vec![original],
        };
        let dur = b.duration.unwrap_or_else(|| v.duration_secs());
        if let Some(t) = b.thumb_time {
            let at = if dur > 0.0 { t / dur } else { 0.5 };
            return vec![ext::dearrow_thumb_url(&v.id, t, false), ext::youtube_frame_url(&v.id, at), original];
        }
        if b.thumb_original || !self.settings.dearrow_frames || v.live || v.short {
            return vec![original];
        }
        let frame = ext::youtube_frame_url(&v.id, b.random_time);
        if dur > 0.0 { vec![ext::dearrow_thumb_url(&v.id, b.random_time * dur, true), frame, original] } else { vec![frame, original] }
    }

    /// The video's channel name. YouTube lists Shorts without it, so theirs is looked up (once,
    /// when first shown).
    pub fn channel_of(&mut self, v: &Video) -> String {
        if !v.channel.is_empty() || !v.short {
            return v.channel.clone();
        }
        if let Some(known) = self.short_channels.get(&v.id) {
            return known.clone().unwrap_or_default();
        }
        self.short_channels.insert(v.id.clone(), None);
        let (id, tx, wake) = (v.id.clone(), self.tx.clone(), self.wake.clone());
        self.pool.push(move || {
            let name = yt::channel_name(&id);
            let _ = tx.send(Msg::ShortChannel(id, name));
            wake();
        });
        String::new()
    }

    fn brand_of(&mut self, id: &str) -> Option<Option<&Branding>> {
        if !self.settings.dearrow_titles && !self.settings.dearrow_thumbs || id.starts_with("local-") {
            return None;
        }
        if !self.brand.contains_key(id) {
            self.brand.insert(id.to_string(), None);
            self.brand_since.insert(id.to_string(), Instant::now());
            let (id, tx, wake) = (id.to_string(), self.tx.clone(), self.wake.clone());
            self.brand_pool.push(move || {
                let b = ext::branding(&id);
                let _ = tx.send(Msg::Branding(id, b));
                wake();
            });
        }
        self.brand.get(id).map(|b| b.as_ref())
    }

    // ------------------------------------------------------------------ filters (Unhook)

    pub fn show_video(&self, v: &Video, feed: bool) -> bool {
        if self.lib.hidden.contains(&v.id) {
            return false;
        }
        if self.settings.hide_shorts && v.short {
            return false;
        }
        if self.settings.hide_live && v.live {
            return false;
        }
        if feed && (self.settings.hide_watched || self.feed_unwatched) && self.lib.watched(&v.id) {
            return false;
        }
        true
    }

    pub fn show_item(&self, i: &Item) -> bool {
        match i {
            Item::Video(v) => self.show_video(v, false),
            Item::Playlist(p) => !(p.mix && self.settings.hide_mixes),
            Item::Channel(_) => true,
        }
    }

    // ------------------------------------------------------------------ navigation

    pub fn go(&mut self, page: Page) {
        if matches!(self.page, Page::Watch) && matches!(page, Page::Watch) {
            return;
        }
        let old = std::mem::replace(&mut self.page, page);
        if matches!(old, Page::Watch) {
            self.keep_home();
        }
        // re-opening the same simple page doesn't stack up history
        let simple = matches!(old, Page::Home | Page::WatchLater | Page::Subscriptions | Page::Downloads | Page::Settings | Page::History(_) | Page::Playlists);
        if !(simple && old.same_kind(&self.page)) {
            self.forward.clear();
            self.back.push(old);
            if self.back.len() > 40 {
                self.back.remove(0);
            }
        }
        if !matches!(self.page, Page::Watch) {
            self.leave_watch();
        }
        self.sync_search_text();
    }

    /// Back on Home from a video or with Back/Forward: its feed is as you left it.
    fn keep_home(&mut self) {
        if matches!(self.page, Page::Home) {
            if let Some(f) = self.feeds.get_mut(self.home_tab) {
                f.keep_place();
            }
        }
    }

    /// The search box shows the query of the search page on screen, and is empty elsewhere
    /// (not a stale query or a pasted link), unless you're typing in it.
    fn sync_search_text(&mut self) {
        if self.search_focus_active() {
            return;
        }
        self.search_text = match &self.page {
            Page::Search(s) => s.query.clone(),
            _ => String::new(),
        };
    }

    pub fn go_back(&mut self) {
        if self.fullscreen {
            self.set_fullscreen(false);
            return;
        }
        let Some(mut p) = self.back.pop() else {
            if !matches!(self.page, Page::Home) {
                self.page = Page::Home;
                self.keep_home();
                self.leave_watch();
            }
            return;
        };
        // a page whose answer arrived while it was in the back stack: load it again
        match &mut p {
            Page::Search(s) if s.page.items.is_empty() && s.error.is_none() => {
                s.loading = false;
            }
            Page::Channel(c) if c.data.is_none() => c.loading = false,
            Page::Playlist(c) if c.data.is_none() => c.loading = false,
            Page::Watch if self.now.is_none() => p = Page::Home,
            _ => {}
        }
        let left = std::mem::replace(&mut self.page, p);
        self.keep_home();
        self.forward.push(left);
        if self.forward.len() > 40 {
            self.forward.remove(0);
        }
        if !matches!(self.page, Page::Watch) {
            self.leave_watch();
        }
        self.sync_search_text();
    }

    pub fn go_forward(&mut self) {
        let Some(mut p) = self.forward.pop() else { return };
        match &mut p {
            Page::Search(s) if s.page.items.is_empty() && s.error.is_none() => s.loading = false,
            Page::Channel(c) if c.data.is_none() => c.loading = false,
            Page::Playlist(c) if c.data.is_none() => c.loading = false,
            Page::Watch if self.now.is_none() => p = Page::Home,
            _ => {}
        }
        let left = std::mem::replace(&mut self.page, p);
        self.keep_home();
        self.back.push(left);
        if !matches!(self.page, Page::Watch) {
            self.leave_watch();
        }
        self.sync_search_text();
    }

    fn leave_watch(&mut self) {
        if self.fullscreen {
            self.set_fullscreen(false);
        }
        if !self.settings.miniplayer {
            if let Some(p) = &self.player {
                p.set("pause", json!(true));
            }
        }
    }

    pub fn set_fullscreen(&mut self, on: bool) {
        if on {
            self.pop_in();
        }
        self.fullscreen = on;
        self.ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
        // keep mpv's corner text (speed) below our full-screen title bar
        if let Some(p) = &self.player {
            p.set("osd-margin-y", json!(if on { 66 } else { 12 }));
        }
        self.mouse_moved = Instant::now();
    }

    /// Moves the video into the always-on-top pop-out window.
    pub fn pop_out(&mut self) {
        if self.popout.is_some() {
            return;
        }
        if self.fullscreen {
            self.set_fullscreen(false);
        }
        let main = backend::HWND.load(std::sync::atomic::Ordering::Relaxed);
        let Some(p) = &self.player else { return };
        self.popout = crate::popout::Popout::open(p.host(), main, self.settings.popout_rect, self.wake.clone());
        backend::SHOW_ALL.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Puts the video back into the app.
    pub fn pop_in(&mut self) {
        if let Some(po) = self.popout.take() {
            po.close();
        }
        if let Some(p) = &mut self.player {
            p.replace_next();
        }
    }

    /// Plays the current live stream from its beginning, or at the live edge.
    pub fn live_mode(&mut self, from_start: bool, start: f64) {
        let Some(id) = self.now.as_ref().map(|n| n.video.id.clone()) else { return };
        let fmt = self.settings.ytdl_format();
        let mut pref = self.settings.stream_pref();
        pref.live_from_start = from_start;
        let opts = self.player_opts();
        let wake = self.wake.clone();
        if let Some(p) = &mut self.player {
            let segs = p.snapshot(|s| s.segments.clone());
            if let Err(e) = p.load(&id, None, start, &fmt, pref, &opts, segs, wake) {
                self.player_error = Some(e);
            }
            p.osd(if from_start { "From the start" } else { "Live" });
        }
    }

    pub fn close_video(&mut self) {
        self.pop_in();
        self.save_position();
        if let Some(p) = &mut self.player {
            p.stop();
            p.shut_down();
        }
        self.now = None;
        if matches!(self.page, Page::Watch) {
            self.go_back();
        }
    }

    /// Tells Windows' media controls what's playing, every frame (they're cheap when nothing changed).
    fn sync_media(&mut self) {
        if !self.media_tried {
            let hwnd = backend::HWND.load(std::sync::atomic::Ordering::Relaxed);
            if hwnd == 0 {
                return;
            }
            self.media_tried = true;
            self.media = crate::media::Media::new(hwnd, self.tx.clone(), self.wake.clone());
        }
        let Some(media) = &mut self.media else { return };
        let Some(now) = &self.now else {
            media.sync(None, false, 0.0, 0.0);
            return;
        };
        let (playing, pos, len) = self.player.as_ref().map_or((false, 0.0, 0.0), |p| p.snapshot(|s| (!s.paused && !s.loading, s.time, s.duration)));
        let title = now.watch.as_ref().map(|w| w.video.title.as_str()).filter(|t| !t.is_empty()).unwrap_or(&now.video.title);
        let channel = now.watch.as_ref().map(|w| w.video.channel.as_str()).filter(|c| !c.is_empty()).unwrap_or(&now.video.channel);
        let len = if len > 0.0 { len } else { now.video.duration_secs() };
        media.sync(Some((&now.video.id, title, channel)), playing, pos, len);
    }

    /// Like a music player: back to the start, or from near it, the video before (the one
    /// before in the playlist, else the one you watched before).
    /// A Short plays in YouTube's Shorts player (a tall video, its buttons beside it).
    pub fn short_playing(&self) -> bool {
        self.now.as_ref().is_some_and(|n| n.video.short && n.video.on_youtube() && n.video.file.is_none())
    }

    /// The Short before (`dir` < 0) or after the one playing: in the shelf it came from, then
    /// the related Shorts.
    pub fn short_at(&self, dir: i32) -> Option<Video> {
        let now = self.now.as_ref()?;
        let pos = self.shorts_seq.iter().position(|v| v.id == now.video.id);
        if let Some(i) = pos {
            let j = i as i64 + dir as i64;
            if j >= 0 {
                if let Some(v) = self.shorts_seq.get(j as usize) {
                    return Some(v.clone());
                }
            }
        }
        if dir < 0 {
            return self.prev_videos.last().filter(|(v, _)| v.short).map(|(v, _)| v.clone());
        }
        let seen: std::collections::HashSet<&str> = self.shorts_seq.iter().map(|v| v.id.as_str()).collect();
        now.watch.as_ref()?.related.items.iter().find_map(|i| match i {
            Item::Video(v) if v.short && v.id != now.video.id && !seen.contains(v.id.as_str()) => Some(v.clone()),
            _ => None,
        })
    }

    /// Goes to the next (`dir` 1) or previous (-1) Short.
    pub fn step_short(&mut self, dir: i32) {
        let Some(v) = self.short_at(dir) else { return };
        // (one found among the related ones joins the list, so Up comes back to this one)
        if let Some(cur) = self.now.as_ref().map(|n| n.video.clone()) {
            if !self.shorts_seq.iter().any(|x| x.id == v.id) {
                if !self.shorts_seq.iter().any(|x| x.id == cur.id) {
                    self.shorts_seq.push(cur);
                }
                self.shorts_seq.push(v.clone());
            }
        }
        self.play(v, None, None);
    }

    fn play_previous(&mut self) {
        let Some(now) = &self.now else { return };
        let t = self.player.as_ref().map_or(0.0, |p| p.snapshot(|s| s.time));
        // (shuffled, the video before is the one that played before)
        let in_list = self.playlist.as_ref().filter(|p| !self.shuffle && now.list.as_ref() == Some(&p.id)).and_then(|pl| {
            let i = pl.videos.iter().position(|v| v.id == now.video.id)?;
            Some((i.checked_sub(1).map(|j| pl.videos[j].clone()), pl.id.clone()))
        });
        let prev = match in_list {
            Some((v, list)) => v.map(|v| (v, Some(list))),
            None => self.prev_videos.last().cloned(),
        };
        match prev.filter(|_| t < 5.0) {
            Some((v, list)) => {
                if self.prev_videos.last().is_some_and(|(b, _)| b.id == v.id) {
                    self.prev_videos.pop();
                }
                self.step_to(v, list, false);
            }
            None => {
                if let Some(p) = &self.player {
                    p.seek_to(0.0);
                }
            }
        }
    }

    /// Plays `v` as a step back (`forward` false) or forward through what you watched,
    /// keeping the other direction's history.
    fn step_to(&mut self, v: Video, list: Option<String>, forward: bool) {
        let Some(cur) = self.now.as_ref().map(|n| (n.video.clone(), n.list.clone())) else { return };
        let (mut back, mut fwd) = (std::mem::take(&mut self.prev_videos), std::mem::take(&mut self.next_videos));
        self.play(v, Some(0.0), list);
        if forward {
            back.push(cur);
        } else {
            fwd.push(cur);
        }
        self.prev_videos = back;
        self.next_videos = fwd;
    }

    /// A media key, headset button or Windows' media flyout.
    fn media_press(&mut self, press: crate::media::Press) {
        use crate::media::Press;
        if self.now.is_none() {
            return;
        }
        match press {
            Press::Next => self.act(Act::PlayNext),
            Press::Previous => self.act(Act::PlayPrevious),
            _ => {
                let Some(p) = &self.player else { return };
                match press {
                    Press::Toggle => p.toggle_pause(),
                    Press::Play => p.set("pause", json!(false)),
                    Press::Pause => p.set("pause", json!(true)),
                    Press::SeekTo(t) => p.seek_to(t),
                    Press::SeekBy(d) => p.seek_by(d),
                    Press::Next | Press::Previous => {}
                }
            }
        }
    }

    // ------------------------------------------------------------------ requests

    pub fn ensure_loaded(&mut self) {
        let mut want: Option<Box<dyn FnOnce(&mut App)>> = None;
        match &mut self.page {
            Page::Search(s) if !s.loading && s.page.items.is_empty() && s.error.is_none() => {
                s.loading = true;
                let (q, f) = (s.query.clone(), s.filter);
                want = Some(Box::new(move |app: &mut App| {
                    let seq = app.next_seq();
                    if let Page::Search(s) = &mut app.page {
                        s.seq = seq;
                    }
                    spawn(&app.tx, &app.wake, move || Msg::Search(seq, yt::search(&q, f)));
                }));
            }
            Page::Channel(c) if !c.loading && c.data.is_none() && c.error.is_none() => {
                c.loading = true;
                let (id, tab) = (c.id.clone(), c.tab);
                want = Some(Box::new(move |app: &mut App| {
                    let seq = app.next_seq();
                    if let Page::Channel(c) = &mut app.page {
                        c.seq = seq;
                    }
                    spawn(&app.tx, &app.wake, move || Msg::Channel(seq, yt::channel(&id, tab)));
                }));
            }
            Page::Playlist(p) if !p.loading && p.data.is_none() && p.error.is_none() => {
                p.loading = true;
                let id = p.id.clone();
                want = Some(Box::new(move |app: &mut App| {
                    let seq = app.next_seq();
                    if let Page::Playlist(p) = &mut app.page {
                        p.seq = seq;
                    }
                    spawn(&app.tx, &app.wake, move || Msg::Playlist(seq, yt::playlist(&id)));
                }));
            }
            _ => {}
        }
        if let Some(f) = want {
            f(self);
        }
    }

    /// Shows the related videos of one of their chips ("From <channel>", "Related"…).
    pub fn related_chip(&mut self, chip: usize) {
        let Some(now) = &mut self.now else { return };
        let Some(w) = &mut now.watch else { return };
        if chip == now.related_chip {
            return;
        }
        if now.related_chip == 0 {
            now.related_all = Some(w.related.clone());
        }
        now.related_chip = chip;
        let token = w.related.chips.get(chip).and_then(|c| c.token.clone());
        match token {
            Some(t) if chip > 0 => {
                w.related.items.clear();
                w.related.cont = None;
                now.related_loading = true;
                let id = now.video.id.clone();
                spawn(&self.tx, &self.wake, move || Msg::RelatedChip(id, chip, yt::more("next", &t)));
            }
            _ => {
                now.related_loading = false;
                if let Some(all) = now.related_all.take() {
                    w.related = all;
                }
            }
        }
    }

    pub fn load_more_related(&mut self) {
        let Some(now) = &mut self.now else { return };
        if now.related_loading {
            return;
        }
        let Some(token) = now.watch.as_ref().and_then(|w| w.related.cont.clone()) else { return };
        now.related_loading = true;
        let id = now.video.id.clone();
        spawn(&self.tx, &self.wake, move || Msg::Related(id, yt::more("next", &token)));
    }

    pub fn refresh_feed(&mut self) {
        if self.feed_progress.is_some() || self.lib.subs.is_empty() {
            return;
        }
        self.feed_progress = Some((0, self.lib.subs.len()));
        let (tx, wake) = (self.tx.clone(), self.wake.clone());
        let (ftx, frx) = channel();
        feed::refresh(self.lib.subs.clone(), ftx, move || wake());
        std::thread::spawn(move || {
            while let Ok(e) = frx.recv() {
                let _ = tx.send(Msg::Feed(e));
            }
        });
    }

    /// Channels imported without a picture get theirs from the channel page.
    fn fill_missing_avatars(&mut self) {
        let need: Vec<String> = self.lib.subs.iter().filter(|s| s.avatar.is_empty()).map(|s| s.id.clone()).take(400).collect();
        if need.is_empty() {
            return;
        }
        let (tx, wake) = (self.tx.clone(), self.wake.clone());
        for id in need {
            let (tx, wake) = (tx.clone(), wake.clone());
            self.pool.push(move || {
                if let Ok(c) = yt::channel(&id, ChannelTab::Videos) {
                    let _ = tx.send(Msg::SubInfo(id, c.info.name, c.info.avatar));
                    wake();
                }
            });
        }
    }

    // ------------------------------------------------------------------ playback

    fn player_opts(&self) -> Options {
        let speed = if self.settings.remember_speed { self.settings.last_speed } else { self.settings.default_speed };
        Options { captions: self.settings.captions, volume: self.settings.volume, speed, hwdec: self.settings.hwdec, screenshot_dir: self.settings.screenshots() }
    }

    /// Looks up a video's streams ahead of time (hovered thumbnails, the next video), so it
    /// starts instantly when clicked.
    pub fn prefetch(&mut self, id: &str) {
        if self.prefetched.len() > 400 {
            self.prefetched.clear();
        }
        // only thumbnails the pointer rests on: sweeping across a grid looked up every video
        // passed over, and that much traffic gets a connection YouTube's "are you a bot" check
        match &self.hovering {
            Some((h, since)) if h == id => {
                if since.elapsed() > Duration::from_millis(150) && self.prefetched.insert(id.to_string()) {
                    crate::streams::prefetch(id, None);
                }
                // resting longer: get it fully ready (yt-dlp too, when needed)
                if since.elapsed() > Duration::from_millis(1000) && self.prefetched.insert(format!("{id}+")) {
                    crate::streams::prefetch(id, Some(&self.settings.ytdl_format()));
                }
                if self.prefetched.contains(&format!("{id}+")) {
                    return;
                }
                self.ctx.request_repaint_after(Duration::from_millis(300));
            }
            _ => {
                self.hovering = Some((id.to_string(), Instant::now()));
                self.ctx.request_repaint_after(Duration::from_millis(300));
            }
        }
    }

    /// Who you are, your subscriptions, and the channels you can switch to.
    fn load_account_info(&self) {
        let turn = self.account_turn;
        spawn(&self.tx, &self.wake, move || Msg::Me(turn, yt::me()));
        // your subscriptions, for the sidebar and the subscription feed
        spawn(&self.tx, &self.wake, move || Msg::MyChannels(turn, yt::my_channels()));
        spawn(&self.tx, &self.wake, move || Msg::Identities(turn, yt::identities()));
    }

    /// Forgets what was loaded for the account or channel used until now.
    fn clear_account(&mut self) {
        self.account_turn += 1;
        self.me = None;
        self.feeds = Default::default();
        self.notifications = None;
        self.unseen = 0;
        self.unseen_asked = None;
        for k in [FEED_RECS, FEED_SUBS] {
            let _ = std::fs::remove_file(feed_cache_path(k));
        }
        // the video playing was reported to the other one's history
        if let Some(now) = &mut self.now {
            now.tracking = None;
        }
    }

    /// Loads (or refreshes) a feed from your account.
    pub fn load_account_feed(&mut self, kind: usize, more: bool) {
        if !self.signed_in {
            return;
        }
        let f = &mut self.feeds[kind];
        if f.loading || (more && f.more_loading) {
            return;
        }
        if more {
            if !f.has_more(kind) {
                return;
            }
            if let Some(wait) = f.retry_at.and_then(|t| t.checked_duration_since(Instant::now())).filter(|w| !w.is_zero()) {
                self.ctx.request_repaint_after(wait);
                return;
            }
        }
        let next = if more {
            let Some(n) = f.next_page(kind) else {
                let note = f.end_note();
                self.toast(note);
                return;
            };
            Some(n)
        } else {
            f.first_page()
        };
        if more {
            f.more_loading = true;
        } else {
            f.loading = true;
            f.loading_chip = f.chip;
            f.error = None;
        }
        let turn = self.account_turn;
        spawn(&self.tx, &self.wake, move || {
            let r = match next {
                Some(More::Token(t)) => yt::more("browse", &t),
                Some(More::Home) => yt::home(),
                Some(More::Related(id)) => yt::related(&id),
                None => match kind {
                    FEED_SUBS => yt::subscriptions_feed(),
                    FEED_HISTORY => yt::history_feed(),
                    FEED_PLAYLISTS => yt::my_playlists(),
                    _ => yt::home(),
                },
            };
            Msg::Account(turn, kind, more, r)
        });
    }

    /// Runs a change to your YouTube account in the background; tells you if it failed.
    fn account_change(&self, f: impl FnOnce() -> Result<(), String> + Send + 'static) {
        let (tx, wake) = (self.tx.clone(), self.wake.clone());
        std::thread::spawn(move || {
            if let Err(e) = f() {
                let _ = tx.send(Msg::AccountError(e));
                wake();
            }
        });
    }

    /// Reports how far you got to YouTube's watch history (signed in).
    fn report_watch_time(&mut self) {
        let cur = self.player.as_ref().map(|p| p.snapshot(|s| (s.video_id.clone(), s.time)));
        let Some(now) = &mut self.now else { return };
        if let Some((id, t)) = cur.filter(|(id, _)| *id == now.video.id) {
            let _ = id;
            now.max_time = now.max_time.max(t);
        }
        let Some(t) = now.tracking.clone() else { return };
        let upto = now.max_time;
        now.last_track_ping = Instant::now();
        if upto > 1.0 {
            std::thread::spawn(move || t.watched(upto));
        }
    }

    fn segment_actions(&self, segs: &[Segment]) -> Vec<(Segment, SegAction)> {
        segs.iter().map(|s| (s.clone(), self.settings.sb_action(s.category))).filter(|(_, a)| *a != SegAction::Off).collect()
    }

    pub fn play(&mut self, video: Video, start: Option<f64>, list: Option<String>) {
        if !video.on_youtube() && video.file.is_none() {
            return;
        }
        if let Some(n) = self.now.as_ref().filter(|n| n.video.id != video.id) {
            self.prev_videos.push((n.video.clone(), n.list.clone()));
            if self.prev_videos.len() > 100 {
                self.prev_videos.remove(0);
            }
        }
        self.next_videos.clear();
        self.save_position();
        self.report_watch_time();
        let id = video.id.clone();
        self.queue.retain(|q| q.id != id);
        self.played.retain(|p| *p != id);
        self.played.push(id.clone());
        if self.shuffle && list.is_some() && self.playlist.as_ref().map(|p| &p.id) == list.as_ref() {
            let n = self.playlist.as_ref().map_or(0, |p| p.videos.len());
            // looping: every video had its turn, a new round starts
            if self.loop_list && self.shuffle_played.len() + 1 >= n {
                self.shuffle_played.clear();
            }
            self.shuffle_played.insert(id.clone());
        }
        if self.played.len() > 200 {
            self.played.remove(0);
        }
        self.up_next = None;
        if !matches!(self.page, Page::Watch) && !(self.keep_page && self.settings.miniplayer) {
            self.go(Page::Watch);
        }
        // resume where you left off
        let start = start.unwrap_or_else(|| {
            if !self.settings.resume {
                return 0.0;
            }
            match self.lib.positions.get(&id) {
                Some((pos, dur)) if *pos > 10.0 && (*dur <= 0.0 || pos / dur < 0.95) => (pos - 2.0).max(0.0),
                _ => 0.0,
            }
        });
        let same_list = self.now.as_ref().and_then(|n| n.list.clone());
        let list = list.or(same_list.filter(|_| self.playlist.as_ref().is_some_and(|p| p.videos.iter().any(|v| v.id == id))));
        if self.playlist.as_ref().map(|p| Some(&p.id)) != Some(list.as_ref()) {
            self.playlist = None;
        }
        self.now = Some(Now {
            video: video.clone(),
            watch: None,
            watch_error: None,
            votes: None,
            segments: vec![],
            comments: None,
            comments_loading: false,
            comments_newest: false,
            replies: HashMap::new(),
            replies_more: Default::default(),
            desc_open: false,
            transcript: None,
            related_loading: false,
            related_chip: 0,
            related_all: None,
            list: list.clone(),
            ended_seen: 0,
            last_pos_save: Instant::now(),
            tracking: None,
            last_track_ping: Instant::now(),
            max_time: 0.0,
            liked: None,
        });
        if video.on_youtube() {
            self.lib.add_history(&video);
        }
        self.lib_dirty = true;

        // the player
        let hwnd = backend::HWND.load(std::sync::atomic::Ordering::Relaxed);
        if self.player.is_none() && hwnd != 0 {
            self.player = Some(Player::new(hwnd));
        }
        let fmt = self.settings.ytdl_format();
        let pref = self.settings.stream_pref();
        let opts = self.player_opts();
        let wake = self.wake.clone();
        if let Some(p) = &mut self.player {
            match p.load(&id, video.file.as_deref(), start, &fmt, pref, &opts, vec![], wake) {
                Ok(()) => {
                    self.player_error = None;
                    // (Shorts loop, as on YouTube)
                    p.set("loop-file", json!(if self.settings.loop_video || video.short { "inf" } else { "no" }));
                    p.set("sid", json!(if self.settings.captions { "auto" } else { "no" }));
                    let sp = p.snapshot(|s| s.speed);
                    p.set("osd-msg1", json!(speed_label(self.settings.speed_overlay, sp)));
                }
                Err(e) => self.player_error = Some(e),
            }
        }

        if !video.on_youtube() {
            return;
        }
        // page data, dislikes, SponsorBlock segments
        let (tx, wake) = (self.tx.clone(), self.wake.clone());
        let (i1, l1) = (id.clone(), list.clone());
        spawn(&tx, &wake, move || Msg::Watch(i1.clone(), yt::watch(&i1, l1.as_deref())));
        if self.settings.dislikes {
            let i2 = id.clone();
            spawn(&tx, &wake, move || Msg::Votes(i2.clone(), ext::votes(&i2)));
        }
        if self.settings.sponsorblock {
            let i3 = id.clone();
            spawn(&tx, &wake, move || Msg::Segments(i3.clone(), ext::segments(&i3)));
        }
        if self.signed_in && self.settings.yt_history {
            let i4 = id.clone();
            spawn(&tx, &wake, move || {
                let t = yt::tracking(&i4);
                if let Some(t) = &t {
                    t.started();
                }
                Msg::Tracking(i4.clone(), t)
            });
        }
    }

    pub fn save_position(&mut self) {
        let Some(now) = &self.now else { return };
        let Some(p) = &self.player else { return };
        let (id, t, d) = p.snapshot(|s| (s.video_id.clone(), s.time, s.duration));
        if id == now.video.id && t > 0.0 {
            let d = if d > 0.0 { d } else { now.video.duration_secs() };
            self.lib.positions.insert(id, (t, d));
            self.lib_dirty = true;
        }
    }

    pub fn reload_current(&mut self) {
        let Some(now) = &self.now else { return };
        let t = self.player.as_ref().map(|p| p.snapshot(|s| s.resume_at())).unwrap_or(0.0);
        let (v, list) = (now.video.clone(), now.list.clone());
        let segs = now.segments.clone();
        self.play(v, Some(t), list);
        if let Some(n) = &mut self.now {
            n.segments = segs.clone();
        }
        let acts = self.segment_actions(&segs);
        if let Some(p) = &self.player {
            p.set_segments(acts);
        }
    }

    /// What plays after this one: the next video of the playlist, else YouTube's own
    /// autoplay pick (personal when signed in), else the first related video. Never one you
    /// played recently, so "next" can't bounce between two videos.
    pub fn next_video(&self) -> Option<(Video, Option<String>)> {
        let now = self.now.as_ref()?;
        if let Some((v, list)) = self.next_videos.last() {
            return Some((v.clone(), list.clone()));
        }
        if let Some(v) = self.queue.first() {
            return Some((v.clone(), None));
        }
        if let Some(pl) = self.playlist.as_ref().filter(|p| now.list.as_ref() == Some(&p.id)) {
            if let Some(i) = pl.videos.iter().position(|v| v.id == now.video.id) {
                let next = if self.shuffle {
                    // a random pick that stays the same until something else plays
                    let key = |v: &&Video| {
                        use std::hash::{Hash, Hasher};
                        let mut h = std::collections::hash_map::DefaultHasher::new();
                        (self.shuffle_seed, &now.video.id, &v.id).hash(&mut h);
                        h.finish()
                    };
                    let others = || pl.videos.iter().filter(|v| v.id != now.video.id);
                    others().filter(|v| !self.shuffle_played.contains(&v.id)).min_by_key(key).or_else(|| if self.loop_list { others().min_by_key(key) } else { None })
                } else {
                    pl.videos.get(i + 1).or_else(|| if self.loop_list { pl.videos.first().filter(|v| v.id != now.video.id) } else { None })
                };
                return next.map(|v| (v.clone(), Some(pl.id.clone())));
            }
        }
        let w = now.watch.as_ref()?;
        let recent = |id: &str| id == now.video.id || self.played.iter().any(|p| p == id) || self.lib.history.iter().take(50).any(|h| h.video.id == id);
        let ok = |v: &Video| !v.live && !v.short && !recent(&v.id) && !self.lib.watched(&v.id) && self.show_video(v, false);
        let related = || w.related.items.iter().filter_map(|i| if let Item::Video(v) = i { Some(v) } else { None });
        if let Some(id) = &w.autoplay {
            if let Some(v) = related().find(|v| &v.id == id).filter(|v| ok(v)) {
                return Some((v.clone(), None));
            }
            if !recent(id) && !self.lib.watched(id) && !related().any(|v| &v.id == id) {
                return Some((Video { id: id.clone(), ..Default::default() }, None));
            }
        }
        related().find(|v| ok(v)).or_else(|| related().find(|v| !v.live && !recent(&v.id))).map(|v| (v.clone(), None))
    }

    pub fn set_speed(&mut self, s: f64) {
        let s = (s * 100.0).round() / 100.0;
        let s = s.clamp(0.07, 16.0);
        if let Some(p) = &self.player {
            p.set("speed", json!(s));
            if self.settings.speed_overlay {
                p.set("osd-msg1", json!(speed_label(true, s)));
                if (s - 1.0).abs() < 0.005 {
                    p.osd("Speed 1.00×");
                }
            } else {
                p.osd(&format!("Speed {s:.2}×"));
            }
        }
        if self.settings.remember_speed {
            self.settings.last_speed = s;
            self.settings_dirty = true;
        }
    }

    pub fn change_volume(&mut self, dv: f64) {
        let Some(p) = &self.player else { return };
        let v = (p.snapshot(|s| s.volume) + dv).clamp(0.0, 130.0).round();
        p.set("volume", json!(v));
        p.set("mute", json!(false));
        p.bezel(crate::bezel::Bezel::Volume(v, false));
        self.settings.volume = v.min(100.0);
        self.settings_dirty = true;
    }

    pub fn current_speed(&self) -> f64 {
        self.player.as_ref().map(|p| p.snapshot(|s| s.speed)).unwrap_or(1.0)
    }

    pub fn screenshot(&mut self) {
        let dir = self.settings.screenshots();
        let _ = std::fs::create_dir_all(&dir);
        if let Some(p) = &self.player {
            let id = p.snapshot(|s| s.video_id.clone());
            let t = p.snapshot(|s| s.time);
            let file = dir.join(format!("{id} {:02}-{:02}-{:02}.png", (t / 3600.0) as u32, (t / 60.0) as u32 % 60, t as u32 % 60));
            p.command(json!(["screenshot-to-file", file.to_string_lossy(), "video"]));
            p.osd("Screenshot saved");
        }
        self.toast(format!("Screenshot saved to {}", dir.display()));
    }

    // ------------------------------------------------------------------ actions

    pub fn act(&mut self, a: Act) {
        match a {
            Act::Play(v, t, list) => self.play(v, t, list),
            Act::Channel(id) => self.go(Page::Channel(ChannelPage { id, tab: ChannelTab::Videos, data: None, seq: 0, loading: false, more_seq: 0, error: None, query: String::new() })),
            Act::ChannelUrl(url) => {
                spawn(&self.tx, &self.wake, move || Msg::OpenChannel(yt::resolve_channel(&url)));
            }
            Act::Playlist(id) => self.go(Page::Playlist(PlaylistPage { id, data: None, seq: 0, loading: false, more_seq: 0, error: None })),
            Act::Search(q) => {
                let q = q.trim().to_string();
                if q.is_empty() {
                    return;
                }
                self.suggestions.clear();
                match yt::parse_link(&q) {
                    Some(Link::Video { id, t, list }) => {
                        let v = Video { id, short: q.contains("/shorts/"), ..Default::default() };
                        self.play(v, (t > 0.0).then_some(t), list);
                    }
                    Some(Link::Channel(id)) => self.act(Act::Channel(id)),
                    Some(Link::ChannelUrl(u)) => self.act(Act::ChannelUrl(u)),
                    Some(Link::Playlist(id)) => self.act(Act::Playlist(id)),
                    None => {
                        self.lib.add_search(&q);
                        self.lib_dirty = true;
                        self.search_text = q.clone();
                        self.go(Page::Search(SearchPage { query: q, filter: SearchFilter::default(), page: Default::default(), seq: 0, loading: false, more_seq: 0, error: None, chips: vec![], chip: 0, all: None }));
                    }
                }
            }
            Act::Go(p) => self.go(p),
            Act::Back => self.go_back(),
            Act::Forward => self.go_forward(),
            Act::Download(v, fmt) => {
                let id = self.next_seq();
                let cancel = tools::Cancel::default();
                let title = if v.title.is_empty() { v.id.clone() } else { v.title.clone() };
                self.downloads.insert(0, DlJob { id, video: v.clone(), title: title.clone(), speed: String::new(), cancel: cancel.clone(), format: fmt, progress: 0.0, converting: false, done: None, error: None });
                let (tx, wake) = (self.tx.clone(), self.wake.clone());
                let (dtx, drx) = channel();
                tools::download(id, v.id.clone(), v.url(), fmt, self.settings.downloads(), cancel, dtx, move || wake());
                std::thread::spawn(move || {
                    while let Ok(e) = drx.recv() {
                        let _ = tx.send(Msg::Dl(e));
                    }
                });
                self.toast(format!("Downloading {} as {}", title, if fmt == Format::Mp3 { "MP3" } else { "MP4" }));
            }
            Act::Queue(v, next) => {
                if self.now.is_none() {
                    // nothing playing: it starts, in the mini player when you browse
                    self.keep_page = true;
                    self.play(v, None, None);
                    self.keep_page = false;
                    return;
                }
                if self.now.as_ref().is_some_and(|n| n.video.id == v.id) {
                    self.toast("That's playing now");
                    return;
                }
                self.queue.retain(|q| q.id != v.id);
                let title = self.title_of(&v).into_owned();
                if next {
                    self.queue.insert(0, v);
                } else {
                    self.queue.push(v);
                }
                // looked up ahead when it's the next one, so it starts at once
                if let Some((n, _)) = self.next_video() {
                    crate::streams::prefetch(&n.id, Some(&self.settings.ytdl_format()));
                }
                let n = self.queue.len();
                self.toast(if next || n == 1 { format!("Plays next: {title}") } else { format!("Added to queue ({n}): {title}") });
            }
            Act::ToggleWatchLater(v) => {
                let add = !self.lib.watch_later.iter().any(|w| w.id == v.id);
                let id = v.id.clone();
                if add {
                    self.lib.watch_later.insert(0, v);
                    self.toast("Saved to Watch later");
                } else if let Some(i) = self.lib.watch_later.iter().position(|w| w.id == id) {
                    let v = self.lib.watch_later.remove(i);
                    self.toast_undo("Removed from Watch later", Undo::Later(v, i));
                }
                self.lib_dirty = true;
                if self.signed_in {
                    self.account_change(move || yt::watch_later(&id, add));
                }
            }
            Act::Shuffle(v, list) => {
                self.set_shuffle(true);
                let id = v.id.clone();
                self.play(v, Some(0.0), Some(list));
                self.shuffle_played.insert(id);
            }
            Act::Notifications => {
                // (opening them clears the count, as on YouTube)
                self.unseen = 0;
                self.notifications = None;
                let turn = self.account_turn;
                spawn(&self.tx, &self.wake, move || Msg::Notifications(turn, yt::notifications()));
            }
            Act::SaveOptions(v) => {
                self.save_menu = Some((v.id.clone(), None));
                let id = v.id;
                spawn(&self.tx, &self.wake, move || {
                    let r = yt::save_options(&id);
                    Msg::SaveOptions(id, r)
                });
            }
            Act::SaveTo(v, list, title, add) => {
                if let Some((vid, Some(Ok(opts)))) = &mut self.save_menu {
                    if let Some(o) = opts.iter_mut().find(|o| o.id == list).filter(|_| *vid == v.id) {
                        o.has = add;
                    }
                }
                // (the Watch later list here stays in step)
                if list == "WL" && add != self.lib.watch_later.iter().any(|w| w.id == v.id) {
                    if add {
                        self.lib.watch_later.insert(0, v.clone());
                    } else {
                        self.lib.watch_later.retain(|w| w.id != v.id);
                    }
                    self.lib_dirty = true;
                }
                self.toast(if add { format!("Saved to {title}") } else { format!("Removed from {title}") });
                let id = v.id;
                self.account_change(move || yt::edit_playlist(&list, &id, add));
            }
            Act::CreatePlaylist(v, title, privacy) => {
                let id = v.id;
                spawn(&self.tx, &self.wake, move || {
                    let r = yt::create_playlist(&title, &privacy, &id);
                    Msg::PlaylistCreated(id, title, privacy, r)
                });
            }
            Act::Rate(r) => {
                let Some(now) = &mut self.now else { return };
                now.liked = r;
                let id = now.video.id.clone();
                self.toast(match r {
                    Some(true) => "Added to Liked videos",
                    Some(false) => "You disliked this video",
                    None => "Rating removed",
                });
                self.account_change(move || yt::rate(&id, r));
            }
            Act::NotInterested(v, channel) => {
                // tell YouTube too, so your recommendations learn from it
                let token = v.feedback.as_ref().map(|t| if channel { t.1.clone() } else { t.0.clone() }).filter(|t| !t.is_empty());
                if let (true, Some(t)) = (self.signed_in, token) {
                    self.account_change(move || yt::feedback(&t));
                }
                if channel {
                    let ch = v.channel_id.clone();
                    for f in &mut self.feeds {
                        f.page.items.retain(|i| !matches!(i, Item::Video(x) if !ch.is_empty() && x.channel_id == ch));
                    }
                    self.toast(format!("You won't be recommended {} again.", v.channel));
                } else {
                    self.toast("Video removed. You won't see it in your feed again.");
                }
                self.lib.hidden.insert(v.id);
                self.lib_dirty = true;
            }
            Act::MarkWatched(id) => {
                let d = self.feed.videos.iter().find(|v| v.id == id).map(|v| v.duration_secs()).unwrap_or(1.0).max(1.0);
                self.lib.positions.insert(id, (d, d));
                self.lib_dirty = true;
            }
            Act::Subscribe(c) => {
                if self.signed_in {
                    let id = c.id.clone();
                    self.account_change(move || yt::subscribe(&id, true));
                    if let Some(w) = self.now.as_mut().and_then(|n| n.watch.as_mut()).filter(|w| w.video.channel_id == c.id) {
                        w.subscribed = Some(true);
                    }
                }
                if !self.lib.subscribed(&c.id) {
                    let name = c.name.clone();
                    self.lib.subs.push(c);
                    self.lib.subs.sort_by_key(|s| s.name.to_lowercase());
                    self.lib_dirty = true;
                    self.toast(format!("Subscribed to {name}"));
                    self.feed.updated = 0;
                    self.refresh_feed();
                }
            }
            Act::Unsubscribe(id) => {
                let was = self.lib.subs.iter().find(|s| s.id == id).cloned().or_else(|| {
                    let n = self.now.as_ref().filter(|n| n.video.channel_id == id)?;
                    Some(ChannelItem { id: id.clone(), name: n.video.channel.clone(), avatar: n.watch.as_ref().map(|w| w.avatar.clone()).unwrap_or_default(), ..Default::default() })
                });
                if self.signed_in {
                    let i2 = id.clone();
                    self.account_change(move || yt::subscribe(&i2, false));
                    if let Some(w) = self.now.as_mut().and_then(|n| n.watch.as_mut()).filter(|w| w.video.channel_id == id) {
                        w.subscribed = Some(false);
                    }
                }
                self.lib.subs.retain(|s| s.id != id);
                self.feed.videos.retain(|v| v.channel_id != id);
                store::save_feed(&self.feed);
                self.lib_dirty = true;
                match was {
                    Some(c) => self.toast_undo(format!("Unsubscribed from {}", c.name), Undo::Subscription(c)),
                    None => self.toast("Unsubscribed"),
                }
            }
            Act::Copy(s) => {
                let link = s.starts_with("https://");
                self.ctx.copy_text(s);
                self.toast(if link { "Link copied" } else { "Copied" });
            }
            Act::Browser(url) => {
                // descriptions and comments are anyone's text: only open web pages (not files,
                // or other programs' link types such as ms-msdt: or search-ms:)
                let web = (url.starts_with("https://") || url.starts_with("http://")) && !url.chars().any(|c| c.is_whitespace() || c.is_control() || c == '"');
                if web {
                    let _ = open::that(url);
                }
            }
            Act::Transcript(track) => self.open_transcript(track),
            Act::Seek(t) => {
                if let Some(p) = &self.player {
                    p.seek_to(t);
                    p.set("pause", json!(false));
                }
            }
            Act::LoadComments(newest) => self.load_comments(newest),
            Act::MoreComments => self.more_comments(),
            Act::Replies(i) => self.load_replies(i),
            Act::MoreReplies(i) => self.more_replies(i),
            // (from the mini player or the pop-out, you stay on the page you're on)
            Act::PlayNext => {
                self.keep_page = true;
                if let Some((v, list)) = self.next_videos.pop() {
                    self.step_to(v, list, true);
                } else if let Some((v, list)) = self.next_video() {
                    self.play(v, None, list);
                }
                self.keep_page = false;
            }
            Act::PlayPrevious => {
                self.keep_page = true;
                self.play_previous();
                self.keep_page = false;
            }
            Act::CancelNext => self.up_next = None,
            Act::Undo => {
                self.toast = None;
                match self.undo.take() {
                    Some(Undo::Subscription(c)) => self.act(Act::Subscribe(c)),
                    Some(Undo::Later(v, at)) => {
                        let id = v.id.clone();
                        if !self.lib.watch_later.iter().any(|w| w.id == id) {
                            self.lib.watch_later.insert(at.min(self.lib.watch_later.len()), v);
                            self.lib_dirty = true;
                            if self.signed_in {
                                self.account_change(move || yt::watch_later(&id, true));
                            }
                        }
                    }
                    Some(Undo::History(entries, positions)) => {
                        // (what you watched since stays)
                        for e in entries {
                            if !self.lib.history.iter().any(|h| h.video.id == e.video.id) {
                                self.lib.history.push(e);
                            }
                        }
                        self.lib.history.sort_by_key(|h| std::cmp::Reverse(h.at));
                        for (id, p) in positions {
                            self.lib.positions.entry(id).or_insert(p);
                        }
                        self.lib_dirty = true;
                    }
                    None => {}
                }
            }
            Act::CancelDownload(id) => {
                if let Some(i) = self.downloads.iter().position(|d| d.id == id) {
                    let d = self.downloads.remove(i);
                    std::thread::spawn(move || d.cancel.cancel());
                    self.toast("Download cancelled");
                }
            }
            Act::RetryDownload(id) => {
                if let Some(i) = self.downloads.iter().position(|d| d.id == id) {
                    let d = self.downloads.remove(i);
                    self.act(Act::Download(d.video, d.format));
                }
            }
            Act::ImportFile => {
                let tx = self.tx.clone();
                let wake = self.wake.clone();
                self.importing = true;
                std::thread::spawn(move || {
                    let r = match crate::sys::pick_file() {
                        Some(path) => match std::fs::read(&path) {
                            Ok(b) => {
                                let subs = store::parse_subscription_file(&b);
                                if subs.is_empty() { Err("No channels found in that file.".to_string()) } else { Ok(subs) }
                            }
                            Err(e) => Err(e.to_string()),
                        },
                        None => Ok(vec![]),
                    };
                    let _ = tx.send(Msg::Imported(r));
                    wake();
                });
            }
            Act::ImportBrowser(b) => {
                self.importing = true;
                spawn(&self.tx, &self.wake, move || Msg::Imported(tools::subscriptions_from_browser(b)));
            }
            Act::RefreshFeed => self.refresh_feed(),
            Act::SignIn(b) => {
                self.signing_in = true;
                spawn(&self.tx, &self.wake, move || Msg::SignedIn(crate::auth::sign_in(b)));
            }
            Act::SignOut => {
                crate::auth::sign_out();
                self.signed_in = false;
                self.clear_account();
                self.identities.clear();
                self.toast("Signed out. Your cookies were deleted from this app.");
            }
            Act::SwitchChannel(id) => match crate::auth::set_page_id(&id) {
                Ok(()) => {
                    self.clear_account();
                    self.load_account_info();
                    self.load_account_feed(FEED_RECS, false);
                    let name = self.identities.iter().find(|c| c.page_id == id).map(|c| c.name.clone()).unwrap_or_default();
                    self.toast(format!("Switched to {name}"));
                }
                Err(e) => self.toast(e),
            },
            Act::RefreshAccount(kind) => self.load_account_feed(kind, false),
            Act::PopOut => self.pop_out(),
            Act::PopIn => self.pop_in(),
            Act::LiveFromStart(on) => self.live_mode(on, 0.0),
            Act::Theme(t) => {
                self.settings.theme = t;
                self.settings_dirty = true;
                self.apply_theme();
            }
        }
    }

    fn load_comments(&mut self, newest: bool) {
        let Some(now) = &mut self.now else { return };
        let token = if newest != now.comments_newest {
            now.comments.as_ref().and_then(|c| if newest { c.sort_new.clone() } else { c.sort_top.clone() })
        } else {
            now.watch.as_ref().and_then(|w| w.comments_cont.clone())
        };
        let Some(token) = token else { return };
        now.comments_newest = newest;
        now.comments_loading = true;
        now.replies.clear();
        now.replies_more.clear();
        let id = now.video.id.clone();
        spawn(&self.tx, &self.wake, move || Msg::Comments(id, yt::comments(&token), false));
    }

    fn more_comments(&mut self) {
        let Some(now) = &mut self.now else { return };
        if now.comments_loading {
            return;
        }
        let Some(token) = now.comments.as_ref().and_then(|c| c.cont.clone()) else { return };
        now.comments_loading = true;
        let id = now.video.id.clone();
        spawn(&self.tx, &self.wake, move || Msg::Comments(id, yt::comments(&token), true));
    }

    fn load_replies(&mut self, i: usize) {
        let Some(now) = &mut self.now else { return };
        if now.replies.remove(&i).is_some() {
            now.replies_more.remove(&i);
            return; // toggled closed
        }
        let Some(token) = now.comments.as_ref().and_then(|c| c.items.get(i)).and_then(|c| c.replies_cont.clone()) else { return };
        now.replies.insert(i, Comments::default());
        let id = now.video.id.clone();
        spawn(&self.tx, &self.wake, move || Msg::Replies(id, i, yt::comments(&token), false));
    }

    /// "Show more replies"
    fn more_replies(&mut self, i: usize) {
        let Some(now) = &mut self.now else { return };
        let Some(token) = now.replies.get(&i).and_then(|r| r.cont.clone()) else { return };
        if !now.replies_more.insert(i) {
            return;
        }
        let id = now.video.id.clone();
        spawn(&self.tx, &self.wake, move || Msg::Replies(id, i, yt::comments(&token), true));
    }

    // ------------------------------------------------------------------ messages

    fn handle(&mut self, m: Msg) {
        match m {
            Msg::Media(press) => self.media_press(press),
            Msg::Search(seq, r) => {
                if let Some(Page::Search(s)) = self.find_page(|p| matches!(p, Page::Search(s) if s.seq == seq)) {
                    s.loading = false;
                    match r {
                        Ok(p) => {
                            s.page = p;
                            s.chips = std::mem::take(&mut s.page.chips);
                            s.chip = 0;
                            s.all = None;
                            if s.page.items.is_empty() {
                                s.error = Some("No results.".into());
                            }
                        }
                        Err(e) => s.error = Some(e),
                    }
                }
            }
            Msg::About(id, r) => {
                self.abouts.insert(id, Some(r));
            }
            Msg::SearchChip(seq, r) => {
                if let Some(Page::Search(s)) = self.find_page(|p| matches!(p, Page::Search(s) if s.seq == seq)) {
                    s.loading = false;
                    match r {
                        Ok(p) => {
                            s.page = yt::Page { chips: vec![], ..p };
                            if s.page.items.is_empty() {
                                s.error = Some("No results.".into());
                            }
                        }
                        Err(e) => s.error = Some(e),
                    }
                }
            }
            Msg::More(seq, r) => {
                let page = self.find_page(|p| match p {
                    Page::Search(s) => s.more_seq == seq,
                    Page::Channel(c) => c.more_seq == seq,
                    Page::Playlist(c) => c.more_seq == seq,
                    _ => false,
                });
                let target = match page {
                    Some(Page::Search(s)) => {
                        s.more_seq = 0;
                        Some(&mut s.page)
                    }
                    Some(Page::Channel(c)) => {
                        c.more_seq = 0;
                        c.data.as_mut().map(|d| &mut d.videos)
                    }
                    Some(Page::Playlist(c)) => {
                        c.more_seq = 0;
                        c.data.as_mut().map(|d| &mut d.page)
                    }
                    _ => None,
                };
                if let Some(t) = target {
                    match r {
                        Ok(p) => {
                            let ids: std::collections::HashSet<String> = t.items.iter().filter_map(|i| if let Item::Video(v) = i { Some(v.id.clone()) } else { None }).collect();
                            t.items.extend(p.items.into_iter().filter(|i| !matches!(i, Item::Video(v) if ids.contains(&v.id))));
                            t.posts.extend(p.posts);
                            t.cont = p.cont;
                        }
                        Err(_) => t.cont = None,
                    }
                }
            }
            Msg::Watch(id, r) => {
                let Some(now) = self.now.as_mut().filter(|n| n.video.id == id) else { return };
                match r {
                    Ok(w) => {
                        // fill in what the link didn't tell us
                        let v = &mut now.video;
                        if v.title.is_empty() {
                            v.title = w.video.title.clone();
                        }
                        if v.channel.is_empty() {
                            v.channel = w.video.channel.clone();
                        }
                        v.channel_id = w.video.channel_id.clone();
                        if v.views.is_empty() {
                            v.views = w.video.views.clone();
                        }
                        v.live |= w.video.live;
                        if let Some(h) = self.lib.history.iter_mut().find(|h| h.video.id == id) {
                            h.video = now.video.clone();
                        }
                        if let Some(p) = &self.player {
                            p.set_desc_chapters(yt::description_chapters(&w.description));
                        }
                        now.liked = w.liked;
                        // subscribed on YouTube: then here too
                        if w.subscribed == Some(true) && !w.video.channel_id.is_empty() && !self.lib.subscribed(&w.video.channel_id) {
                            self.lib.subs.push(ChannelItem { id: w.video.channel_id.clone(), name: w.video.channel.clone(), avatar: w.avatar.clone(), ..Default::default() });
                            self.lib.subs.sort_by_key(|s| s.name.to_lowercase());
                        }
                        if let Some(pl) = w.playlist.clone().filter(|p| !p.videos.is_empty()) {
                            self.playlist = Some(pl);
                        }
                        now.watch = Some(w);
                        self.lib_dirty = true;
                        // look up what plays next now, so it starts instantly
                        if let Some((v, _)) = self.next_video() {
                            crate::streams::prefetch(&v.id, Some(&self.settings.ytdl_format()));
                        }
                        if !self.settings.hide_comments {
                            self.load_comments(false);
                        }
                    }
                    Err(e) => now.watch_error = Some(e),
                }
            }
            Msg::Related(id, r) => {
                let Some(now) = self.now.as_mut().filter(|n| n.video.id == id) else { return };
                now.related_loading = false;
                if let Some(w) = &mut now.watch {
                    match r {
                        Ok(p) => {
                            w.related.items.extend(p.items);
                            w.related.cont = p.cont;
                        }
                        Err(_) => w.related.cont = None,
                    }
                }
            }
            Msg::RelatedChip(id, chip, r) => {
                let Some(now) = self.now.as_mut().filter(|n| n.video.id == id && n.related_chip == chip) else { return };
                now.related_loading = false;
                if let Some(w) = &mut now.watch {
                    match r {
                        Ok(p) => {
                            w.related.items = p.items;
                            w.related.cont = p.cont;
                        }
                        Err(e) => {
                            w.related.cont = None;
                            self.toast(&e);
                        }
                    }
                }
            }
            Msg::Votes(id, v) => {
                if let Some(now) = self.now.as_mut().filter(|n| n.video.id == id) {
                    now.votes = v;
                }
            }
            Msg::Segments(id, segs) => {
                let acts = self.segment_actions(&segs);
                if let Some(now) = self.now.as_mut().filter(|n| n.video.id == id) {
                    now.segments = segs;
                    if let Some(p) = &self.player {
                        if p.snapshot(|s| s.video_id == id) {
                            p.set_segments(acts);
                        }
                    }
                }
            }
            Msg::Comments(id, r, append) => {
                let Some(now) = self.now.as_mut().filter(|n| n.video.id == id) else { return };
                now.comments_loading = false;
                match r {
                    Ok(c) => {
                        if append {
                            if let Some(old) = &mut now.comments {
                                old.items.extend(c.items);
                                old.cont = c.cont;
                            }
                        } else {
                            let mut c = c;
                            if let Some(old) = &now.comments {
                                // keep the sort tokens and count from the first page
                                if c.sort_top.is_none() {
                                    c.sort_top = old.sort_top.clone();
                                    c.sort_new = old.sort_new.clone();
                                }
                                if c.count.is_empty() {
                                    c.count = old.count.clone();
                                }
                            }
                            now.comments = Some(c);
                        }
                    }
                    Err(_) => {
                        if let Some(c) = &mut now.comments {
                            c.cont = None;
                        }
                    }
                }
            }
            Msg::Replies(id, i, r, more) => {
                let Some(now) = self.now.as_mut().filter(|n| n.video.id == id) else { return };
                if more && !now.replies_more.remove(&i) {
                    return; // the thread was closed meanwhile
                }
                match (r, now.replies.get_mut(&i)) {
                    (Ok(c), Some(slot)) if more => {
                        slot.items.extend(c.items);
                        slot.cont = c.cont;
                    }
                    (Ok(c), Some(slot)) => *slot = c,
                    // (closed again, so that a click tries again)
                    (Err(e), Some(_)) => {
                        if !more {
                            now.replies.remove(&i);
                        }
                        self.toast(format!("Couldn't load the replies: {e}"));
                    }
                    _ => {}
                }
            }
            Msg::Channel(seq, r) => {
                if let Some(Page::Channel(c)) = self.find_page(|p| matches!(p, Page::Channel(c) if c.seq == seq)) {
                    c.loading = false;
                    match r {
                        Ok(mut d) => {
                            // (a tab or search answer may leave the header out: keep the one shown)
                            if let Some(old) = &c.data {
                                if d.banner.is_empty() {
                                    d.banner = old.banner.clone();
                                }
                                if d.links.is_none() {
                                    d.links = old.links.clone();
                                }
                            }
                            c.data = Some(d)
                        }
                        Err(e) => c.error = Some(e),
                    }
                }
            }
            Msg::Playlist(seq, r) => {
                if let Some(Page::Playlist(c)) = self.find_page(|p| matches!(p, Page::Playlist(c) if c.seq == seq)) {
                    c.loading = false;
                    match r {
                        Ok(d) => c.data = Some(d),
                        Err(e) => c.error = Some(e),
                    }
                }
            }
            Msg::ShortChannel(id, name) => {
                self.short_channels.insert(id, name);
            }
            Msg::Notifications(turn, r) => {
                if turn == self.account_turn {
                    self.notifications = Some(r);
                }
            }
            Msg::Unseen(turn, r) => {
                if let (true, Ok(n)) = (turn == self.account_turn, r) {
                    self.unseen = n;
                }
            }
            Msg::SaveOptions(id, r) => {
                if let Some((vid, slot)) = &mut self.save_menu {
                    if *vid == id {
                        *slot = Some(r);
                    }
                }
            }
            Msg::PlaylistCreated(id, title, privacy, r) => match r {
                Ok(pl) => {
                    self.toast(format!("Saved to {title}"));
                    self.new_playlist.0.clear();
                    if let Some((vid, Some(Ok(opts)))) = &mut self.save_menu {
                        if *vid == id {
                            opts.insert(opts.len().min(1), yt::SaveOption { id: pl, title, privacy, has: true });
                        }
                    }
                }
                Err(e) => self.toast(format!("Couldn't make the playlist: {e}")),
            },
            Msg::Transcript(id, url, r) => {
                if let Some(t) = self.now.as_mut().filter(|n| n.video.id == id).and_then(|n| n.transcript.as_mut()) {
                    if t.tracks.get(t.track).is_some_and(|tr| tr.2 == url) {
                        t.lines = Some(r);
                    }
                }
            }
            Msg::Branding(id, b) => {
                self.brand_since.remove(&id);
                self.brand.insert(id, Some(b));
                if self.brand.len() > 3000 {
                    self.brand.retain(|_, v| v.is_some());
                    self.brand_since.clear();
                }
            }
            Msg::Suggest(q, s) => {
                if q == self.search_text {
                    self.suggestions = s;
                }
            }
            Msg::OpenChannel(r) => match r {
                Ok(id) => self.act(Act::Channel(id)),
                Err(e) => self.toast(e),
            },
            Msg::Feed(e) => match e {
                FeedEvent::Progress(d, t) => self.feed_progress = Some((d, t)),
                FeedEvent::Done(v) => {
                    self.feed_progress = None;
                    if !v.is_empty() {
                        self.feed.videos = v;
                    }
                    self.feed.updated = chrono::Utc::now().timestamp();
                    store::save_feed(&self.feed);
                }
            },
            Msg::Dl(e) => {
                let id = match &e {
                    DlEvent::Progress(i, ..) | DlEvent::Converting(i) | DlEvent::Done(i, _) | DlEvent::Failed(i, _) => *i,
                };
                let Some(j) = self.downloads.iter_mut().find(|d| d.id == id) else { return };
                match e {
                    DlEvent::Progress(_, p, s) => (j.progress, j.speed) = (p, s),
                    DlEvent::Converting(_) => j.converting = true,
                    DlEvent::Done(_, f) => {
                        j.progress = 1.0;
                        j.done = Some(f);
                        let t = format!("Saved {}", j.title);
                        self.toast(t);
                    }
                    DlEvent::Failed(_, err) => {
                        j.error = Some(err.clone());
                        self.toast(format!("Download failed: {err}"));
                    }
                }
            }
            Msg::Imported(r) => {
                self.importing = false;
                match r {
                    Ok(list) if list.is_empty() => {}
                    Ok(list) => {
                        let mut added = 0;
                        for (id, name) in list {
                            if !self.lib.subscribed(&id) {
                                self.lib.subs.push(ChannelItem { id, name, ..Default::default() });
                                added += 1;
                            }
                        }
                        self.lib.subs.sort_by_key(|s| s.name.to_lowercase());
                        self.lib_dirty = true;
                        self.toast(format!("Imported {added} channel{}", if added == 1 { "" } else { "s" }));
                        self.feed.updated = 0;
                        self.refresh_feed();
                        self.fill_missing_avatars();
                    }
                    Err(e) => self.toast(e),
                }
            }
            // asked before you switched channel or signed out
            Msg::Account(turn, ..) | Msg::Me(turn, _) | Msg::MyChannels(turn, _) | Msg::Identities(turn, _) if turn != self.account_turn => {}
            Msg::Identities(_, r) => {
                if let Ok(list) = r {
                    self.identities = list;
                }
            }
            Msg::Account(_, kind, more, r) => {
                if more {
                    let ids = self.feeds[kind].video_ids();
                    let fresh = r.as_ref().is_ok_and(|p| p.items.iter().any(|i| matches!(i, Item::Video(v) if !v.short && !ids.contains(&v.id) && self.show_video(v, kind == FEED_RECS))));
                    let f = &mut self.feeds[kind];
                    f.more_loading = false;
                    f.add_more(kind, r, fresh);
                    if kind == FEED_RECS && f.gave_up() {
                        let note = f.end_note();
                        self.toast(note);
                    }
                    return;
                }
                let f = &mut self.feeds[kind];
                f.loading = false;
                f.loaded_at = Some(Instant::now());
                f.page_chip = f.loading_chip;
                (f.fails, f.dry, f.retry_at, f.past_end) = (0, 0, None, false);
                f.seeds.clear();
                match r {
                    Ok(mut p) => {
                        if kind == FEED_SUBS {
                            newest_first(&mut p.items);
                        }
                        if (kind == FEED_RECS || kind == FEED_SUBS) && f.page_chip == 0 {
                            save_feed_cache(kind, &p);
                        }
                        if !p.chips.is_empty() {
                            f.chips = std::mem::take(&mut p.chips);
                        }
                        f.page = p;
                    }
                    Err(e) => f.error = Some(e),
                }
            }
            Msg::SignedIn(r) => {
                self.signing_in = false;
                match r {
                    Ok(()) => {
                        self.signed_in = true;
                        self.clear_account();
                        self.load_account_info();
                        self.toast("Signed in: Home now shows your own recommendations");
                        self.home_tab = 0;
                        self.load_account_feed(FEED_RECS, false);
                    }
                    Err(e) => self.toast(e),
                }
            }
            Msg::Me(_, r) => match r {
                Ok(me) => self.me = Some(me),
                Err(_) if self.signed_in => self.toast("Your YouTube sign-in has expired. Sign in again in Settings."),
                Err(_) => {}
            },
            Msg::MyChannels(_, r) => {
                // your YouTube subscriptions join the ones kept here (none are removed)
                if let Ok(list) = r {
                    let mut added = 0;
                    for c in list {
                        match self.lib.subs.iter_mut().find(|s| s.id == c.id) {
                            Some(s) => {
                                if s.avatar.is_empty() {
                                    s.avatar = c.avatar;
                                }
                            }
                            None => {
                                self.lib.subs.push(c);
                                added += 1;
                            }
                        }
                    }
                    if added > 0 {
                        self.lib.subs.sort_by_key(|s| s.name.to_lowercase());
                        self.lib_dirty = true;
                        self.feed.updated = 0;
                        self.refresh_feed();
                    }
                }
            }
            Msg::AccountError(e) => self.toast(format!("YouTube didn't save that: {e}")),
            Msg::Tracking(id, t) => {
                if let Some(now) = self.now.as_mut().filter(|n| n.video.id == id) {
                    now.tracking = t;
                }
            }
            Msg::SubInfo(id, name, avatar) => {
                if let Some(s) = self.lib.subs.iter_mut().find(|s| s.id == id) {
                    if !avatar.is_empty() {
                        s.avatar = avatar;
                    }
                    if s.name.is_empty() {
                        s.name = name;
                    }
                    self.lib_dirty = true;
                }
            }
        }
    }

    /// The page an answer is for: the one on screen, or one left with a click, Back or Forward.
    fn find_page(&mut self, pred: impl Fn(&Page) -> bool) -> Option<&mut Page> {
        page_in(&mut self.page, &mut self.back, &mut self.forward, pred)
    }

    // ------------------------------------------------------------------ keyboard

    /// Zoom: Ctrl+plus, minus and 0, and Ctrl+wheel, also while typing.
    fn zoom(&mut self) {
        let ctx = self.ctx.clone();
        let ctrl = |k: Key| ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, k));
        // (egui has these keys too, but it would forget the zoom)
        ctx.options_mut(|o| o.zoom_with_keyboard = false);
        let old = self.settings.zoom;
        let mut new = old;
        if ctrl(Key::Plus) || ctrl(Key::Equals) {
            new = store::zoom_step(new, true);
        }
        if ctrl(Key::Minus) {
            new = store::zoom_step(new, false);
        }
        if ctrl(Key::Num0) {
            new = 1.0;
        }
        let wheel = ctx.input(|i| i.zoom_delta());
        if wheel != 1.0 && wheel > 0.0 {
            self.zoom_wheel += wheel.ln();
            if self.zoom_wheel.abs() > 0.15 {
                new = store::zoom_step(new, self.zoom_wheel > 0.0);
                self.zoom_wheel = 0.0;
            }
        }
        if new != old {
            self.settings.zoom = new;
            self.settings_dirty = true;
            self.toast(format!("Zoom: {:.0}%", new * 100.0));
        }
        let zoom = if self.settings.zoom.is_finite() { self.settings.zoom.clamp(0.5, 2.0) } else { 1.0 };
        if ctx.zoom_factor() != zoom {
            ctx.set_zoom_factor(zoom);
        }
    }

    fn keys(&mut self) {
        let ctx = self.ctx.clone();
        // a text box has the keys; an open menu needs Escape to close itself
        if ctx.egui_wants_keyboard_input() || egui::Popup::is_any_open(&ctx) {
            return;
        }
        // Ctrl+V with a YouTube link, outside the search box: open it
        let pasted = ctx.input(|i| i.events.iter().find_map(|e| if let egui::Event::Paste(t) = e { Some(t.trim().to_string()) } else { None }));
        if let Some(link) = pasted.filter(|t| yt::parse_link(t).is_some()) {
            self.act(Act::Search(link));
            return;
        }
        let pressed = |k: Key| ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, k));
        let shift = |k: Key| ctx.input_mut(|i| i.consume_key(egui::Modifiers::SHIFT, k));
        let alt = |k: Key| ctx.input_mut(|i| i.consume_key(egui::Modifiers::ALT, k));
        if alt(Key::ArrowLeft) || pressed(Key::Backspace) || ctx.input(|i| i.pointer.button_pressed(egui::PointerButton::Extra1)) {
            self.go_back();
            return;
        }
        if alt(Key::ArrowRight) || ctx.input(|i| i.pointer.button_pressed(egui::PointerButton::Extra2)) {
            self.go_forward();
            return;
        }
        if (self.show_keys || self.drawer || self.up_next.is_some()) && pressed(Key::Escape) {
            if self.show_keys {
                self.show_keys = false;
            } else if self.drawer {
                self.drawer = false;
            } else {
                self.up_next = None;
            }
            return;
        }
        if pressed(Key::Questionmark) || shift(Key::Slash) || pressed(Key::F1) {
            self.show_keys = !self.show_keys;
            return;
        }
        if pressed(Key::Slash) || ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, Key::L)) || ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, Key::K)) {
            self.search_focus = true;
            return;
        }
        if self.fullscreen && pressed(Key::Escape) {
            self.set_fullscreen(false);
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, Key::Comma)) {
            self.go(Page::Settings);
        }
        if self.now.is_none() || self.player.is_none() {
            return;
        }
        let step = self.settings.seek_step;
        let speed_step = self.settings.speed_step;
        let speed = self.current_speed();
        let p = self.player.as_ref().unwrap();
        // YouTube's shortcuts
        if pressed(Key::Space) || pressed(Key::K) {
            p.toggle_pause();
        }
        if pressed(Key::J) {
            p.seek_by(-10.0);
        }
        if pressed(Key::L) {
            p.seek_by(10.0);
        }
        if pressed(Key::ArrowLeft) {
            p.seek_by(-5.0);
        }
        if pressed(Key::ArrowRight) {
            p.seek_by(5.0);
        }
        if pressed(Key::M) {
            p.toggle_mute();
        }
        if pressed(Key::Home) {
            p.seek_to(0.0);
        }
        let (frame, quarter) = ctx.input_mut(comma_period);
        if let Some(step) = frame {
            p.command(json!([step]));
        }
        for (k, n) in [(Key::Num0, 0.0), (Key::Num1, 0.1), (Key::Num2, 0.2), (Key::Num3, 0.3), (Key::Num4, 0.4), (Key::Num5, 0.5), (Key::Num6, 0.6), (Key::Num7, 0.7), (Key::Num8, 0.8), (Key::Num9, 0.9)] {
            if pressed(k) {
                let d = p.snapshot(|s| s.duration);
                p.seek_to(d * n);
            }
        }
        if pressed(Key::C) {
            let on = !p.snapshot(|s| s.subs_on);
            p.set_captions(on);
            p.osd(if on { "Captions on" } else { "Captions off" });
            self.settings.captions = on;
            self.settings_dirty = true;
        }
        // Video Speed Controller's shortcuts
        if pressed(Key::Z) {
            p.seek_by(-step);
        }
        if pressed(Key::X) {
            p.seek_by(step);
        }
        let mut new_speed = quarter.map(|d| speed + d);
        if pressed(Key::S) {
            new_speed = Some(speed - speed_step);
        }
        if pressed(Key::D) {
            new_speed = Some(speed + speed_step);
        }
        if pressed(Key::R) {
            if (speed - 1.0).abs() < 0.001 {
                if let Some(prev) = self.speed_before_reset.take() {
                    new_speed = Some(prev);
                }
            } else {
                self.speed_before_reset = Some(speed);
                new_speed = Some(1.0);
            }
        }
        if pressed(Key::G) {
            let pref = self.settings.preferred_speed;
            new_speed = Some(if (speed - pref).abs() < 0.001 { 1.0 } else { pref });
        }
        let toggle_overlay = pressed(Key::V);
        let up = pressed(Key::ArrowUp);
        let down = pressed(Key::ArrowDown);
        let f = pressed(Key::F);
        let t = pressed(Key::T);
        let i = pressed(Key::I);
        // Shift+P first: the plain-key check would take it too (it ignores Shift)
        let prev = shift(Key::P);
        let pop = pressed(Key::P);
        let next = shift(Key::N);
        if let Some(s) = new_speed {
            self.set_speed(s);
        }
        if toggle_overlay {
            self.settings.speed_overlay = !self.settings.speed_overlay;
            self.settings_dirty = true;
            let s = self.current_speed();
            if let Some(p) = &self.player {
                p.set("osd-msg1", json!(speed_label(self.settings.speed_overlay, s)));
            }
        }
        // (Shorts: ↑ / ↓ go to the one before / after, as on YouTube)
        let shorts = matches!(self.page, Page::Watch) && self.short_playing() && !self.fullscreen;
        if up {
            if shorts { self.step_short(-1) } else { self.change_volume(5.0) }
        }
        if down {
            if shorts { self.step_short(1) } else { self.change_volume(-5.0) }
        }
        if f && matches!(self.page, Page::Watch) {
            let on = !self.fullscreen;
            self.set_fullscreen(on);
        }
        if pop && self.now.is_some() {
            if self.popout.is_some() { self.pop_in() } else { self.pop_out() }
        }
        if t {
            self.settings.theater = !self.settings.theater;
            self.settings_dirty = true;
        }
        if i {
            if matches!(self.page, Page::Watch) {
                if !self.settings.miniplayer {
                    self.settings.miniplayer = true;
                }
                self.go_back();
            } else {
                self.go(Page::Watch);
            }
        }
        if prev {
            self.act(Act::PlayPrevious);
        }
        if next {
            self.act(Act::PlayNext);
        }
    }

    // ------------------------------------------------------------------ per-frame logic

    fn tick(&mut self) {
        test_failure();
        self.popout_tick();
        // a video or audio file dropped on the window plays
        let dropped = self.ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).find(|p| is_media_file(p)));
        if let Some(path) = dropped {
            self.play(Video::from_file(&path), None, None);
        }
        // the taskbar and Alt+Tab show what's playing
        let title = match self.now.as_ref().map(|n| n.video.clone()) {
            Some(v) if !v.title.is_empty() => format!("{} - {}", self.title_of(&v), crate::sys::TITLE),
            _ => crate::sys::TITLE.to_string(),
        };
        if title != self.window_title {
            crate::sys::set_title(&title);
            self.window_title = title;
        }
        if let Some(p) = &mut self.player {
            p.trim_memory();
        }
        // signed in: how many notifications are new, every 10 minutes
        if self.me.is_some() && self.unseen_asked.is_none_or(|t| t.elapsed() > Duration::from_secs(600)) {
            self.unseen_asked = Some(Instant::now());
            let turn = self.account_turn;
            spawn(&self.tx, &self.wake, move || Msg::Unseen(turn, yt::unseen_notifications()));
        }
        if let Some(Sleep::At(at)) = self.sleep {
            if Instant::now() >= at {
                self.sleep = None;
                if let Some(p) = &self.player {
                    p.set("pause", json!(true));
                }
                self.toast("Sleep timer: paused");
            }
        }
        // end of video: playlist / autoplay
        let ended = self.player.as_ref().map(|p| p.snapshot(|s| (s.ended_count, s.loops, s.video_id.clone(), s.from_start, s.time)));
        let mut catch_up = None;
        if let (Some((count, loops, id, from_start, t)), Some(now)) = (ended, &mut self.now) {
            if count > now.ended_seen && id == now.video.id && from_start {
                // a live stream watched from the start caught up with when it was opened:
                // continue with what was streamed since (or live, when that's little)
                now.ended_seen = count;
                catch_up = Some(t);
            } else if count > now.ended_seen && id == now.video.id && !loops {
                now.ended_seen = count;
                let d = now.video.duration_secs();
                self.lib.positions.insert(id, (d.max(1.0), d.max(1.0)));
                self.lib_dirty = true;
                // (what you queued plays, whatever the autoplay setting)
                let in_list = now.list.is_some() || !self.queue.is_empty();
                if self.sleep == Some(Sleep::EndOfVideo) {
                    self.sleep = None;
                    self.toast("Sleep timer: stopped at the end of the video");
                } else if in_list {
                    self.act(Act::PlayNext);
                } else if self.settings.autoplay && !self.settings.hide_end_suggestions {
                    if matches!(self.page, Page::Watch) && self.popout.is_none() && self.next_video().is_some() {
                        // a few seconds to say no, as on YouTube
                        self.up_next = Some(Instant::now());
                        let wake = self.wake.clone();
                        std::thread::spawn(move || {
                            // (a minimized window draws nothing that would wake us up)
                            std::thread::sleep(UP_NEXT + Duration::from_millis(50));
                            wake();
                        });
                    } else {
                        self.act(Act::PlayNext);
                    }
                }
            }
        }
        if let Some(at) = self.up_next {
            if !self.player.as_ref().is_some_and(|p| p.snapshot(|s| s.eof)) {
                self.up_next = None; // replayed, or jumped back into it
            } else if at.elapsed() >= UP_NEXT {
                self.up_next = None;
                self.act(Act::PlayNext);
            }
        }
        if let Some(t) = catch_up {
            self.live_mode(true, t);
        }
        // remember the position every few seconds
        let save = self.now.as_ref().map(|n| n.last_pos_save.elapsed() > Duration::from_secs(5)).unwrap_or(false);
        if save {
            self.save_position();
            let t = self.player.as_ref().map(|p| p.snapshot(|s| if s.video_id.is_empty() { 0.0 } else { s.time })).unwrap_or(0.0);
            let mut ping = false;
            if let Some(n) = &mut self.now {
                n.last_pos_save = Instant::now();
                n.max_time = n.max_time.max(t);
                ping = n.tracking.is_some() && n.last_track_ping.elapsed() > Duration::from_secs(40);
            }
            if ping {
                self.report_watch_time();
            }
        }
        // testing only: YT_TEST_NEXT=n presses "next" n times, 4 s into each video
        if let Some(n) = std::env::var("YT_TEST_NEXT").ok().and_then(|v| v.parse::<usize>().ok()) {
            let t = self.player.as_ref().map(|p| p.snapshot(|s| s.time)).unwrap_or(0.0);
            if self.played.len() <= n && t > 4.0 && self.now.as_ref().is_some_and(|n| n.watch.is_some()) {
                self.act(Act::PlayNext);
            }
        }
        // testing only: YT_TEST_POPOUT=1 pops the video out, YT_TEST_FROM_START=1 plays a live
        // stream from its beginning, 4 s into the video; YT_TEST_POPIN=n brings it back n s in
        {
            use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
            static DONE: AtomicU8 = AtomicU8::new(0);
            let t = self.player.as_ref().map(|p| p.snapshot(|s| s.time)).unwrap_or(0.0);
            let done = DONE.load(Relaxed);
            if t > 4.0 && done & 1 == 0 && std::env::var("YT_TEST_POPOUT").is_ok() {
                DONE.fetch_or(1, Relaxed);
                self.pop_out();
            }
            if t > 4.0 && done & 2 == 0 && std::env::var("YT_TEST_FROM_START").is_ok() {
                DONE.fetch_or(2, Relaxed);
                self.live_mode(true, 0.0);
            }
            // YT_TEST_REWIND=s seeks s seconds back from the live edge, 8 s into a live stream
            let rw = std::env::var("YT_TEST_REWIND").ok().and_then(|v| v.parse::<f64>().ok());
            if let (Some(rw), Some(p)) = (rw, self.player.as_ref()) {
                if t > 8.0 && done & 8 == 0 && crate::streams::live_dvr(&p.snapshot(|s| s.video_id.clone())).is_some() {
                    DONE.fetch_or(8, Relaxed);
                    p.seek_by(-rw);
                }
            }
            // YT_TEST_MINI=s goes back to the feed s seconds in (the video moves to the mini player)
            let mini = std::env::var("YT_TEST_MINI").ok().and_then(|v| v.parse::<f64>().ok());
            if done & 32 == 0 && mini.is_some_and(|m| t > m) && matches!(self.page, Page::Watch) {
                DONE.fetch_or(32, Relaxed);
                self.go_back();
            }
            // YT_TEST_CLOSE=s closes the video s seconds in (mpv should quit)
            let close = std::env::var("YT_TEST_CLOSE").ok().and_then(|v| v.parse::<f64>().ok());
            if done & 16 == 0 && close.is_some_and(|c| t > c) {
                DONE.fetch_or(16, Relaxed);
                self.close_video();
            }
            let back = std::env::var("YT_TEST_POPIN").ok().and_then(|v| v.parse::<f64>().ok());
            if done & 1 != 0 && done & 4 == 0 && back.is_some_and(|b| t > b) {
                DONE.fetch_or(4, Relaxed);
                self.pop_in();
            }
        }
        // the video window is made up front; mpv itself starts with the first video and quits
        // when the video is closed, so browsing doesn't hold its memory
        if !self.warmed && backend::HWND.load(std::sync::atomic::Ordering::Relaxed) != 0 {
            self.warmed = true;
            let hwnd = backend::HWND.load(std::sync::atomic::Ordering::Relaxed);
            if self.player.is_none() {
                self.player = Some(Player::new(hwnd));
            }
        }
        if self.signed_in && !self.settings.hide_home && self.feeds[FEED_RECS].loaded_at.is_none() && !self.feeds[FEED_RECS].loading && self.feeds[FEED_RECS].error.is_none() {
            self.load_account_feed(FEED_RECS, false);
        }
        // search suggestions, a moment after typing stops
        let q = self.search_text.trim().to_string();
        if self.search_focus_active() && q != self.sugg_for && self.sugg_at.elapsed() > Duration::from_millis(180) {
            self.sugg_for = q.clone();
            if q.is_empty() || yt::parse_link(&q).is_some() {
                self.suggestions.clear();
            } else {
                spawn(&self.tx, &self.wake, move || Msg::Suggest(q.clone(), yt::suggestions(&q)));
            }
        }
        if self.last_save.elapsed() > Duration::from_secs(2) {
            if self.settings_dirty {
                store::save_settings(&self.settings);
                self.settings_dirty = false;
            }
            if self.lib_dirty {
                store::save_library(&self.lib);
                self.lib_dirty = false;
            }
            self.last_save = Instant::now();
        }
        if self.settings_dirty || self.lib_dirty {
            self.ctx.request_repaint_after(Duration::from_secs(2));
        }
        // hourly feed refresh
        if !self.lib.subs.is_empty() && chrono::Utc::now().timestamp() - self.feed.updated > 3600 {
            self.refresh_feed();
        }
        // mouse movement (fullscreen controls auto-hide)
        if let Some(p) = self.ctx.input(|i| i.pointer.latest_pos()) {
            if p != self.last_mouse {
                self.last_mouse = p;
                self.mouse_moved = Instant::now();
            }
        }
    }

    pub fn search_focus_active(&self) -> bool {
        self.ctx.memory(|m| m.has_focus(egui::Id::new("search-box")))
    }

    pub fn flush(&mut self) {
        self.save_position();
        if let Some(n) = &self.now {
            if let Some(t) = n.tracking.clone() {
                let upto = self.player.as_ref().map(|p| p.snapshot(|s| s.time)).unwrap_or(0.0).max(n.max_time);
                t.watched(upto);
            }
        }
        store::save_settings(&self.settings);
        store::save_library(&self.lib);
    }
}

impl backend::App for App {
    fn logic(&mut self, ctx: &egui::Context) {
        while let Ok(m) = self.rx.try_recv() {
            self.handle(m);
        }
        self.images.poll();
        self.pal = theme::pal(ctx.global_style().visuals.dark_mode);
        self.tick();
        self.zoom();
        self.keys();
        self.ensure_loaded();
        self.sync_media();
    }

    fn ui(&mut self, ui: &mut egui::Ui) {
        self.draw(ui);
    }

    fn on_exit(&mut self) {
        // (full screen isn't the size to open at next time)
        if !self.fullscreen {
            crate::sys::save_placement();
        }
        self.flush();
        self.player = None;
    }

    fn overlays(&mut self) -> Vec<egui::Rect> {
        let mut v = std::mem::take(&mut self.overlay_rects);
        // last, so mpv draws it over the bars
        v.extend(self.seek_tip.take());
        v
    }

    fn corners(&mut self) -> Vec<[i32; 4]> {
        self.corners.as_ref().map(|c| c.parts()).unwrap_or_default()
    }

    fn corner_pixels(&mut self, parts: Vec<Vec<u32>>) {
        self.corner_parts = self.corners.take().map(|c| c.pictures(&parts)).unwrap_or_default();
    }

    fn overlay_pixels(&mut self, parts: Vec<([i32; 4], Vec<u8>)>) {
        let corners = std::mem::take(&mut self.corner_parts);
        let heat = self.heat_overlay.take();
        if parts.is_empty() {
            if let Some(pl) = &mut self.player {
                pl.set_overlays(corners.into_iter().chain(heat).collect());
            }
            return;
        }
        let [ox, oy] = self.overlay_origin;
        if let Some(pl) = &mut self.player {
            pl.set_overlays(parts.into_iter().map(|([x, y, w, h], px)| ([x - ox, y - oy, w, h], px)).chain(heat).collect());
        }
    }
}

fn feed_cache_path(kind: usize) -> std::path::PathBuf {
    crate::store::cache_dir().join(format!("account-feed-{kind}.json"))
}

fn load_feed_cache(kind: usize) -> Vec<Video> {
    std::fs::read(feed_cache_path(kind)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save_feed_cache(kind: usize, p: &yt::Page) {
    let videos: Vec<&Video> = p.items.iter().filter_map(|i| if let Item::Video(v) = i { Some(v) } else { None }).collect();
    if let Ok(b) = serde_json::to_vec(&videos) {
        let _ = std::fs::write(feed_cache_path(kind), b);
    }
}

impl App {
    /// The pop-out window: its buttons, and what its bar shows.
    fn popout_tick(&mut self) {
        use crate::popout::Event;
        for e in crate::popout::take_events() {
            match e {
                Event::Back => {
                    self.pop_in();
                    if !matches!(self.page, Page::Watch) {
                        self.go(Page::Watch);
                    }
                    let main = backend::HWND.load(std::sync::atomic::Ordering::Relaxed);
                    unsafe {
                        use windows_sys::Win32::UI::WindowsAndMessaging::{IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindow};
                        if IsIconic(main as _) != 0 {
                            ShowWindow(main as _, SW_RESTORE);
                        }
                        SetForegroundWindow(main as _);
                    }
                }
                Event::Close => self.close_video(),
                Event::TogglePause => {
                    if let Some(p) = &self.player {
                        p.toggle_pause();
                    }
                }
                Event::Moved(r) => {
                    self.settings.popout_rect = Some(r);
                    self.settings_dirty = true;
                }
            }
        }
        if self.popout.is_none() {
            return;
        }
        let (Some(now), Some(p)) = (&self.now, &self.player) else {
            self.pop_in();
            return;
        };
        let (paused, t, d, live, from_start) = p.snapshot(|s| (s.paused, s.time, s.duration, s.live, s.from_start));
        let status = if live && !from_start { "LIVE".to_string() } else { format!("{} / {}", crate::watch::clock(t), crate::watch::clock(d)) };
        let title = self.title_of(&now.video.clone()).into_owned();
        if let Some(po) = &self.popout {
            po.set_info(crate::popout::Info { title, paused, status });
        }
    }
}

/// Orders a subscriptions feed the way its page says: live now first, then newest uploads,
/// then upcoming premieres. YouTube may send it sorted by "relevance" instead. Uploads within
/// the same "x days ago" keep YouTube's order.
pub fn newest_first(items: &mut [Item]) {
    items.sort_by_cached_key(|i| match i {
        Item::Video(v) if v.live => (0, 0),
        Item::Video(v) => {
            let ts = if v.ts > 0 { v.ts } else { feed::approx_ts(&v.published) };
            if ts > 0 { (1, -ts) } else { (2, 0) }
        }
        _ => (1, 0),
    });
}

fn page_in<'a>(page: &'a mut Page, back: &'a mut [Page], forward: &'a mut [Page], pred: impl Fn(&Page) -> bool) -> Option<&'a mut Page> {
    std::iter::once(page).chain(back.iter_mut().rev()).chain(forward.iter_mut().rev()).find(|p| pred(p))
}

#[cfg(test)]
mod page_tests {
    use super::*;

    #[test]
    fn answers_reach_pages_left_with_back() {
        let list = |more_seq| Page::Playlist(PlaylistPage { id: String::new(), data: None, seq: 0, loading: false, more_seq, error: None });
        let (mut page, mut back, mut forward) = (Page::Home, vec![list(1)], vec![list(2)]);
        let mut has = |seq| page_in(&mut page, &mut back, &mut forward, |p| matches!(p, Page::Playlist(l) if l.more_seq == seq)).is_some();
        assert!(has(1), "in the back list");
        assert!(has(2), "in the forward list");
        assert!(!has(3));
    }
}

#[cfg(test)]
mod feed_tests {
    use super::*;

    fn page(ids: &[&str], cont: Option<&str>) -> yt::Page {
        yt::Page { items: ids.iter().map(|id| Item::Video(Video { id: id.to_string(), ..Default::default() })).collect(), cont: cont.map(str::to_string), ..Default::default() }
    }

    fn feed(cont: Option<&str>) -> AccountFeed {
        AccountFeed { page: page(&["a", "b"], cont), loaded_at: Some(Instant::now()), ..Default::default() }
    }

    #[test]
    fn reloading_all_never_follows_a_chip() {
        let chip = |label: &str, token: Option<&str>| yt::Chip { label: label.into(), token: token.map(str::to_string) };
        let mut f = feed(None);
        assert_eq!(f.first_page(), None);
        f.chips = vec![chip("All", None), chip("Gaming", Some("g"))];
        assert_eq!(f.first_page(), None);
        f.chip = 1;
        assert_eq!(f.first_page(), Some(More::Token("g".into())));
        // even when the first one has a list of its own
        f.chips[0].token = Some("other".into());
        f.chip = 0;
        assert_eq!(f.first_page(), None);
    }

    #[test]
    fn going_back_keeps_an_old_feed() {
        let Some(old) = Instant::now().checked_sub(Duration::from_secs(20 * 60)) else { return };
        let left = |items: &[&str]| AccountFeed { page: page(items, Some("t")), loaded_at: Some(old), shown_at: Some(old), ..Default::default() };
        // opened anew it's reloaded, gone back to it isn't, then or while it's on screen
        assert!(left(&["a"]).needs_load());
        let mut f = left(&["a"]);
        f.keep_place();
        assert!(!f.needs_load() && !f.needs_load());
        assert_eq!((f.page.items.len(), f.page.cont.as_deref()), (1, Some("t")));
        // that once only
        f.shown_at = Some(old);
        assert!(f.needs_load());
        // nothing to keep, or never loaded (last session's list): loaded
        let mut f = left(&[]);
        f.keep_place();
        assert!(f.needs_load());
        let mut f = AccountFeed { loaded_at: None, ..left(&["a"]) };
        f.keep_place();
        assert!(f.needs_load());
    }

    #[test]
    fn a_failure_keeps_the_place() {
        let mut f = feed(Some("t"));
        f.add_more(FEED_SUBS, Err("network".into()), false);
        assert_eq!(f.page.cont.as_deref(), Some("t"));
        assert!(f.has_more(FEED_SUBS) && f.retry_at.is_some());
        f.add_more(FEED_SUBS, Ok(page(&["c"], Some("t2"))), true);
        assert_eq!((f.page.items.len(), f.page.cont.as_deref(), f.retry_at), (3, Some("t2"), None));
        // it does stop when it never works
        for _ in 0..4 {
            f.add_more(FEED_SUBS, Err("network".into()), false);
        }
        assert!(!f.has_more(FEED_SUBS));
    }

    #[test]
    fn recommendations_go_on_past_the_last_page() {
        let mut f = feed(None);
        assert!(f.has_more(FEED_RECS) && !f.has_more(FEED_SUBS));
        assert_eq!(f.next_page(FEED_RECS), Some(More::Home));
        // the same list again: not followed to its end, but on to related videos
        f.add_more(FEED_RECS, Ok(page(&["a", "b"], Some("again"))), false);
        assert_eq!((f.page.items.len(), f.page.cont.as_deref()), (2, None));
        assert_eq!(f.next_page(FEED_RECS), Some(More::Related("a".into())));
        f.add_more(FEED_RECS, Ok(page(&["b", "c"], None)), true);
        assert_eq!((f.page.items.len(), f.dry), (3, 0));
        // each video once, the ones added too
        assert_eq!(f.next_page(FEED_RECS), Some(More::Related("b".into())));
        assert_eq!(f.next_page(FEED_RECS), Some(More::Related("c".into())));
        assert_eq!(f.next_page(FEED_RECS), None);
        assert!(!f.has_more(FEED_RECS));
        assert!(f.end_note().starts_with("No more"));
    }

    #[test]
    fn recommendations_stop_when_nothing_new_comes() {
        for r in [Ok(page(&["a"], Some("more"))), Err("network".to_string())] {
            let mut f = feed(Some("t"));
            let note = if r.is_ok() { "No more" } else { "Couldn't" };
            let mut n = 0;
            while f.has_more(FEED_RECS) {
                n += 1;
                assert!(n < 20, "never stops");
                f.add_more(FEED_RECS, r.clone(), false);
            }
            assert!(f.end_note().starts_with(note));
            f.left_the_end();
            assert!(f.has_more(FEED_RECS) && f.retry_at.is_none());
        }
    }
}

#[cfg(test)]
mod order_tests {
    use super::*;

    fn v(id: &str, published: &str, live: bool) -> Item {
        Item::Video(Video { id: id.into(), published: published.into(), live, ..Default::default() })
    }

    #[test]
    fn subscriptions_newest_first() {
        let mut items = vec![
            v("a", "16 hours ago", false),
            v("b", "4 days ago", false),
            v("c", "2 hours ago", false),
            v("d", "Scheduled for 12/19/26, 8:00 AM", false),
            v("e", "", true),
            v("f", "Streamed 20 minutes ago", false),
            v("g", "15 hours ago", false),
            v("h", "1 week ago", false),
        ];
        newest_first(&mut items);
        let ids: Vec<&str> = items.iter().map(|i| if let Item::Video(v) = i { v.id.as_str() } else { "" }).collect();
        assert_eq!(ids, ["e", "f", "c", "g", "a", "b", "h", "d"]);
    }
}

#[cfg(test)]
mod key_tests {
    use super::*;

    #[test]
    fn shift_makes_comma_and_period_change_the_speed() {
        let press = |key: Key, modifiers: egui::Modifiers| {
            let mut i = egui::InputState::default();
            i.events.push(egui::Event::Key { key, physical_key: Some(key), pressed: true, repeat: false, modifiers });
            comma_period(&mut i)
        };
        assert_eq!(press(Key::Period, egui::Modifiers::SHIFT), (None, Some(0.25)));
        assert_eq!(press(Key::Comma, egui::Modifiers::SHIFT), (None, Some(-0.25)));
        assert_eq!(press(Key::Period, egui::Modifiers::NONE), (Some("frame-step"), None));
        assert_eq!(press(Key::Comma, egui::Modifiers::NONE), (Some("frame-back-step"), None));
    }
}
