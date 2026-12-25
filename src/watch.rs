//! The watch page: the video (an mpv child window placed over a rect we reserve), our own
//! controls with SponsorBlock segments and chapters on the seek bar, the info / dislikes /
//! description / comments, related videos, the mini player and full screen.

use crate::app::{Act, App, Page, UP_NEXT};
use crate::bidi::{self, Tip};
use crate::ext::{self, Category, SegAction};
use crate::theme::{self, bold, font, icon, icon_font};
use crate::tools::Format;
use crate::views::{appear, centered_note, icon_button, pill, quality_label, skeleton, skeleton_rows, spinner};
use crate::yt::{Comment, Item, Video};
use egui::{Align2, Color32, Id, Rect, Sense, Stroke, Ui, pos2, vec2};
use serde_json::json;

const CONTROLS_H: f32 = 58.0;
/// The video's corner radius, as on youtube.com.
pub const ROUND: f32 = 12.0;

pub fn clock(t: f64) -> String {
    let t = t.max(0.0) as u64;
    if t >= 3600 { format!("{}:{:02}:{:02}", t / 3600, (t / 60) % 60, t % 60) } else { format!("{}:{:02}", t / 60, t % 60) }
}

/// What the controls need from the player, copied out once per frame.
#[derive(Clone, Default)]
struct Snap {
    has_player: bool,
    time: f64,
    duration: f64,
    paused: bool,
    speed: f64,
    volume: f64,
    muted: bool,
    eof: bool,
    loading: bool,
    buffering: bool,
    cache_end: f64,
    chapters: Vec<crate::player::Chapter>,
    has_subs: bool,
    subs_on: bool,
    loops: bool,
    error: Option<String>,
    segments: Vec<(ext::Segment, SegAction)>,
    last_skip: Option<crate::player::Skip>,
    live: bool,
    /// a live stream playing from its beginning
    from_start: bool,
    /// the picture's height (1080 for 1080p)
    height: i64,
}

impl App {
    fn snap(&self) -> Snap {
        let Some(p) = &self.player else { return Snap { error: self.player_error.clone(), ..Default::default() } };
        // at a live stream's live edge, the seek bar spans what can be rewound, and we're at its end
        let dvr = p.snapshot(|s| (s.live && !s.from_start).then(|| crate::streams::live_dvr(&s.video_id)).flatten());
        p.snapshot(|s| Snap {
            has_player: true,
            time: dvr.unwrap_or(s.time),
            duration: dvr.unwrap_or(if s.duration > 0.0 { s.duration } else { self.now.as_ref().map(|n| n.video.duration_secs()).unwrap_or(0.0) }),
            paused: s.paused,
            speed: s.speed,
            volume: s.volume,
            muted: s.muted,
            eof: s.eof,
            loading: s.loading,
            buffering: s.buffering,
            cache_end: s.cache_end,
            chapters: s.chapters.clone(),
            has_subs: s.has_subs,
            subs_on: s.subs_on,
            loops: s.loops,
            error: s.error.clone().or_else(|| self.player_error.clone()),
            segments: s.segments.clone(),
            last_skip: s.last_skip.clone(),
            live: s.live || self.now.as_ref().is_some_and(|n| n.video.live),
            from_start: s.from_start,
            height: s.size.1,
        })
    }

    pub fn watch_page(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let p = self.pal;
        let r = ui.max_rect();
        if self.now.is_none() {
            centered_note(ui, p, icon::PLAY, "Nothing playing", "Pick a video to watch.");
            return;
        }
        if self.short_playing() && r.height() >= 360.0 {
            self.shorts_page(ui, acts);
            return;
        }
        let pad = 24.0;
        let theater = self.settings.theater || r.width() < 1000.0;
        let local = self.now.as_ref().is_some_and(|n| !n.video.on_youtube());
        let hide_related = self.settings.hide_related || local;
        let side_w = if hide_related || r.width() < 1000.0 { 0.0 } else { (r.width() * 0.3).clamp(340.0, 420.0) };
        let (video, lower) = if self.settings.theater {
            // as tall as the window allows, at 16:9; scrolling down first makes it smaller, to
            // bring up what's below
            let (tall, short) = theater_heights(r.size());
            let room = tall - short;
            let fold = self.theater_fold(ui, r, tall, room, side_w + pad);
            let h = tall - fold;
            let video = Rect::from_min_size(pos2(r.center().x - h * 8.0 / 9.0, r.top()), vec2(h * 16.0 / 9.0, h));
            // (a few points left under the controls stay empty, not a sliver of the page)
            let left = r.height() - tall - CONTROLS_H;
            let gap = if room > 0.0 && (0.0..60.0).contains(&left) { left * (1.0 - fold / room) } else { 0.0 };
            (video, Rect::from_min_max(pos2(r.left(), video.bottom() + CONTROLS_H + gap), r.max))
        } else if theater {
            let h = (r.width() * 9.0 / 16.0).min(r.height() * 0.72).max(200.0);
            let video = Rect::from_min_size(r.min, vec2(r.width(), h));
            (video, Rect::from_min_max(pos2(r.left(), video.bottom() + CONTROLS_H), r.max))
        } else {
            let w = r.width() - pad * 2.0 - if side_w > 0.0 { side_w + pad } else { 0.0 };
            let h = (w * 9.0 / 16.0).min(r.height() * 0.66).max(180.0);
            // when the height is capped (a wide, short window), narrow the player to 16:9
            // too, or the video gets black bars at its sides; player + related stay centered
            let vw = (h * 16.0 / 9.0).min(w);
            let video = Rect::from_min_size(r.min + vec2(pad + (w - vw) / 2.0, pad * 0.5), vec2(vw, h));
            (video, Rect::from_min_max(pos2(r.left(), video.bottom() + CONTROLS_H), r.max))
        };
        // scrolled down to the comments, the video moves out of their way: to the top of the
        // related videos' column, or (without one) it gets smaller where it is
        let (full, full_lower) = (video, lower);
        let column = (side_w > 0.0).then(|| if theater { r.right() - pad - side_w } else { full.right() + pad });
        let small = match column {
            Some(x) => Rect::from_min_size(pos2(x, r.top() + pad * 0.5), vec2(side_w, side_w * 9.0 / 16.0)),
            None => {
                let h = (r.height() * 0.3).clamp(150.0, 320.0).min(full.width() * 9.0 / 16.0);
                Rect::from_center_size(pos2(full.center().x, r.top() + pad * 0.5 + h / 2.0), vec2(h * 16.0 / 9.0, h))
            }
        };
        let dock_key = Id::new("video-docked");
        let docked = self.settings.shrink_video && small.height() < full.height() * 0.8 && ui.data(|d| d.get_temp(dock_key)).unwrap_or(false);
        let dock = ui.ctx().animate_bool_with_time_and_easing(dock_key.with("anim"), docked, 0.22, egui::emath::easing::cubic_in_out);
        let video = full.lerp_towards(&small, dock);
        // (the column reaches up to the top when the video is beside it)
        let top = if column.is_some() { r.top() } else { small.bottom() + CONTROLS_H };
        let lower = Rect::from_min_max(pos2(lower.left(), egui::lerp(lower.top()..=top, dock)), lower.max);
        self.video_round = [ROUND * if theater { dock } else { 1.0 }; 2];
        let controls = Rect::from_min_size(pos2(video.left(), video.bottom()), vec2(video.width(), CONTROLS_H));
        // ambient mode: the video's colors glow around the player (not in theater mode,
        // where the player spans the window)
        let mut glow = None;
        if self.settings.ambient && !theater && self.popout.is_none() {
            if let Some(g) = self.ambient_glow(ui.ctx()) {
                let whole = Rect::from_min_max(video.min, controls.max);
                // the glow reaches up behind the top bar (which has no fill), so there's no
                // hard edge where the page starts
                let bounds = Rect::from_min_max(pos2(r.left(), ui.ctx().content_rect().top()), r.max);
                let mut painter = ui.painter().clone();
                painter.set_clip_rect(bounds);
                let strength = if p.dark { 0.6 } else { 0.4 };
                crate::look::ambient(&painter, whole, video, bounds, &g, strength, p.dark);
                glow = Some((whole, video, bounds, g, strength));
            }
        }
        self.video_area(ui, video, acts);
        self.controls_in_glow = dock > 0.0 || self.settings.ambient && !theater && self.popout.is_none();
        {
            // moving, they fade out and back in: the small player has fewer
            let mut c = ui.new_child(egui::UiBuilder::new().max_rect(controls).id_salt("watch-controls"));
            if dock > 0.0 && dock < 1.0 {
                c.multiply_opacity((dock * 2.0 - 1.0).abs());
            }
            self.controls(&mut c, controls, dock > 0.5, acts);
        }
        self.controls_in_glow = false;

        // below the player: info + comments, related on the right
        let (info, side) = if theater {
            let sw = if side_w > 0.0 { side_w } else { 0.0 };
            let info = Rect::from_min_max(lower.min + vec2(pad, 0.0), pos2(lower.right() - pad - if sw > 0.0 { sw + pad } else { 0.0 }, lower.bottom()));
            let y = egui::lerp(full_lower.top()..=small.bottom() + CONTROLS_H, dock) + 8.0;
            let side = Rect::from_min_max(pos2(lower.right() - pad - sw, y.min(lower.bottom())), pos2(lower.right() - pad, lower.bottom()));
            (info, (sw > 0.0).then_some(side))
        } else {
            let info = Rect::from_min_max(pos2(full.left(), lower.top()), pos2(full.right(), lower.bottom()));
            let y = r.top() + egui::lerp(pad * 0.5..=small.bottom() + CONTROLS_H + 8.0 - r.top(), dock);
            let side = Rect::from_min_max(pos2(full.right() + pad, y), pos2(full.right() + pad + side_w, r.bottom()));
            (info, (side_w > 0.0).then_some(side))
        };
        // the wheel over the info column, when that has nothing (more) to scroll, scrolls the
        // related videos instead, so the page always moves under the wheel
        let wheel = ui.input(|i| i.smooth_scroll_delta.y);
        let hover = ui.input(|i| i.pointer.hover_pos());
        // the wheel over the player scrolls the page under it, like anywhere else (unless
        // it's set to change the volume); popups over the player keep their own wheel
        let over_player = !self.settings.wheel_volume
            && hover.is_some_and(|pos| Rect::from_min_max(video.min, controls.max).contains(pos))
            && ui.ctx().layer_id_at(hover.unwrap_or_default()).is_none_or(|l| l.order == egui::Order::Background);
        let over_info = over_player || hover.is_some_and(|pos| info.contains(pos));
        let mut forward = 0.0;
        {
            let mut c = ui.new_child(egui::UiBuilder::new().max_rect(info).id_salt("watch-info"));
            c.set_clip_rect(info);
            if self.page_fade < 1.0 {
                c.multiply_opacity(self.page_fade);
            }
            let single = side.is_none() && !hide_related;
            let key = Id::new("info-offset");
            let mut area = egui::ScrollArea::vertical().id_salt(("info", self.now.as_ref().map(|n| n.video.id.clone()))).auto_shrink([false, false]);
            if over_player && wheel != 0.0 {
                // (offset, how far it can scroll) as of the last frame: never ask for an offset
                // past the end, or the column bounces as egui pulls it back
                let (prev, room): (f32, f32) = ui.data(|d| d.get_temp(key)).unwrap_or((0.0, 0.0));
                let target = (prev - wheel).clamp(0.0, room.max(0.0));
                if (target - prev).abs() > 0.1 {
                    area = area.vertical_scroll_offset(target);
                }
            }
            self.comments_y = None;
            // where the video makes room: the comments' heading is halfway up the column
            let dock_at = |y: f32| (y - full_lower.height() * 0.5).max(60.0);
            let out = area.show(&mut c, |ui| {
                ui.set_width(info.width() - 4.0);
                self.info(ui, acts);
                if single {
                    ui.add_space(16.0);
                    self.related(ui, acts, true);
                }
                // (after the playlist's own list, which would take the scroll)
                self.scroll_keys(ui);
                let near_bottom = ui.clip_rect().bottom() + 600.0 > ui.min_rect().bottom();
                if near_bottom && !self.settings.hide_comments {
                    acts.push(Act::MoreComments);
                }
                // the column got taller: with few comments (or while they load) it must still
                // scroll as far, or the video would jump back and forth
                if let Some(y) = self.comments_y.filter(|_| docked) {
                    let short = dock_at(y) + 1.0 + r.bottom() - top - ui.min_rect().height();
                    if short > 0.0 {
                        ui.add_space(short);
                    }
                }
            });
            let at = out.state.offset().y;
            let dock_now = self.comments_y.is_some_and(|y| at > dock_at(y) - if docked { 40.0 } else { 0.0 });
            if dock_now != docked {
                ui.data_mut(|d| d.insert_temp(dock_key, dock_now));
                ui.ctx().request_repaint();
            }
            let room = out.content_size.y - out.inner_rect.height();
            ui.data_mut(|d| d.insert_temp(key, (out.state.offset().y, room)));
            // scrolled: the column's top edge, under the player, fades instead of cutting off
            let amb = glow.as_ref().map(|(w, h, b, g, s)| crate::look::Ambient { glow_rect: *w, hole: *h, bounds: *b, glow: g, strength: *s, dark: p.dark });
            let strip = Rect::from_min_size(info.min, vec2(info.width(), 28.0));
            crate::look::fade_top(ui.painter(), strip, p.bg, self.backdrop.as_ref(), amb.as_ref(), (out.state.offset().y / 28.0).min(1.0));
            let stuck = room <= 1.0 || (wheel < 0.0 && out.state.offset().y >= room - 1.0) || (wheel > 0.0 && out.state.offset().y <= 0.5);
            if over_info && wheel != 0.0 && stuck {
                forward = wheel;
            }
        }
        if let Some(side) = side {
            let mut c = ui.new_child(egui::UiBuilder::new().max_rect(side).id_salt("watch-side"));
            // the related videos fade in as they arrive (per video)
            let vid = self.now.as_ref().map(|n| n.video.id.clone()).unwrap_or_default();
            if self.now.as_ref().is_some_and(|n| n.watch.is_some()) {
                let a = appear(&c, Id::new(("related-in", &vid)), 0.3).min(self.page_fade);
                if a < 1.0 {
                    c.multiply_opacity(a);
                }
            }
            c.set_clip_rect(side.expand2(vec2(6.0, 0.0)));
            let key = Id::new("related-offset");
            let mut area = egui::ScrollArea::vertical().id_salt(("related", self.now.as_ref().map(|n| n.video.id.clone()))).auto_shrink([false, false]);
            if std::mem::take(&mut self.related_to_top) {
                area = area.vertical_scroll_offset(0.0);
            } else if forward != 0.0 {
                let (prev, room): (f32, f32) = ui.data(|d| d.get_temp(key)).unwrap_or((0.0, 0.0));
                let target = (prev - forward).clamp(0.0, room.max(0.0));
                if (target - prev).abs() > 0.1 {
                    area = area.vertical_scroll_offset(target);
                }
            }
            let out = area.show(&mut c, |ui| {
                ui.set_width(side.width() - 6.0);
                self.related(ui, acts, false);
            });
            let room = out.content_size.y - out.inner_rect.height();
            ui.data_mut(|d| d.insert_temp(key, (out.state.offset().y, room)));
            let amb = glow.as_ref().map(|(w, h, b, g, s)| crate::look::Ambient { glow_rect: *w, hole: *h, bounds: *b, glow: g, strength: *s, dark: p.dark });
            let strip = Rect::from_min_size(side.min - vec2(6.0, 0.0), vec2(side.width() + 12.0, 28.0));
            crate::look::fade_top(ui.painter(), strip, p.bg, self.backdrop.as_ref(), amb.as_ref(), (out.state.offset().y / 28.0).min(1.0));
        }
    }

    /// Theater mode: how much shorter than its tallest the player is, of `room` at most. Takes
    /// the scrolling for it: down before the page below scrolls, up once that's at its top.
    fn theater_fold(&self, ui: &Ui, r: Rect, tall: f32, room: f32, side_w: f32) -> f32 {
        let key = Id::new("theater-fold");
        let video = self.now.as_ref().map(|n| n.video.id.clone()).unwrap_or_default();
        // (each video starts tall)
        let old = ui.data(|d| d.get_temp::<(String, f32)>(key)).filter(|(id, _)| *id == video).map_or(0.0, |(_, f)| f).clamp(0.0, room);
        let mut fold = old;
        let offset = |k: &str| ui.data(|d| d.get_temp::<(f32, f32)>(Id::new(k))).map_or(0.0, |(at, _)| at);
        let info_at_top = offset("info-offset") <= 0.5;
        let ctx = ui.ctx();
        let hover = ui.input(|i| i.pointer.hover_pos()).filter(|p| r.contains(*p) && ctx.layer_id_at(*p).is_none_or(|l| l.order == egui::Order::Background));
        if let Some(pos) = hover {
            let h = tall - old;
            let over_video = pos.y < r.top() + h && (pos.x - r.center().x).abs() < h * 8.0 / 9.0;
            let over_side = pos.y > r.top() + h + CONTROLS_H && pos.x > r.right() - side_w;
            let at_top = info_at_top && (!over_side || offset("related-offset") <= 0.5);
            let dy = ui.input(|i| i.smooth_scroll_delta.y);
            // (the wheel may be set to change the volume over the video)
            if !(over_video && self.settings.wheel_volume) {
                let (f, rest) = fold_scroll(old, room, dy, at_top);
                fold = f;
                ui.input_mut(|i| i.smooth_scroll_delta.y = rest);
            }
        }
        if !ctx.egui_wants_keyboard_input() && !egui::Popup::is_any_open(ctx) && !self.show_keys {
            let none = egui::Modifiers::NONE;
            if fold < room && ui.input_mut(|i| i.consume_key(none, egui::Key::PageDown)) || ui.input(|i| i.key_pressed(egui::Key::End)) {
                fold = room;
            } else if fold > 0.0 && info_at_top && ui.input_mut(|i| i.consume_key(none, egui::Key::PageUp)) {
                fold = 0.0;
            }
        }
        ui.data_mut(|d| d.insert_temp(key, (video, fold)));
        if fold != old {
            ctx.request_repaint();
        }
        fold
    }

    /// YouTube's Shorts player: the tall video, its buttons beside it (like, dislike, comments,
    /// share, more), the channel and title under it, and Up / Down to the Short before or
    /// after (also the wheel and the ↑ / ↓ keys). Comments open in a panel on the right.
    fn shorts_page(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let p = self.pal;
        let r = ui.max_rect();
        let st = self.snap();
        let Some(now) = self.now.as_ref() else { return };
        let video_v = now.video.clone();
        let watch = now.watch.clone().unwrap_or_default();
        let votes = now.votes.clone();
        let liked = now.liked;
        let comments_count = now.comments.as_ref().map(|c| c.count.clone()).unwrap_or_default();
        let panel_w = if self.shorts_comments && !self.settings.hide_comments { (r.width() * 0.36).clamp(320.0, 460.0) } else { 0.0 };
        let (actions_w, info_h, nav_w) = (72.0, 106.0, 72.0);
        let h = (r.height() - 20.0 - info_h).max(240.0);
        let w = h * 9.0 / 16.0;
        // the video and its buttons, centered in the room the comments and the arrows leave
        let room = r.width() - panel_w - nav_w;
        let total = w + 14.0 + actions_w;
        let left = r.left() + ((room - total) / 2.0).max(16.0);
        let video = Rect::from_min_size(pos2(left, r.top() + 12.0), vec2(w, h));
        self.video_round = [12.0; 2];
        self.video_area(ui, video, acts);
        // the seek bar right under it
        let seek = Rect::from_min_size(pos2(video.left(), video.bottom() + 2.0), vec2(w, 16.0));
        self.seekbar(ui, seek, &st, acts);
        // the channel (with Subscribe) and the title
        let mut y = seek.bottom() + 6.0;
        let avatar = if watch.avatar.is_empty() { video_v.avatar.clone() } else { watch.avatar.clone() };
        let channel = if video_v.channel.is_empty() { watch.video.channel.clone() } else { video_v.channel.clone() };
        let channel_id = if video_v.channel_id.is_empty() { watch.video.channel_id.clone() } else { video_v.channel_id.clone() };
        let ar = Rect::from_min_size(pos2(video.left(), y), vec2(30.0, 30.0));
        self.avatar(ui, ar, &avatar, &channel);
        let sub_w = crate::views::subscribe_w(false);
        let name_r = crate::views::line_at(ui, pos2(ar.right() + 10.0, y + 6.0), &channel, bold(14.5), p.text, (w - 50.0 - sub_w).max(40.0));
        let cresp = ui.interact(ar.union(name_r), Id::new("short-channel"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        if cresp.clicked() && !channel_id.is_empty() {
            acts.push(Act::Channel(channel_id.clone()));
        }
        if !channel_id.is_empty() {
            let subbed = watch.subscribed.filter(|_| self.signed_in).unwrap_or_else(|| self.lib.subscribed(&channel_id));
            match crate::views::subscribe_button(ui, pos2(name_r.right() + 12.0, y), 30.0, subbed, p).1 {
                Some(true) => acts.push(Act::Subscribe(crate::yt::ChannelItem { id: channel_id.clone(), name: channel.clone(), avatar: avatar.clone(), ..Default::default() })),
                Some(false) => acts.push(Act::Unsubscribe(channel_id.clone())),
                None => {}
            }
        }
        y += 38.0;
        let title = self.title_of(&video_v).into_owned();
        let g = crate::bidi::galley(ui.painter(), &title, bold(15.0), p.text, w, 2);
        ui.painter().galley(pos2(crate::bidi::draw_x(&g, video.left(), video.right()), y), g, p.text);

        // the buttons beside the video, from its bottom up, as on YouTube
        let bx = video.right() + 14.0 + actions_w / 2.0;
        let likes = votes.as_ref().map(|v| ext::compact(v.likes)).filter(|_| watch.likes.is_empty()).unwrap_or_else(|| watch.likes.clone());
        let dislikes = votes.as_ref().filter(|_| self.settings.dislikes).map(|v| ext::compact(v.dislikes)).unwrap_or_else(|| "Dislike".into());
        let count = |c: &str| c.split_whitespace().next().unwrap_or("").to_string();
        let mut buttons: Vec<(&str, String, &str)> = vec![
            (if liked == Some(true) { icon::LIKE_ON } else { icon::LIKE }, if likes.is_empty() { "Like".into() } else { likes }, "like"),
            (if liked == Some(false) { icon::DISLIKE_ON } else { icon::DISLIKE }, dislikes, "dislike"),
            (icon::COMMENTS, if comments_count.is_empty() { "Comments".into() } else { count(&comments_count) }, "comments"),
            (icon::SHARE, "Share".into(), "share"),
            (icon::MORE, String::new(), "more"),
        ];
        if self.settings.hide_comments {
            buttons.retain(|b| b.2 != "comments");
            self.shorts_comments = false;
        }
        let step = 76.0;
        let mut by = video.bottom() - 30.0 - step * (buttons.len() as f32 - 1.0);
        for (ic, label, what) in buttons {
            let c = pos2(bx, by);
            let br = Rect::from_center_size(c, vec2(48.0, 48.0));
            let resp = ui.interact(br, Id::new(("short-btn", what)), Sense::click());
            let hv = crate::views::hover_fade(ui, resp.id, resp.hovered());
            let on = what == "comments" && self.shorts_comments;
            ui.painter().circle_filled(c, 24.0, if on { p.chip_on } else { crate::views::lerp_color(p.surface, p.line, hv) });
            ui.painter().text(c, Align2::CENTER_CENTER, ic, icon_font(19.0), if on { p.chip_on_text } else { p.text });
            if !label.is_empty() {
                ui.painter().text(pos2(c.x, br.bottom() + 4.0), Align2::CENTER_TOP, &label, bold(12.5), p.text);
            }
            match what {
                "like" | "dislike" if self.signed_in => {
                    let want = what == "like";
                    if resp.on_hover_text(if want { "I like this" } else { "I dislike this" }).clicked() {
                        acts.push(Act::Rate(if liked == Some(want) { None } else { Some(want) }));
                    }
                }
                "comments" => {
                    if resp.on_hover_text("Comments").clicked() {
                        self.shorts_comments = !self.shorts_comments;
                    }
                }
                "share" => {
                    if resp.on_hover_text("Copy link").clicked() {
                        acts.push(Act::Copy(format!("https://youtube.com/shorts/{}", video_v.id)));
                    }
                }
                "more" => {
                    let resp = resp.on_hover_text("More");
                    egui::Popup::menu(&resp).show(|ui| self.video_menu(ui, &video_v, acts, false));
                }
                _ => {}
            }
            by += step;
        }

        // Up / Down, at the right edge
        let nx = r.right() - panel_w - nav_w / 2.0;
        for (dir, ic, tip) in [(-1, icon::UP, "Previous (↑)"), (1, icon::DOWN, "Next (↓)")] {
            let c = pos2(nx, r.center().y + dir as f32 * 32.0);
            let br = Rect::from_center_size(c, vec2(52.0, 52.0));
            if self.short_at(dir).is_some() {
                let resp = ui.interact(br, Id::new(("short-nav", dir)), Sense::click());
                let hv = crate::views::hover_fade(ui, resp.id, resp.hovered());
                ui.painter().circle_filled(c, 26.0, crate::views::lerp_color(p.surface, p.line, hv));
                ui.painter().text(c, Align2::CENTER_CENTER, ic, icon_font(18.0), p.text);
                if resp.on_hover_text(tip).clicked() {
                    self.step_short(dir);
                }
            }
        }

        // the wheel over the video or the page goes to the next / previous one (a whole
        // notch's worth, then a pause, so one swipe is one Short)
        let hover = ui.input(|i| i.pointer.hover_pos());
        // (the video keeps the wheel when it's set to change the volume)
        let over_page = hover.is_some_and(|h| r.contains(h) && h.x < r.right() - panel_w && !(self.settings.wheel_volume && video.contains(h))) && ui.ctx().layer_id_at(hover.unwrap_or_default()).is_none_or(|l| l.order == egui::Order::Background);
        let dy: f32 = ui.input(|i| {
            i.raw.events.iter().map(|e| match e {
                egui::Event::MouseWheel { unit, delta, .. } => delta.y * match unit {
                    egui::MouseWheelUnit::Point => 1.0,
                    egui::MouseWheelUnit::Line => 50.0,
                    egui::MouseWheelUnit::Page => 500.0,
                },
                _ => 0.0,
            }).sum()
        });
        let quiet = ui.input(|i| i.time) - ui.data(|d| d.get_temp::<f64>(Id::new("short-wheel-at")).unwrap_or(0.0)) > 0.45;
        if over_page && dy != 0.0 {
            self.shorts_wheel += dy;
            if quiet && self.shorts_wheel.abs() >= 40.0 {
                let dir = if self.shorts_wheel < 0.0 { 1 } else { -1 };
                self.shorts_wheel = 0.0;
                let now = ui.input(|i| i.time);
                ui.data_mut(|d| d.insert_temp(Id::new("short-wheel-at"), now));
                self.step_short(dir);
            } else if !quiet {
                self.shorts_wheel = 0.0;
            }
        }

        // comments, in a panel on the right
        if self.shorts_comments {
            let pr = Rect::from_min_max(pos2(r.right() - panel_w, r.top() + 12.0), pos2(r.right() - 16.0, r.bottom() - 12.0));
            ui.painter().rect(pr, 12.0, p.bg, Stroke::new(1.0, p.line), egui::StrokeKind::Inside);
            let mut c = ui.new_child(egui::UiBuilder::new().max_rect(pr.shrink(14.0)).id_salt("short-comments"));
            c.set_clip_rect(pr.shrink(2.0));
            // ("N Comments" and Sort by head the list; Close goes on that row)
            let close = Rect::from_center_size(pos2(pr.right() - 30.0, pr.top() + 30.0), vec2(36.0, 36.0));
            egui::ScrollArea::vertical().id_salt(("short-comments", &video_v.id)).auto_shrink([false, false]).show(&mut c, |ui| {
                ui.set_width(pr.width() - 32.0);
                self.comments(ui, acts);
                if ui.clip_rect().bottom() + 600.0 > ui.min_rect().bottom() {
                    acts.push(Act::MoreComments);
                }
            });
            if icon_button(ui, close, icon::CLOSE, 12.0, p, "Close").clicked() {
                self.shorts_comments = false;
            }
        }
    }

    /// The video rect: mpv draws here. Clicks and the wheel come to us (the video window
    /// is input-transparent).
    /// The glow's colors: the video's at this moment (from its storyboard, the seek bar's
    /// preview frames), else its thumbnail's; a change fades in over a moment.
    fn ambient_glow(&mut self, ctx: &egui::Context) -> Option<std::sync::Arc<crate::images::Glow>> {
        use std::sync::Arc;
        let id = self.now.as_ref().filter(|n| n.video.on_youtube()).map(|n| n.video.id.clone())?;
        let st = self.snap();
        let live = crate::streams::storyboard(&id).filter(|_| st.duration > 0.0).and_then(|sb| {
            let (url, col, row) = sb.frame(st.time, st.duration);
            self.images.glow_tile(&url, col, row, sb.w, sb.h).map(|g| (format!("{url}#{col}.{row}"), g))
        });
        let thumb = format!("https://i.ytimg.com/vi/{id}/mqdefault.jpg");
        let target = live.or_else(|| self.images.glow(&thumb).map(|g| (thumb, g)));
        let now = ctx.input(|i| i.time);
        if let Some((key, g)) = target {
            if key != self.glow_key {
                // a new video starts from its own colors, not the last one's
                // (storyboard and thumbnail URLs both have the video's id in them)
                self.glow_from = if self.glow_key.contains(&id) { self.glow_shown.clone() } else { None };
                self.glow_key = key;
                self.glow_to = Some(g);
                self.glow_since = now;
            }
        }
        let to = self.glow_to.clone()?;
        // (in steps: it's a soft blur, and each step redraws most of the window)
        let step = 1.0 / 15.0;
        let k = (((now - self.glow_since) / step).floor() * step / 0.9) as f32;
        let shown = match &self.glow_from {
            Some(from) if k < 1.0 => {
                ctx.request_repaint_after(std::time::Duration::from_secs_f64(step));
                let e = k * k * (3.0 - 2.0 * k);
                Arc::new(crate::images::Glow::mix(from, &to, e))
            }
            _ => to,
        };
        self.glow_shown = Some(shown.clone());
        Some(shown)
    }

    fn video_area(&mut self, ui: &mut Ui, r: Rect, acts: &mut Vec<Act>) {
        let p = self.pal;
        let st = self.snap();
        // (full screen with the video showing: nothing under the bars mpv draws, so their
        // see-through parts stay see-through)
        if !(self.fullscreen && self.overlay_video) {
            // (just inside the video's round corners, whose edge blends with the page: see
            // `Corners`)
            let round = self.video_round[0];
            let inset = if round > 0.0 && self.popout.is_none() && st.error.is_none() { 1.5 } else { 0.0 };
            ui.painter().rect_filled(r.shrink(inset), (round - inset).max(0.0), Color32::BLACK);
        }
        if self.popout.is_some() {
            // the video is in the pop-out window
            let c = r.center();
            ui.painter().text(c - vec2(0.0, 52.0), Align2::CENTER_CENTER, icon::POPOUT, icon_font(34.0), Color32::from_gray(150));
            ui.painter().text(c - vec2(0.0, 10.0), Align2::CENTER_CENTER, "Playing in the pop-out player", bold(16.0), Color32::from_gray(220));
            if crate::views::pill(ui, Rect::from_center_size(c + vec2(0.0, 32.0), vec2(150.0, 34.0)), "Bring it back", true, p).clicked() {
                acts.push(Act::PopIn);
            }
            return;
        }
        if let Some(err) = &st.error {
            let mut c = ui.new_child(egui::UiBuilder::new().max_rect(r.shrink(30.0)));
            c.vertical_centered(|ui| {
                ui.add_space((r.height() / 2.0 - 90.0).max(0.0));
                ui.label(egui::RichText::new(icon::PLAY).font(icon_font(34.0)).color(theme::hex(0x777777)));
                ui.label(egui::RichText::new("This video can't be played here").font(bold(18.0)).color(Color32::WHITE));
                ui.label(egui::RichText::new(err).color(theme::hex(0xaaaaaa)));
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    let buttons = if self.now.as_ref().is_some_and(|n| n.video.on_youtube()) { 240.0 } else { 80.0 };
                    ui.add_space((ui.available_width() - buttons) / 2.0);
                    if ui.button(format!("{}  Retry", icon::REFRESH)).clicked() {
                        self.player_error = None;
                        self.reload_current();
                    }
                    if let Some(n) = self.now.as_ref().filter(|n| n.video.on_youtube()) {
                        if ui.button(format!("{}  Open in browser", icon::EXPAND)).clicked() {
                            acts.push(Act::Browser(n.video.url()));
                        }
                    }
                });
            });
            return;
        }
        self.video_rect = Some(r);
        let resp = ui.interact(r, Id::new("video"), Sense::click());
        if resp.double_clicked() {
            let on = !self.fullscreen;
            self.set_fullscreen(on);
            if let Some(pl) = &self.player {
                pl.toggle_pause(); // undo the first click's pause
            }
        } else if resp.clicked() {
            if let Some(pl) = &self.player {
                if st.eof {
                    pl.seek_to(0.0);
                    pl.set("pause", json!(false));
                } else {
                    pl.toggle_pause();
                }
            }
        }
        if resp.hovered() && self.settings.wheel_volume {
            let dy = wheel(ui);
            if dy != 0.0 {
                let shift = ui.input(|i| i.modifiers.shift);
                if shift {
                    let s = self.current_speed();
                    self.set_speed(s + if dy > 0.0 { 0.25 } else { -0.25 });
                } else {
                    self.change_volume(if dy > 0.0 { 5.0 } else { -5.0 });
                }
            }
        }
        if !st.has_player {
            spinner(ui, r.center(), p);
        }
        if r.width() > 300.0 {
            self.sb_button(ui, r, &st);
        }
        self.up_next_card(ui, r, acts);
    }

    /// The video ended and another follows: which, when, and a way to say no.
    fn up_next_card(&mut self, ui: &mut Ui, video: Rect, acts: &mut Vec<Act>) {
        let Some(at) = self.up_next else { return };
        let Some((next, _)) = self.next_video() else { return };
        let left = UP_NEXT.as_secs_f32() - at.elapsed().as_secs_f32();
        let title = self.title_of(&next).into_owned();
        let picture = video.width() >= 460.0;
        let w = if picture { 430.0 } else { (video.width() - 24.0).clamp(220.0, 300.0) };
        let white = Color32::from_gray(241);
        egui::Area::new(Id::new("up-next")).order(egui::Order::Foreground).pivot(Align2::CENTER_CENTER).fixed_pos(video.center()).show(ui.ctx(), |ui| {
            let h = if picture { 162.0 } else { 136.0 };
            let (r, _) = ui.allocate_exact_size(vec2(w, h), Sense::click());
            // (square: it sits in a hole cut out of the video, so round corners would be black)
            ui.painter().rect_filled(r.expand(2.0), 0.0, Color32::from_gray(33));
            // the time left, shrinking along the top
            let bar = Rect::from_min_size(r.min + vec2(14.0, 34.0), vec2((r.width() - 28.0) * (left / UP_NEXT.as_secs_f32()).clamp(0.0, 1.0), 2.0));
            ui.painter().rect_filled(bar, 1.0, self.pal.accent);
            ui.painter().text(r.min + vec2(14.0, 10.0), Align2::LEFT_TOP, format!("Up next in {}", left.ceil().max(1.0)), font(13.0), Color32::from_gray(180));
            let mut tx = r.left() + 14.0;
            if picture {
                let th = Rect::from_min_size(r.min + vec2(14.0, 46.0), vec2(106.0, 60.0));
                self.thumb(ui, th, &next, 6);
                tx = th.right() + 12.0;
            }
            let tw = r.right() - 14.0 - tx;
            let g = bidi::galley(ui.painter(), if title.is_empty() { "Next video" } else { &title }, bold(15.0), white, tw, 2);
            let gh = g.size().y;
            ui.painter().galley(pos2(bidi::draw_x(&g, tx, tx + tw), r.top() + 46.0), g, white);
            if picture && !next.channel.is_empty() {
                crate::views::line_at(ui, pos2(tx, r.top() + 48.0 + gh), &next.channel, font(13.0), Color32::from_gray(170), tw);
            }
            let dark = theme::pal(true);
            let y = r.bottom() - 46.0;
            let play = Rect::from_min_size(pos2(r.right() - 14.0 - 104.0, y), vec2(104.0, 34.0));
            let cancel = Rect::from_min_size(pos2(play.left() - 8.0 - 90.0, y), vec2(90.0, 34.0));
            if pill(ui, play, "Play now", true, dark).clicked() {
                acts.push(Act::PlayNext);
            }
            if pill(ui, cancel, "Cancel", false, dark).clicked() {
                acts.push(Act::CancelNext);
            }
        });
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
    }

    fn seekbar(&mut self, ui: &mut Ui, r: Rect, st: &Snap, acts: &mut Vec<Act>) {
        let p = self.pal;
        let resp = ui.interact(r, Id::new("seekbar"), Sense::click_and_drag());
        let hot = resp.hovered() || resp.dragged();
        // the track thickens and the knob grows in smoothly on hover
        let grow = ui.ctx().animate_bool_with_time_and_easing(Id::new("seek-grow"), hot, 0.14, egui::emath::easing::cubic_out);
        let h = 3.5 + 2.5 * grow;
        let track = Rect::from_center_size(pos2(r.center().x, r.top() + 7.0), vec2(r.width(), h));
        let dur = st.duration.max(0.001);
        let x_of = |t: f64| track.left() + (t / dur).clamp(0.0, 1.0) as f32 * track.width();
        ui.painter().rect_filled(track, 2.0, Color32::from_white_alpha(if p.dark { 50 } else { 0 }).gamma_multiply(1.0));
        if !p.dark {
            ui.painter().rect_filled(track, 2.0, theme::hex(0xcfcfcf));
        }
        // buffered
        if st.cache_end > st.time {
            let br = Rect::from_min_max(pos2(x_of(st.time), track.top()), pos2(x_of(st.cache_end), track.bottom()));
            ui.painter().rect_filled(br, 0.0, if p.dark { Color32::from_white_alpha(80) } else { theme::hex(0xa8a8a8) });
        }
        // drag preview
        let drag_t = resp.interact_pointer_pos().filter(|_| resp.dragged() || resp.drag_stopped() || resp.clicked()).map(|pp| ((pp.x - track.left()) / track.width()).clamp(0.0, 1.0) as f64 * dur);
        let shown = drag_t.unwrap_or(st.time);
        let played = Rect::from_min_max(track.min, pos2(x_of(shown), track.bottom()));
        ui.painter().rect_filled(played, 2.0, p.accent);
        // SponsorBlock segments
        for (seg, _) in &st.segments {
            if seg.action == "full" {
                continue;
            }
            let col = theme::hex(seg.category.color());
            if seg.action == "poi" {
                let x = x_of(seg.start);
                ui.painter().rect_filled(Rect::from_center_size(pos2(x, track.center().y), vec2(4.0, h + 4.0)), 1.0, col);
            } else {
                let sr = Rect::from_min_max(pos2(x_of(seg.start), track.top()), pos2(x_of(seg.end).max(x_of(seg.start) + 2.0), track.bottom()));
                ui.painter().rect_filled(sr, 0.0, col.gamma_multiply(0.95));
            }
        }
        // chapter gaps
        for c in st.chapters.iter().skip(1) {
            let x = x_of(c.time);
            ui.painter().rect_filled(Rect::from_center_size(pos2(x, track.center().y), vec2(2.0, h + 1.0)), 0.0, if p.dark { p.bg } else { Color32::WHITE });
        }
        if grow > 0.01 {
            let press = if resp.dragged() { 1.15 } else { 1.0 };
            ui.painter().circle_filled(pos2(x_of(shown), track.center().y), 7.0 * grow * press, p.accent);
            self.most_replayed(ui, track, grow);
        }
        // hover: time, chapter and segment under the pointer
        if let Some(hp) = resp.hover_pos() {
            let t = ((hp.x - track.left()) / track.width()).clamp(0.0, 1.0) as f64 * dur;
            let chapter = st.chapters.iter().rev().find(|c| c.time <= t).map(|c| c.title.clone()).unwrap_or_default();
            let seg = st.segments.iter().find(|(s, _)| s.action != "poi" && s.action != "full" && t >= s.start && t < s.end).map(|(s, _)| s.category.label());
            let mut tip = clock(t);
            if !chapter.is_empty() {
                tip = format!("{tip}  •  {}", bidi::isolate(&chapter));
            }
            if let Some(s) = seg {
                tip = format!("{tip}\nSponsorBlock: {s}");
            }
            // a preview frame from the video's storyboard, when YouTube has one
            let id = self.now.as_ref().map(|n| n.video.id.clone()).unwrap_or_default();
            let frame = crate::streams::storyboard(&id).and_then(|sb| {
                let (url, col, row) = sb.frame(t, dur);
                let tex = self.images.get(&url, 4096)?;
                let sz = tex.size_vec2();
                let (cw, ch) = (sb.w as f32 / sz.x, sb.h as f32 / sz.y);
                let uv = Rect::from_min_size(pos2(col as f32 * cw, row as f32 * ch), vec2(cw, ch));
                Some((tex, uv, vec2(sb.w as f32, sb.h as f32) * (200.0 / sb.w as f32)))
            });
            // centered over the pointer with its bottom just above the track (whatever its
            // height), kept inside the player, never wrapped
            let text_w = ui.fonts_mut(|f| f.layout_no_wrap(tip.clone(), bold(13.0), Color32::WHITE).size().x);
            let w = text_w.max(frame.as_ref().map_or(0.0, |f| f.2.x)) + 16.0;
            let cx = hp.x.clamp(track.left() + w / 2.0, (track.right() - w / 2.0).max(track.left() + w / 2.0));
            let shown = egui::Area::new(Id::new("seek-tip"))
                .order(egui::Order::Tooltip)
                .interactable(false)
                .pivot(egui::Align2::CENTER_BOTTOM)
                .fixed_pos(pos2(cx, track.top() - 12.0))
                .show(ui.ctx(), |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                        if let Some((tex, uv, size)) = &frame {
                            let (r, _) = ui.allocate_exact_size(*size, Sense::hover());
                            egui::Image::new(tex).uv(*uv).corner_radius(6).paint_at(ui, r);
                        }
                        bidi::label(ui, egui::RichText::new(tip).font(bold(13.0)));
                    });
                });
            // over full screen's see-through bars, mpv draws it along with them (a hole in
            // the video for our own copy would show a second one, lagging behind)
            if self.fullscreen && self.overlay_video {
                self.seek_tip = Some(shown.response.rect.expand(2.0));
            }
        }
        if resp.drag_stopped() || resp.clicked() {
            if let Some(t) = drag_t {
                if st.eof {
                    acts.push(Act::Seek(t)); // mpv pauses at the end: play on from there
                } else if let Some(pl) = &self.player {
                    pl.seek_to(t); // a paused video stays paused
                }
            }
        }
    }

    /// "Most replayed": YouTube's graph of the parts people watch most, rising over the bottom
    /// of the video while the seek bar is hovered (`grow`: how far it has risen). mpv draws it,
    /// so it can be see-through over the video.
    fn most_replayed(&mut self, ui: &Ui, track: Rect, grow: f32) {
        let heat = match self.now.as_ref().and_then(|n| n.watch.as_ref()) {
            Some(w) if w.heatmap.len() >= 2 && !w.video.live => w.heatmap.clone(),
            _ => return,
        };
        let Some(video) = self.video_rect.filter(|v| v.height() >= 200.0 && self.popout.is_none()) else { return };
        let ppp = ui.ctx().pixels_per_point();
        let bottom = (track.top() - 3.0).min(video.bottom());
        let (x, w) = (((track.left() - video.left()) * ppp).round() as i32, (track.width() * ppp).round() as i32);
        let h = (40.0 * grow * ppp).round() as i32;
        let y = ((bottom - video.top()) * ppp).round() as i32 - h;
        if h >= 2 && w >= 10 && y >= 0 {
            self.heat_overlay = Some(([x, y, w, h], heat_picture(&heat, w as usize, h as usize)));
        }
    }

    pub fn controls(&mut self, ui: &mut Ui, r: Rect, compact: bool, acts: &mut Vec<Act>) {
        let p = self.pal;
        let st = self.snap();
        if self.fullscreen {
            // over the video, the bar is a shade the caller drew (or solid until it shows)
            if !self.overlay_video {
                ui.painter().rect_filled(r, 0.0, Color32::from_black_alpha(235));
            }
        } else if self.controls_in_glow {
            // no fill: the glow runs on under the controls, so they're part of it rather than
            // a box under the video
        } else {
            ui.painter().rect_filled(r, 0.0, p.bg);
        }
        let fg = if self.fullscreen { Color32::WHITE } else { p.text };
        let pal = if self.fullscreen { theme::pal(true) } else { p };
        let seek = Rect::from_min_size(r.min, vec2(r.width(), 16.0));
        self.seekbar(ui, seek, &st, acts);
        let row_y = r.top() + 16.0 + (r.height() - 16.0) / 2.0;
        let b = |x: f32| Rect::from_center_size(pos2(x, row_y), vec2(38.0, 38.0));
        let mut x = r.left() + 22.0;
        // (a video that can't be played isn't playing, whatever mpv says)
        let failed = st.error.is_some();
        let tip = if st.eof { "Replay" } else if st.paused || failed { "Play (k)" } else { "Pause (k)" };
        let play_resp = morph_button(ui, b(x), "play-morph", if st.eof { (icon::REFRESH, icon::REFRESH) } else { (icon::PAUSE, icon::PLAY) }, st.paused || st.eof || failed, 18.0, pal, fg, tip);
        if play_resp.clicked() {
            if let Some(pl) = &self.player {
                if st.eof {
                    pl.seek_to(0.0);
                    pl.set("pause", json!(false));
                } else {
                    pl.toggle_pause();
                }
            }
        }
        x += 40.0;
        if let Some((nv, _)) = self.next_video() {
            let next_title = self.title_of(&nv).into_owned();
            if icon_button(ui, b(x), icon::NEXT, 16.0, pal, &format!("Next (Shift+N): {next_title}")).clicked() {
                acts.push(Act::PlayNext);
            }
            x += 40.0;
        }
        // volume
        let silent = st.muted || st.volume == 0.0;
        if morph_button(ui, b(x), "mute-morph", (icon::VOLUME, icon::MUTE), silent, 17.0, pal, fg, "Mute (m)").clicked() {
            if let Some(pl) = &self.player {
                pl.toggle_mute();
            }
        }
        x += 24.0;
        // a narrow player keeps room for the time: no volume slider (↑ / ↓ and mute still work)
        let narrow = r.width() < 760.0;
        if !compact && !narrow {
            let vr = Rect::from_min_size(pos2(x, row_y - 10.0), vec2(80.0, 20.0));
            let vresp = ui.interact(vr, Id::new("vol"), Sense::click_and_drag());
            let track = Rect::from_center_size(vr.center(), vec2(vr.width(), 3.0));
            // (see-through, so it shows on whatever color the ambient glow gives the page)
            ui.painter().rect_filled(track, 2.0, if p.dark || self.fullscreen { Color32::from_white_alpha(72) } else { Color32::from_black_alpha(52) });
            let frac = if st.muted { 0.0 } else { (st.volume / 100.0).clamp(0.0, 1.0) as f32 };
            ui.painter().rect_filled(Rect::from_min_max(track.min, pos2(track.left() + track.width() * frac, track.bottom())), 2.0, fg);
            ui.painter().circle_filled(pos2(track.left() + track.width() * frac, track.center().y), 6.0, fg);
            if let Some(pp) = vresp.interact_pointer_pos().filter(|_| vresp.dragged() || vresp.clicked()) {
                let v = (((pp.x - track.left()) / track.width()).clamp(0.0, 1.0) * 100.0).round() as f64;
                if let Some(pl) = &self.player {
                    pl.set("volume", json!(v));
                    pl.set("mute", json!(false));
                }
                self.settings.volume = v;
                self.settings_dirty = true;
            }
            vresp.on_hover_text(if st.muted { "Muted".to_string() } else { format!("Volume {:.0}%", st.volume) });
            x += 92.0;
        } else {
            x += 16.0;
        }
        // time, chapter, status
        let short_status = if failed {
            String::new()
        } else if self.settings.time_left && st.duration > 0.0 {
            format!("-{} / {}", clock((st.duration - st.time).max(0.0)), clock(st.duration))
        } else {
            format!("{} / {}", clock(st.time), clock(st.duration))
        };
        let mut status = short_status.clone();
        if let Some(c) = st.chapters.iter().rev().find(|c| c.time <= st.time + 0.5) {
            if !compact && !c.title.is_empty() {
                status = format!("{status}  •  {}", bidi::isolate(&c.title));
            }
        }
        if st.live && !st.from_start {
            status = "● LIVE".into();
        } else if st.from_start {
            status = format!("{status}  •  behind live");
        }
        if let Some(s) = self.sleep.filter(|_| !compact) {
            status = format!("{status}  •  {} {}", icon::MOON, sleep_label(s));
        }
        let busy = st.loading || st.buffering;
        if busy {
            spinner(ui, pos2(x + 8.0, row_y), pal);
            x += 24.0;
            if st.loading && st.time == 0.0 {
                status = "Loading video…".into();
            }
        }
        // (drawn last, in the room the right-side buttons leave)
        let timed = !(st.live && !st.from_start) && st.duration > 0.0;
        let mut status_at = x;
        // live: "From start" / "Go live" before the time
        if st.live && !compact {
            let lr = Rect::from_min_size(pos2(x, row_y - 15.0), vec2(if narrow { 84.0 } else { 96.0 }, 30.0));
            let (label, tip) = if st.from_start { ("Go live", "Jump to the live edge") } else { ("From start", "Watch this stream from its beginning") };
            if crate::views::pill(ui, lr, label, st.from_start, pal).on_hover_text(tip).clicked() {
                acts.push(Act::LiveFromStart(!st.from_start));
            }
            status_at += lr.width() + 10.0;
        }

        // right side, right to left
        let mut rx = r.right() - 22.0;
        let fs_icon = if self.fullscreen { icon::EXIT_FULLSCREEN } else { icon::FULLSCREEN };
        if icon_button(ui, b(rx), fs_icon, 16.0, pal, "Full screen (f)").clicked() {
            let on = !self.fullscreen;
            if !matches!(self.page, Page::Watch) {
                acts.push(Act::Go(Page::Watch));
            }
            self.set_fullscreen(on);
        }
        rx -= 40.0;
        if compact {
            self.status(ui, &status, &short_status, status_at, rx - 24.0, row_y, fg, timed);
            return;
        }
        if !self.fullscreen {
            if icon_button(ui, b(rx), icon::THEATER, 16.0, pal, if self.settings.theater { "Default view (t)" } else { "Theater mode (t)" }).clicked() {
                self.settings.theater = !self.settings.theater;
                self.settings_dirty = true;
            }
            rx -= 40.0;
            if icon_button(ui, b(rx), icon::MINI, 16.0, pal, "Mini player (i)").clicked() {
                self.settings.miniplayer = true;
                acts.push(Act::Back);
            }
            rx -= 40.0;
        }
        if !self.fullscreen {
            let on = self.popout.is_some();
            if icon_button(ui, b(rx), icon::POPOUT, 16.0, pal, if on { "Bring the video back (p)" } else { "Pop out: a window that stays on top (p)" }).clicked() {
                acts.push(if on { Act::PopIn } else { Act::PopOut });
            }
            rx -= 40.0;
        }
        // a narrow player keeps room for the time: no screenshot / loop buttons
        if r.width() >= 760.0 {
            if icon_button(ui, b(rx), icon::CAMERA, 16.0, pal, "Screenshot").clicked() {
                self.screenshot();
            }
            rx -= 40.0;
            let lr = b(rx);
            if st.loops {
                ui.painter().circle_filled(lr.center(), 18.0, Color32::from_white_alpha(30));
            }
            if icon_button(ui, lr, icon::LOOP, 16.0, pal, if st.loops { "Loop: on" } else { "Loop: off" }).clicked() {
                self.settings.loop_video = !st.loops;
                self.settings_dirty = true;
                if let Some(pl) = &self.player {
                    pl.set("loop-file", json!(if st.loops { "no" } else { "inf" }));
                    pl.osd(if st.loops { "Loop off" } else { "Loop on" });
                }
            }
            rx -= 40.0;
        }
        if st.has_subs {
            let cr = b(rx);
            if icon_button(ui, cr, icon::CC, 17.0, pal, "Captions (c)").clicked() {
                if let Some(pl) = &self.player {
                    pl.set_captions(!st.subs_on);
                }
                self.settings.captions = !st.subs_on;
                self.settings_dirty = true;
            }
            if st.subs_on {
                ui.painter().hline(cr.center().x - 9.0..=cr.center().x + 9.0, cr.bottom() - 6.0, Stroke::new(2.5, p.accent));
            }
            rx -= 40.0;
        }
        // autoplay: a switch, as on YouTube (also in Settings)
        {
            let on = self.settings.autoplay && !self.settings.hide_end_suggestions;
            let ar = Rect::from_center_size(pos2(rx - 4.0, row_y), vec2(46.0, 32.0));
            let resp = ui.interact(ar, Id::new("autoplay-switch"), Sense::click());
            if resp.hovered() {
                ui.painter().rect_filled(ar, 16.0, pal.hover);
            }
            let k = ui.ctx().animate_bool_with_time(Id::new("autoplay-anim"), on, 0.16);
            let track = Rect::from_center_size(ar.center(), vec2(30.0, 14.0));
            let off_c = if p.dark || self.fullscreen { Color32::from_white_alpha(100) } else { Color32::from_black_alpha(80) };
            ui.painter().rect_filled(track, 7.0, crate::views::lerp_color(off_c, fg, k));
            let knob = pos2(egui::lerp(track.left() + 3.0..=track.right() - 3.0, k), track.center().y);
            ui.painter().circle_filled(knob, 9.0, if self.fullscreen || p.dark { Color32::from_gray(245) } else { Color32::WHITE });
            ui.painter().circle_stroke(knob, 9.0, Stroke::new(1.0, Color32::from_black_alpha(40)));
            ui.painter().text(knob, Align2::CENTER_CENTER, if on { icon::PLAY } else { icon::PAUSE }, icon_font(8.5), Color32::from_gray(30));
            let tip = if on { "Autoplay is on: the next video plays at the end" } else { "Autoplay is off" };
            if resp.on_hover_text(tip).clicked() {
                self.settings.autoplay = !on;
                if !on {
                    // turning it on here overrides "never autoplay"
                    self.settings.hide_end_suggestions = false;
                }
                self.settings_dirty = true;
            }
            rx -= 50.0;
        }
        // settings: YouTube's gear, with an "HD" / "4K" badge, and its menu (ambient mode,
        // captions, sleep timer, speed, quality)
        let qr = b(rx);
        // (a downloaded file has the one it has; picking another streams the video instead)
        let (file, on_youtube) = self.now.as_ref().map_or((false, true), |n| (n.video.file.is_some(), n.video.on_youtube()));
        let qresp = icon_button(ui, qr, icon::SETTINGS, 17.0, pal, match (file, on_youtube) {
            (false, _) => "Settings",
            (true, true) => "Settings. Playing your download: pick a quality to stream it instead.",
            (true, false) => "Settings (playing a file)",
        });
        let badge = match st.height {
            _ if self.settings.audio_only => None,
            h if h >= 4320 => Some("8K"),
            h if h >= 2160 => Some("4K"),
            h if h >= 720 => Some("HD"),
            _ => None,
        };
        if let Some(text) = badge {
            let g = ui.painter().layout_no_wrap(text.to_string(), bold(8.5), Color32::WHITE);
            let br = Rect::from_min_size(pos2(qr.center().x + 2.0, qr.top() + 6.0), g.size() + vec2(5.0, 1.0));
            ui.painter().rect_filled(br, 2.5, theme::hex(0xcc0000));
            ui.painter().galley(br.min + vec2(2.5, 0.5), g, Color32::WHITE);
        }
        let mut new_q = None;
        let mut new_sleep = None;
        let mut new_sub = None;
        let mut new_speed = None;
        let sleep = self.sleep;
        let sp = st.speed;
        let quality_now = if file {
            "File".to_string()
        } else if self.settings.audio_only {
            "Audio only".to_string()
        } else if self.settings.quality == 0 {
            if st.height > 0 { format!("Auto ({}p)", st.height) } else { "Auto".into() }
        } else {
            format!("{}p", self.settings.quality)
        };
        // (above the gear, over the video, as YouTube opens it)
        egui::Popup::menu(&qresp).align(egui::RectAlign::TOP_END).align_alternatives(&[egui::RectAlign::BOTTOM_END]).show(|ui| {
            ui.set_min_width(250.0);
            if ui.button(format!("{}   Ambient mode: {}", icon::AMBIENT, if self.settings.ambient { "on" } else { "off" })).clicked() {
                self.settings.ambient = !self.settings.ambient;
                self.settings_dirty = true;
            }
            // every language the video has captions in (the CC button turns on the usual one)
            let (subs, files, sid) = self.player.as_ref().map(|pl| pl.snapshot(|s| (s.all_subs.clone(), s.sub_files.clone(), s.sid))).unwrap_or_default();
            if !subs.is_empty() {
                let shown = sid.and_then(|id| files.iter().find(|(i, _)| *i == id)).map(|(_, f)| f.clone());
                let shown_name = shown.as_ref().and_then(|f| subs.iter().find(|t| &t.2 == f)).map(|t| t.1.clone());
                let label = match &shown_name {
                    Some(n) => format!("{}   Subtitles/CC: {}", icon::CC, bidi::isolate(n)),
                    None if sid.is_some() => format!("{}   Subtitles/CC: on", icon::CC),
                    None => format!("{}   Subtitles/CC: off", icon::CC),
                };
                ui.menu_button(bidi::wt(ui, label), |ui| {
                    ui.set_min_width(200.0);
                    if ui.selectable_label(sid.is_none(), "Off").clicked() {
                        new_sub = Some(None);
                    }
                    // (made by people first, then auto-generated)
                    let mut order: Vec<&(String, String, String, bool)> = subs.iter().collect();
                    order.sort_by_key(|t| (t.3, t.1.to_lowercase()));
                    egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                        for t in order {
                            let name = if t.1.is_empty() { &t.0 } else { &t.1 };
                            if ui.selectable_label(shown.as_ref() == Some(&t.2), bidi::wt(ui, name)).clicked() {
                                new_sub = Some(Some((t.0.clone(), name.clone(), t.2.clone())));
                            }
                        }
                    });
                });
            }
            let label = match sleep {
                None => format!("{}   Sleep timer: off", icon::MOON),
                Some(s) => format!("{}   Sleep timer: {}", icon::MOON, sleep_label(s)),
            };
            ui.menu_button(label, |ui| {
                ui.set_min_width(140.0);
                if ui.selectable_label(sleep.is_none(), "Off").clicked() {
                    new_sleep = Some(None);
                }
                for m in [10u64, 15, 20, 30, 45, 60, 90] {
                    let text = if m < 60 { format!("{m} minutes") } else if m == 60 { "1 hour".into() } else { format!("{} hours", m as f64 / 60.0) };
                    if ui.selectable_label(false, text).clicked() {
                        new_sleep = Some(Some(crate::app::Sleep::At(std::time::Instant::now() + std::time::Duration::from_secs(m * 60))));
                    }
                }
                if ui.selectable_label(sleep == Some(crate::app::Sleep::EndOfVideo), "End of video").clicked() {
                    new_sleep = Some(Some(crate::app::Sleep::EndOfVideo));
                }
            });
            let speed_label = if (sp - 1.0).abs() < 0.001 { "Normal".to_string() } else { format!("{}×", trim_num(sp)) };
            ui.menu_button(format!("{}   Playback speed: {speed_label}", icon::SPEED), |ui| {
                ui.set_min_width(130.0);
                for s in [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 4.0] {
                    let text = if s == 1.0 { "Normal".to_string() } else { format!("{}×", trim_num(s)) };
                    if ui.selectable_label((sp - s).abs() < 0.001, text).clicked() {
                        new_speed = Some(s);
                    }
                }
            });
            ui.menu_button(format!("{}   Quality: {quality_now}", icon::QUALITY), |ui| {
                ui.set_min_width(160.0);
                // (a file that isn't on YouTube has no other quality)
                ui.add_enabled_ui(on_youtube, |ui| {
                    for q in [0u32, 2160, 1440, 1080, 720, 480, 360, 240, 144] {
                        let text = if q == 0 { "Auto (best)".to_string() } else { quality_label(q) };
                        if ui.selectable_label(!file && !self.settings.audio_only && self.settings.quality == q, text).clicked() {
                            new_q = Some((q, false));
                        }
                    }
                    ui.separator();
                    if ui.selectable_label(self.settings.audio_only, format!("{}  Audio only", icon::AUDIO)).clicked() {
                        new_q = Some((self.settings.quality, true));
                    }
                });
            });
        });
        if let Some(s) = new_sleep {
            self.set_sleep(s);
        }
        if let Some(t) = new_sub {
            self.settings.captions = t.is_some();
            self.settings_dirty = true;
            if let Some(pl) = &self.player {
                pl.show_sub(t);
            }
        }
        if let Some((q, audio)) = new_q {
            self.settings.quality = q;
            self.settings.audio_only = audio;
            self.settings_dirty = true;
            if let Some(n) = &mut self.now {
                n.video.file = None;
            }
            self.reload_current();
        }
        rx -= 40.0;
        // the speed, while it isn't 1× (Video Speed Controller): a click picks another
        let mut status_limit = qr.left() - 4.0;
        if (sp - 1.0).abs() > 0.001 {
            let sr = Rect::from_center_size(pos2(rx - 4.0, row_y), vec2(if narrow { 46.0 } else { 58.0 }, 32.0));
            let sresp = ui.interact(sr, Id::new("speed"), Sense::click());
            if sresp.hovered() {
                ui.painter().rect_filled(sr, 16.0, pal.hover);
            }
            ui.painter().text(sr.center(), Align2::CENTER_CENTER, format!("{}×", trim_num(sp)), bold(13.0), fg);
            let sresp = sresp.on_hover_text("Speed (S / D / R / G)");
            egui::Popup::menu(&sresp).show(|ui| {
                ui.set_min_width(130.0);
                for s in [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 4.0] {
                    if ui.selectable_label((sp - s).abs() < 0.001, format!("{}×", trim_num(s))).clicked() {
                        new_speed = Some(s);
                    }
                }
            });
            status_limit = sr.left() - 8.0;
        }
        if let Some(s) = new_speed {
            self.set_speed(s);
        }
        self.status(ui, &status, &short_status, status_at, status_limit, row_y, fg, timed);
    }

    /// The time, and what's playing; a click switches between the time played and left.
    #[allow(clippy::too_many_arguments)]
    fn status(&mut self, ui: &mut Ui, long: &str, short: &str, x: f32, limit: f32, row_y: f32, fg: Color32, timed: bool) {
        let r = draw_status(ui, long, short, x, limit, row_y, fg);
        if !timed {
            return;
        }
        let resp = ui.interact(r.expand2(vec2(4.0, 6.0)), Id::new("clock"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        if resp.on_hover_text(if self.settings.time_left { "Show the time played" } else { "Show the time left" }).clicked() {
            self.settings.time_left = !self.settings.time_left;
            self.settings_dirty = true;
        }
    }

    /// SponsorBlock's floating button over the video: skip a segment that isn't skipped
    /// automatically, undo an automatic skip, or jump to the highlight.
    fn sb_button(&mut self, ui: &mut Ui, video: Rect, st: &Snap) {
        let t = st.time;
        let mut sb_btn: Option<(String, f64, bool)> = None;
        if let Some(sk) = &st.last_skip {
            if sk.at.elapsed().as_secs_f32() < 6.0 {
                sb_btn = Some((format!("{}  Unskip {}", icon::UNDO, sk.seg.category.short()), sk.seg.start, true));
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
            }
        }
        if sb_btn.is_none() {
            if let Some((s, _)) = st.segments.iter().find(|(s, a)| *a == SegAction::Show && s.action == "skip" && t >= s.start && t < s.end - 0.5) {
                sb_btn = Some((format!("{}  Skip {}", icon::SKIP, s.category.short()), s.end, false));
            } else if let Some((s, _)) = st.segments.iter().find(|(s, _)| s.category == Category::Highlight && t < s.start - 2.0 && t < 30.0) {
                sb_btn = Some((format!("{}  Jump to highlight", icon::STAR), s.start, false));
            }
        }
        let Some((label, to, undo)) = sb_btn else { return };
        let player = self.player.as_ref().map(|p| p.state.clone());
        let pos = video.right_bottom() - vec2(16.0, 16.0);
        egui::Area::new(Id::new("sb-btn")).order(egui::Order::Foreground).pivot(Align2::RIGHT_BOTTOM).fixed_pos(pos).show(ui.ctx(), |ui| {
            let g = ui.painter().layout_no_wrap(label.clone(), bold(14.0), Color32::WHITE);
            let (br, resp) = ui.allocate_exact_size(g.size() + vec2(26.0, 16.0), Sense::click());
            ui.painter().rect_filled(br, 8.0, if resp.hovered() { Color32::from_gray(60) } else { Color32::from_gray(28) });
            ui.painter().rect_stroke(br, 8.0, Stroke::new(1.5, theme::hex(0x00d400)), egui::StrokeKind::Inside);
            ui.painter().galley(br.center() - g.size() / 2.0, g, Color32::WHITE);
            if resp.clicked() {
                if let (Some(st), Some(pl)) = (player, &self.player) {
                    if undo {
                        st.lock().unwrap_or_else(|e| e.into_inner()).last_skip = None;
                    }
                    pl.seek_to(to);
                }
            }
        });
    }

    // ------------------------------------------------------------------ info

    fn info(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let p = self.pal;
        let Some(now) = &self.now else { return };
        let video = now.video.clone();
        let watch = now.watch.clone();
        let votes = now.votes.clone();
        let err = now.watch_error.clone();
        let segments = now.segments.clone();
        let desc_open = now.desc_open;
        let liked = now.liked;
        ui.add_space(10.0);
        let title = self.title_of(&video).into_owned();
        let title = if title.is_empty() { "Loading…".to_string() } else { title };
        // selectable (drag over it, then Ctrl+C) and right-click to copy
        let tresp = if bidi::has_rtl(&title) {
            let fmt = egui::TextFormat::simple(bold(20.0), p.text);
            bidi::Reading { width: ui.available_width(), full: true, rows: 3, ..bidi::Reading::new(&title, fmt) }.show(ui).0
        } else {
            ui.add(egui::Label::new(egui::RichText::new(&title).font(bold(20.0)).color(p.text)).selectable(true).wrap())
        };
        let tresp = if title != video.title && !video.title.is_empty() { tresp.tip(format!("Original title:\n{}", video.title)) } else { tresp };
        tresp.context_menu(|ui| {
            if ui.button(format!("{}   Copy title", icon::COPY)).clicked() {
                acts.push(Act::Copy(title.clone()));
                ui.close();
            }
            if video.on_youtube() && ui.button(format!("{}   Copy link", icon::LINK)).clicked() {
                acts.push(Act::Copy(format!("https://youtu.be/{}", video.id)));
                ui.close();
            }
        });
        if let Some(e) = err {
            let e = if video.file.is_some() { "Playing your download. Its YouTube page couldn't be loaded.".to_string() } else { e };
            ui.label(egui::RichText::new(e).color(p.dim));
        }
        if let Some(f) = video.file.as_ref().filter(|_| !video.on_youtube()) {
            ui.add_space(6.0);
            bidi::label(ui, egui::RichText::new(f.to_string_lossy()).color(p.dim));
            if ui.link("Show in folder").clicked() {
                crate::tools::show_in_folder(f);
            }
            return;
        }
        ui.add_space(10.0);
        // channel row + actions
        let w = watch.clone().unwrap_or_default();
        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::hover());
        let avatar = if w.avatar.is_empty() { self.lib.subs.iter().find(|s| s.id == video.channel_id).map(|s| s.avatar.clone()).unwrap_or_default() } else { w.avatar.clone() };
        self.avatar(ui, Rect::from_min_size(row.min + vec2(0.0, 2.0), vec2(40.0, 40.0)), &avatar, &video.channel);
        let mut name_r = crate::views::line_at(ui, pos2(row.left() + 52.0, row.top() + 2.0), &video.channel, bold(16.0), p.text, 260.0);
        // (verified channels get YouTube's check)
        if w.video.verified {
            let c = ui.painter().text(pos2(name_r.right() + 5.0, name_r.center().y), Align2::LEFT_CENTER, icon::CHECK, icon_font(12.0), p.dim);
            name_r.max.x = c.right();
        }
        let nresp = ui.interact(name_r.union(Rect::from_min_size(row.min, vec2(44.0, 44.0))), Id::new("ch-name"), Sense::click());
        ui.painter().text(pos2(name_r.left(), name_r.bottom() + 1.0), Align2::LEFT_TOP, &w.subs, font(12.5), p.dim);
        if nresp.clicked() && !video.channel_id.is_empty() {
            acts.push(Act::Channel(video.channel_id.clone()));
        }
        let mut x = name_r.right().max(name_r.left() + 90.0) + 20.0;
        if !video.channel_id.is_empty() {
            let subbed = watch.as_ref().and_then(|w| w.subscribed).filter(|_| self.signed_in).unwrap_or_else(|| self.lib.subscribed(&video.channel_id));
            match crate::views::subscribe_button(ui, pos2(x, row.top() + 4.0), 36.0, subbed, p) {
                (br, Some(true)) => {
                    acts.push(Act::Subscribe(crate::yt::ChannelItem { id: video.channel_id.clone(), name: video.channel.clone(), avatar: avatar.clone(), ..Default::default() }));
                    x = br.right() + 12.0;
                }
                (br, Some(false)) => {
                    acts.push(Act::Unsubscribe(video.channel_id.clone()));
                    x = br.right() + 12.0;
                }
                (br, None) => x = br.right() + 12.0,
            }
        }
        // actions on the right: like / dislike (Return YouTube Dislike), download, save, share
        let mut rx = row.right();
        // narrow: Share / Save / Download become icons so Like always fits
        let compact = rx - x < 96.0 + 92.0 + 122.0 + 44.0 + 32.0 + 250.0;
        let lbl = |ic: &str, t: &str| if compact { ic.to_string() } else { format!("{ic}  {t}") };
        let bw = |w: f32| if compact { 40.0 } else { w };
        // (YouTube's order: like / dislike, Share, Download, Save, then "⋯")
        let more = Rect::from_min_size(pos2(rx - 36.0, row.top() + 4.0), vec2(36.0, 36.0));
        let mresp = pill(ui, more, icon::MORE, false, p).on_hover_text("More");
        let at = self.player.as_ref().map(|pl| pl.snapshot(|s| s.time)).unwrap_or(0.0) as u64;
        // (lined up with the button's right edge, not over the related videos)
        egui::Popup::menu(&mresp).align(egui::RectAlign::TOP_END).align_alternatives(&[egui::RectAlign::BOTTOM_END]).show(|ui| {
            ui.set_min_width(220.0);
            if video.on_youtube() && !video.live {
                let open = self.now.as_ref().is_some_and(|n| n.transcript.is_some());
                if ui.button(format!("{}   {}", icon::TRANSCRIPT, if open { "Hide transcript" } else { "Show transcript" })).clicked() {
                    acts.push(Act::Transcript(if open { None } else { Some(usize::MAX) }));
                }
            }
            if ui.button(format!("{}   Copy link", icon::LINK)).clicked() {
                acts.push(Act::Copy(format!("https://youtu.be/{}", video.id)));
            }
            if at > 5 && ui.button(format!("{}   Copy link at {}", icon::CLOCK, clock(at as f64))).clicked() {
                acts.push(Act::Copy(format!("https://youtu.be/{}?t={at}", video.id)));
            }
            if ui.button(format!("{}   Open in browser", icon::EXPAND)).clicked() {
                acts.push(Act::Browser(video.url()));
            }
            ui.separator();
            if ui.button(format!("{}   Take a screenshot", icon::CAMERA)).clicked() {
                self.screenshot();
            }
            if ui.button(format!("{}   Pop out", icon::POPOUT)).clicked() {
                acts.push(if self.popout.is_some() { Act::PopIn } else { Act::PopOut });
            }
        });
        rx = more.left() - 8.0;
        let later = self.lib.watch_later.iter().any(|v| v.id == video.id);
        let save = Rect::from_min_size(pos2(rx - bw(92.0), row.top() + 4.0), vec2(bw(92.0), 36.0));
        // (signed in it saves to your playlists; otherwise to this app's Watch later)
        let save_ic = if later { icon::CHECK } else if self.signed_in { icon::SAVE } else { icon::CLOCK };
        let save_resp = pill(ui, save, &lbl(save_ic, if later { "Saved" } else { "Save" }), false, p);
        if self.signed_in && video.on_youtube() {
            // your playlists, as on YouTube
            let save_resp = save_resp.on_hover_text("Save to a playlist");
            if save_resp.clicked() {
                acts.push(Act::SaveOptions(video.clone()));
            }
            self.save_popup(&save_resp, &video, acts);
        } else if save_resp.on_hover_text("Watch later").clicked() {
            acts.push(Act::ToggleWatchLater(video.clone()));
        }
        rx = save.left() - 8.0;
        let dl = Rect::from_min_size(pos2(rx - bw(122.0), row.top() + 4.0), vec2(bw(122.0), 36.0));
        let dresp = pill(ui, dl, &lbl(icon::DOWNLOAD, "Download"), false, p).on_hover_text("Download");
        egui::Popup::menu(&dresp).show(|ui| {
            ui.set_min_width(170.0);
            if ui.button(format!("{}   MP4 (video)", icon::PLAY)).clicked() {
                acts.push(Act::Download(video.clone(), Format::Mp4));
            }
            if ui.button(format!("{}   MP3 (audio)", icon::AUDIO)).clicked() {
                acts.push(Act::Download(video.clone(), Format::Mp3));
            }
        });
        rx = dl.left() - 8.0;
        let share = Rect::from_min_size(pos2(rx - bw(96.0), row.top() + 4.0), vec2(bw(96.0), 36.0));
        if pill(ui, share, &lbl(icon::SHARE, "Share"), false, p).on_hover_text("Copy a link to this moment").clicked() {
            acts.push(Act::Copy(if at > 5 { format!("https://youtu.be/{}?t={at}", video.id) } else { format!("https://youtu.be/{}", video.id) }));
        }
        rx = share.left() - 8.0;
        // like / dislike
        let likes = votes.as_ref().map(|v| ext::compact(v.likes)).filter(|_| w.likes.is_empty()).unwrap_or_else(|| w.likes.clone());
        let dislikes = votes.as_ref().map(|v| ext::compact(v.dislikes));
        let signed_in = self.signed_in;
        // (yours: a filled thumb, as on YouTube)
        let (lcol, dcol) = (p.text, p.text);
        let like_ic = if liked == Some(true) { icon::LIKE_ON } else { icon::LIKE };
        let dislike_ic = if liked == Some(false) { icon::DISLIKE_ON } else { icon::DISLIKE };
        let lg = ui.painter().layout_no_wrap(format!("{like_ic}  {}", if likes.is_empty() { "Like".into() } else { likes }), bold(14.0), lcol);
        let dg = if self.settings.dislikes {
            dislikes.as_ref().map(|d| ui.painter().layout_no_wrap(format!("{dislike_ic}  {d}"), bold(14.0), dcol))
        } else if signed_in {
            Some(ui.painter().layout_no_wrap(dislike_ic.to_string(), bold(14.0), dcol))
        } else {
            None
        };
        let lw = lg.size().x + 32.0 + dg.as_ref().map(|g| g.size().x + 32.0).unwrap_or(0.0);
        let lr = Rect::from_min_size(pos2(rx - lw, row.top() + 4.0), vec2(lw, 36.0));
        if lr.left() > x {
            ui.painter().rect_filled(lr, 18.0, p.surface);
            let sep = lr.left() + lg.size().x + 32.0;
            // signed in: like / dislike for real (on your account)
            if signed_in {
                let like_r = Rect::from_min_max(lr.min, pos2(if dg.is_some() { sep } else { lr.right() }, lr.bottom()));
                let lb = ui.interact(like_r, Id::new("like-btn"), Sense::click());
                if lb.hovered() {
                    ui.painter().rect_filled(like_r, egui::CornerRadius { nw: 18, sw: 18, ne: 0, se: 0 }, p.hover);
                }
                if lb.on_hover_text(if liked == Some(true) { "Unlike" } else { "I like this" }).clicked() {
                    acts.push(Act::Rate(if liked == Some(true) { None } else { Some(true) }));
                }
                if dg.is_some() {
                    let dis_r = Rect::from_min_max(pos2(sep, lr.top()), lr.max);
                    let db = ui.interact(dis_r, Id::new("dislike-btn"), Sense::click());
                    if db.hovered() {
                        ui.painter().rect_filled(dis_r, egui::CornerRadius { nw: 0, sw: 0, ne: 18, se: 18 }, p.hover);
                    }
                    if db.on_hover_text(if liked == Some(false) { "Remove dislike" } else { "I dislike this" }).clicked() {
                        acts.push(Act::Rate(if liked == Some(false) { None } else { Some(false) }));
                    }
                }
            }
            ui.painter().galley(pos2(lr.left() + 16.0, lr.center().y - lg.size().y / 2.0), lg.clone(), lcol);
            if let Some(dg) = dg {
                ui.painter().vline(sep, lr.top() + 8.0..=lr.bottom() - 8.0, Stroke::new(1.0, p.line));
                ui.painter().galley(pos2(sep + 16.0, lr.center().y - dg.size().y / 2.0), dg, dcol);
                // ratio bar under the buttons, like the extension
                if let Some(v) = &votes {
                    let total = (v.likes + v.dislikes).max(1) as f32;
                    let bar = Rect::from_min_size(pos2(lr.left() + 10.0, lr.bottom() + 3.0), vec2(lr.width() - 20.0, 3.0));
                    ui.painter().rect_filled(bar, 1.5, p.dim.gamma_multiply(0.6));
                    ui.painter().rect_filled(Rect::from_min_size(bar.min, vec2(bar.width() * v.likes as f32 / total, 3.0)), 1.5, p.text);
                    if !signed_in {
                        let lresp = ui.interact(lr, Id::new("ratio"), Sense::hover());
                        lresp.on_hover_text(format!("{:.1}% liked • Return YouTube Dislike", v.likes as f32 / total * 100.0));
                    }
                }
            }
        }
        ui.add_space(14.0);

        // description box
        let desc = w.description.clone();
        // as on YouTube: "1.8B views  15 years ago" until it's opened, then the full numbers
        // (the watch page's own count is the full one; a card's may be short already, "110K")
        let full_views = if w.video.views.is_empty() { video.views.clone() } else { w.video.views.clone() };
        let short_views = {
            let num = full_views.strip_suffix(" views").unwrap_or("");
            let plain = !num.is_empty() && num.chars().all(|c| c.is_ascii_digit() || c == ',');
            match num.replace(',', "").parse::<i64>() {
                Ok(n) if plain && !desc_open && !video.live => format!("{} views", ext::compact(n)),
                _ => full_views.clone(),
            }
        };
        let when = if desc_open || video.published.is_empty() { w.date.as_str() } else { video.published.as_str() };
        let views_line = [short_views.as_str(), when].iter().filter(|s| !s.is_empty()).cloned().collect::<Vec<_>>().join("  ");
        let collapsed_desc = self.settings.hide_description && !desc_open;
        let resp = egui::Frame::new().fill(p.surface).corner_radius(12).inner_margin(12).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(egui::RichText::new(&views_line).font(bold(14.0)).color(p.text));
            if collapsed_desc {
                ui.label(egui::RichText::new("Description hidden (Unhook). Click to show.").color(p.dim));
                return;
            }
            let max = if desc_open { usize::MAX } else { 3 };
            self.rich_text(ui, &desc, acts, max);
            if desc_open {
                let chapters = self.player.as_ref().map(|pl| pl.snapshot(|s| s.chapters.clone())).unwrap_or_default();
                if !chapters.is_empty() {
                    ui.add_space(10.0);
                    ui.label(egui::RichText::new("Chapters").font(bold(15.0)).color(p.text));
                    for c in chapters {
                        ui.horizontal(|ui| {
                            if ui.link(clock(c.time)).clicked() {
                                acts.push(Act::Seek(c.time));
                            }
                            bidi::label(ui, &c.title);
                        });
                    }
                }
                // (built from the captions; a live stream's change as it goes)
                if video.on_youtube() && !video.live {
                    ui.add_space(10.0);
                    ui.label(egui::RichText::new("Transcript").font(bold(15.0)).color(p.text));
                    ui.label(egui::RichText::new("Follow along using the transcript.").color(p.dim));
                    let open = self.now.as_ref().is_some_and(|n| n.transcript.is_some());
                    if ui.button(format!("{}  {}", icon::TRANSCRIPT, if open { "Hide transcript" } else { "Show transcript" })).clicked() {
                        acts.push(Act::Transcript(if open { None } else { Some(usize::MAX) }));
                    }
                }
                ui.add_space(6.0);
                if ui.link(egui::RichText::new("Show less").font(bold(14.0))).clicked() {
                    if let Some(n) = &mut self.now {
                        n.desc_open = false;
                    }
                }
            } else if !desc.is_empty() {
                ui.label(egui::RichText::new("…more").font(bold(14.0)).color(p.text));
            }
        });
        if !desc_open && ui.interact(resp.response.rect, Id::new("desc-open"), Sense::click()).clicked() {
            if let Some(n) = &mut self.now {
                n.desc_open = true;
            }
        }
        // SponsorBlock summary
        let shown: Vec<_> = segments.iter().filter(|s| s.action != "full" && self.settings.sb_action(s.category) != SegAction::Off).collect();
        if let Some(full) = segments.iter().find(|s| s.action == "full") {
            ui.add_space(8.0);
            ui.label(egui::RichText::new(format!("SponsorBlock: this whole video is labeled \"{}\".", full.category.label())).color(theme::hex(full.category.color())));
        }
        if !shown.is_empty() {
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new("SponsorBlock").font(bold(13.0)).color(theme::hex(0x00d400)));
                for s in shown {
                    let label = if s.action == "poi" { format!("{} {}", s.category.short(), clock(s.start)) } else { format!("{} {}–{}", s.category.short(), clock(s.start), clock(s.end)) };
                    let (rr, resp) = ui.allocate_exact_size(ui.painter().layout_no_wrap(label.clone(), font(12.5), p.text).size() + vec2(16.0, 6.0), Sense::click());
                    ui.painter().rect_filled(rr, 6.0, theme::hex(s.category.color()).gamma_multiply(0.25));
                    ui.painter().text(rr.center(), Align2::CENTER_CENTER, label, font(12.5), p.text);
                    if resp.on_hover_text(if self.settings.sb_action(s.category) == SegAction::Skip { "Skipped automatically. Click to watch it." } else { "Click to jump there." }).clicked() {
                        if let Some(pl) = &self.player {
                            pl.state.lock().unwrap_or_else(|e| e.into_inner()).skipped.clear();
                            let idx = pl.state.lock().unwrap_or_else(|e| e.into_inner()).segments.iter().position(|(x, _)| x.start == s.start);
                            if let Some(i) = idx {
                                pl.state.lock().unwrap_or_else(|e| e.into_inner()).skipped.push(i);
                            }
                        }
                        acts.push(Act::Seek(s.start));
                    }
                }
            });
        }
        if !self.settings.hide_comments {
            ui.add_space(18.0);
            self.comments_y = Some(ui.cursor().top() - ui.min_rect().top());
            self.comments(ui, acts);
        }
    }

    /// Description / comment text with clickable timestamps, links and hashtags.
    pub fn rich_text(&mut self, ui: &mut Ui, text: &str, acts: &mut Vec<Act>, max_lines: usize) {
        use egui::text::{CCursor, LayoutJob, TextFormat};
        let p = self.pal;
        let width = ui.available_width();
        let mut follow = |resp: egui::Response, link: &Link| {
            let resp = match link {
                Link::Url(u) => resp.on_hover_text(u.as_str()),
                _ => resp,
            };
            if resp.clicked() {
                acts.push(match link {
                    Link::Url(u) if crate::yt::parse_link(u).is_some() => Act::Search(u.clone()),
                    Link::Url(u) => Act::Browser(u.clone()),
                    Link::Seek(t) => Act::Seek(*t),
                    Link::Tag(t) => Act::Search(t.clone()),
                });
            }
        };
        if bidi::has_rtl(text) {
            // all of it at once: it's also selected and copied in the order it's read in
            let (mut shown, mut colors, mut links) = (String::new(), vec![], vec![]);
            for (i, line) in text.lines().take(max_lines).enumerate() {
                if i > 0 {
                    shown.push('\n');
                }
                let (line, found) = links_in(line);
                for (r, link) in found {
                    colors.push((shown.len() + r.start..shown.len() + r.end, p.link));
                    links.push(link);
                }
                shown.push_str(&line);
            }
            let rows = if max_lines == usize::MAX { usize::MAX } else { 2 };
            let fmt = TextFormat::simple(font(14.0), p.text);
            let gap = ui.spacing().item_spacing.y;
            let (resp, hit) = bidi::Reading { links: &colors, width, full: true, rows, gap, empty: Some(6.0), ..bidi::Reading::new(&shown, fmt) }.show(ui);
            if let Some(k) = hit {
                follow(resp, &links[k]);
            }
            return;
        }
        for line in text.lines().take(max_lines) {
            if line.trim().is_empty() {
                ui.add_space(6.0);
                continue;
            }
            // One wrapped text block per line, with the links as clickable ranges (separate
            // widgets per word drew links on top of the line before them).
            let (line, links) = links_in(line);
            let mut job = LayoutJob::default();
            let mut at = 0;
            for (r, _) in &links {
                job.append(&line[at..r.start], 0.0, TextFormat::simple(font(14.0), p.text));
                job.append(&line[r.clone()], 0.0, TextFormat::simple(font(14.0), p.link));
                at = r.end;
            }
            job.append(&line[at..], 0.0, TextFormat::simple(font(14.0), p.text));
            job.wrap.max_width = width;
            job.wrap.max_rows = if max_lines == usize::MAX { 50 } else { 2 };
            let g = ui.painter().layout_job(job);
            let (r, resp) = ui.allocate_exact_size(vec2(width, g.size().y), Sense::click_and_drag());
            // the link under the pointer, if any
            let hit = resp.hover_pos().and_then(|pos| {
                let rel = pos - r.min;
                let c = g.cursor_from_pos(rel).index.0;
                [c.saturating_sub(1), c].into_iter().find_map(|i| {
                    let (a, b) = (g.pos_from_cursor(CCursor::new(i)), g.pos_from_cursor(CCursor::new(i + 1)));
                    let inside = a.min.y == b.min.y && rel.x >= a.min.x && rel.x <= b.min.x && rel.y >= a.min.y && rel.y <= a.max.y;
                    let byte = line.char_indices().nth(i).map_or(line.len(), |c| c.0);
                    inside.then(|| links.iter().position(|(range, _)| range.contains(&byte))).flatten()
                })
            });
            // (drawn through egui's label selection, so the text can be selected and copied)
            egui::text_selection::LabelSelectionState::label_text_selection(ui, &resp, r.min, g, p.text, egui::Stroke::NONE);
            if let Some(k) = hit {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                follow(resp, &links[k].1);
            }
        }
    }

    fn comments(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let p = self.pal;
        let Some(now) = &self.now else { return };
        let comments = now.comments.clone();
        let loading = now.comments_loading;
        let newest = now.comments_newest;
        let replies = now.replies.clone();
        let more = now.replies_more.clone();
        let Some(c) = comments else {
            if loading || now.watch.is_none() && now.watch_error.is_none() {
                // shaped like the comments on their way
                let c = skeleton(ui, p);
                let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::hover());
                ui.painter().rect_filled(Rect::from_min_size(r.min, vec2(150.0, 20.0)), 6.0, c);
                for w in [0.7, 0.45, 0.6, 0.35] {
                    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 66.0), Sense::hover());
                    ui.painter().circle_filled(r.min + vec2(20.0, 24.0), 20.0, c);
                    ui.painter().rect_filled(Rect::from_min_size(r.min + vec2(52.0, 8.0), vec2(120.0, 11.0)), 5.0, c);
                    ui.painter().rect_filled(Rect::from_min_size(r.min + vec2(52.0, 28.0), vec2((r.width() - 60.0) * w, 13.0)), 5.0, c);
                }
            } else if now.watch.as_ref().map(|w| w.comments_cont.is_none()).unwrap_or(false) {
                ui.label(egui::RichText::new("Comments are turned off.").color(p.dim));
            }
            return;
        };
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(if c.count.is_empty() { "Comments".to_string() } else if c.count.to_lowercase().contains("comment") { c.count.clone() } else { format!("{} Comments", c.count) }).font(bold(19.0)).color(p.text));
            ui.add_space(24.0);
            if c.sort_top.is_some() {
                // YouTube's "Sort by" menu
                let resp = ui.add(egui::Button::new(egui::RichText::new(format!("{}  Sort by", icon::SORT)).font(bold(14.0)).color(p.text)).fill(Color32::TRANSPARENT));
                egui::Popup::menu(&resp).show(|ui| {
                    ui.set_min_width(170.0);
                    for (label, is_new) in [("Top comments", false), ("Newest first", true)] {
                        let on = newest == is_new;
                        let r = ui.add(egui::Button::new(egui::RichText::new(label).color(p.text)).fill(if on { p.line } else { Color32::TRANSPARENT }));
                        if r.clicked() && !on {
                            acts.push(Act::LoadComments(is_new));
                        }
                    }
                });
            }
        });
        ui.add_space(12.0);
        for (i, cm) in c.items.iter().enumerate() {
            self.comment(ui, cm, acts);
            if !cm.replies.is_empty() && cm.replies_cont.is_some() {
                ui.horizontal(|ui| {
                    ui.add_space(52.0);
                    let open = replies.contains_key(&i);
                    let label = format!("{}  {} {}", if open { icon::UP } else { icon::DOWN }, cm.replies, if cm.replies == "1" { "reply" } else { "replies" });
                    if ui.add(egui::Button::new(egui::RichText::new(label).color(p.link).font(bold(14.0))).fill(Color32::TRANSPARENT)).clicked() {
                        acts.push(Act::Replies(i));
                    }
                });
                if let Some(r) = replies.get(&i) {
                    if r.items.is_empty() {
                        ui.horizontal(|ui| {
                            ui.add_space(60.0);
                            ui.spinner();
                        });
                    }
                    for rc in &r.items {
                        ui.horizontal(|ui| {
                            ui.add_space(52.0);
                            ui.vertical(|ui| self.comment(ui, rc, acts));
                        });
                    }
                    if !r.items.is_empty() && r.cont.is_some() {
                        ui.horizontal(|ui| {
                            ui.add_space(52.0);
                            if more.contains(&i) {
                                ui.add_space(8.0);
                                ui.spinner();
                            } else if ui.add(egui::Button::new(egui::RichText::new(format!("{}  Show more replies", icon::REPLY)).color(p.link).font(bold(14.0))).fill(Color32::TRANSPARENT)).clicked() {
                                acts.push(Act::MoreReplies(i));
                            }
                        });
                    }
                }
            }
            ui.add_space(10.0);
        }
        if loading {
            ui.vertical_centered(|ui| ui.spinner());
        }
        ui.add_space(30.0);
    }

    fn comment(&mut self, ui: &mut Ui, c: &Comment, acts: &mut Vec<Act>) {
        let p = self.pal;
        let size = if c.reply { 26.0 } else { 40.0 };
        ui.horizontal_top(|ui| {
            let (ar, aresp) = ui.allocate_exact_size(vec2(size, size), Sense::click());
            self.avatar(ui, ar, &c.avatar, &c.author);
            if aresp.clicked() && !c.author_id.is_empty() {
                acts.push(Act::Channel(c.author_id.clone()));
            }
            ui.add_space(4.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 3.0;
                ui.horizontal(|ui| {
                    let author = egui::RichText::new(&c.author).font(bold(13.0));
                    if c.creator {
                        egui::Frame::new().fill(p.surface).corner_radius(10).inner_margin(egui::Margin::symmetric(6, 1)).show(ui, |ui| bidi::label(ui, author.color(p.text)));
                    } else {
                        bidi::label(ui, author.color(p.text));
                    }
                    ui.label(egui::RichText::new(&c.published).font(font(12.5)).color(p.dim));
                });
                // a long one shows its beginning, so it doesn't push the others away
                let key = Id::new(("comment-open", &c.author_id, &c.text));
                let open = ui.data(|d| d.get_temp::<bool>(key)).unwrap_or(false);
                let short = beginning(&c.text);
                self.rich_text(ui, short.as_deref().filter(|_| !open).unwrap_or(&c.text), acts, usize::MAX);
                if short.is_some() {
                    let label = egui::RichText::new(if open { "Show less" } else { "Read more" }).font(bold(13.0)).color(p.dim);
                    if ui.add(egui::Label::new(label).selectable(false).sense(Sense::click())).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        ui.data_mut(|d| d.insert_temp(key, !open));
                    }
                }
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(format!("{}  {}", icon::LIKE, c.likes)).font(font(12.5)).color(p.dim));
                    if c.hearted {
                        ui.label(egui::RichText::new("♥").color(p.accent));
                    }
                });
            });
        });
    }

    fn related(&mut self, ui: &mut Ui, acts: &mut Vec<Act>, wide: bool) {
        let p = self.pal;
        let Some(now) = &self.now else { return };
        let Some(w) = now.watch.clone() else {
            if now.watch_error.is_none() && !self.settings.hide_related {
                skeleton_rows(ui, p, if wide { 220.0 } else { 168.0 }, 8);
            }
            return;
        };
        let cur = now.video.id.clone();
        let list = now.list.clone();
        if now.transcript.is_some() {
            self.transcript_box(ui, acts);
            ui.add_space(12.0);
        }
        if !self.queue.is_empty() {
            self.queue_box(ui, acts);
            ui.add_space(12.0);
        }
        if let Some(pl) = &w.playlist {
            egui::Frame::new().stroke(Stroke::new(1.0, p.line)).corner_radius(12).inner_margin(10).show(ui, |ui| {
                ui.set_width(ui.available_width());
                bidi::label(ui, egui::RichText::new(&pl.title).font(bold(16.0)).color(p.text));
                let idx = pl.videos.iter().position(|v| v.id == cur).map(|i| i + 1).unwrap_or(0);
                let (mut shuffle, mut looped) = (self.shuffle, self.loop_list);
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(format!("{idx} / {}", pl.videos.len())).color(p.dim));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if toggle_icon(ui, self.shuffle, icon::SHUFFLE, if self.shuffle { "Shuffle is on" } else { "Shuffle" }, p) {
                            shuffle = !shuffle;
                        }
                        if toggle_icon(ui, self.loop_list, icon::LOOP, if self.loop_list { "Looping the playlist" } else { "Loop the playlist" }, p) {
                            looped = !looped;
                        }
                    });
                });
                if shuffle != self.shuffle {
                    self.set_shuffle(shuffle);
                }
                self.loop_list = looped;
                ui.add_space(6.0);
                // the list scrolls to the video playing when that changes (only this list: never
                // the column around it)
                let (at_key, y_key) = (Id::new("pl-box-at"), Id::new("pl-box-y"));
                let scrolled_for: Option<String> = ui.data(|d| d.get_temp(at_key));
                let mut area = egui::ScrollArea::vertical().id_salt("pl-box").max_height(320.0);
                if let Some(y) = ui.data_mut(|d| d.remove_temp::<f32>(y_key)) {
                    area = area.vertical_scroll_offset(y);
                }
                area.show(ui, |ui| {
                    let top = ui.min_rect().top();
                    for v in &pl.videos {
                        if v.id == cur {
                            let r = ui.cursor();
                            ui.painter().rect_filled(Rect::from_min_size(r.min - vec2(4.0, 2.0), vec2(ui.available_width() + 8.0, 64.0)), 6.0, p.surface);
                            if scrolled_for.as_deref() != Some(cur.as_str()) {
                                let y = (r.top() - top - 100.0).max(0.0);
                                ui.data_mut(|d| {
                                    d.insert_temp(y_key, y);
                                    d.insert_temp(at_key, cur.clone());
                                });
                                ui.ctx().request_repaint();
                            }
                        }
                        let before = acts.len();
                        self.video_row(ui, v, 100.0, acts, None);
                        if acts.len() > before {
                            if let Some(Act::Play(_, _, l)) = acts.last_mut() {
                                *l = Some(pl.id.clone());
                            }
                        }
                        ui.add_space(4.0);
                    }
                });
            });
            ui.add_space(12.0);
        }
        let _ = list;
        if self.settings.hide_related {
            return;
        }
        let thumb_w = if wide { 220.0 } else { 168.0 };
        // YouTube's chips: "All", "From <channel>", "Related", "For you"…
        if w.related.chips.len() > 1 {
            let labels: Vec<&str> = w.related.chips.iter().map(|c| c.label.as_str()).collect();
            let on = self.now.as_ref().map(|n| n.related_chip).unwrap_or(0);
            if let Some(i) = crate::views::chip_bar(ui, "related", &labels, on, p) {
                self.related_chip(i);
                self.related_to_top = true;
            }
            ui.add_space(12.0);
        }
        if w.related.items.is_empty() && self.now.as_ref().is_some_and(|n| n.related_loading) {
            skeleton_rows(ui, p, thumb_w, 8);
            return;
        }
        let items: Vec<Item> = w.related.items.iter().filter(|i| self.show_item(i)).cloned().collect();
        // Shorts go on a shelf of their own where the first one was, as on YouTube: in the
        // list they'd push the videos out of sight
        let is_short = |i: &Item| matches!(i, Item::Video(v) if v.short);
        let shelf_at = items.iter().position(is_short);
        let (shorts, items): (Vec<Item>, Vec<Item>) = items.into_iter().partition(is_short);
        let shorts: Vec<Video> = shorts.into_iter().filter_map(|i| if let Item::Video(v) = i { Some(v) } else { None }).collect();
        for n in 0..=items.len() {
            if shelf_at == Some(n) {
                self.shorts_shelf(ui, &shorts, &cur, acts);
            }
            let Some(it) = items.get(n) else { break };
            match it {
                Item::Video(v) => {
                    self.video_row(ui, v, thumb_w, acts, None);
                }
                Item::Playlist(pl) => {
                    let pl = pl.clone();
                    let v = Video { id: String::new(), title: pl.title.clone(), channel: if pl.mix { "Mix".into() } else { pl.channel.clone() }, ..Default::default() };
                    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), thumb_w * 9.0 / 16.0), Sense::click());
                    if resp.hovered() {
                        ui.painter().rect_filled(r.expand(3.0), 8.0, p.hover);
                    }
                    let th = Rect::from_min_size(r.min, vec2(thumb_w, thumb_w * 9.0 / 16.0));
                    match self.images.get(&pl.thumb, 480) {
                        Some(t) => egui::Image::new(&t).corner_radius(8).paint_at(ui, th),
                        None => {
                            ui.painter().rect_filled(th, 8.0, p.surface);
                        }
                    }
                    ui.painter().text(th.right_bottom() - vec2(6.0, 6.0), Align2::RIGHT_BOTTOM, format!("{} {}", icon::LIST, pl.count), font(11.5), Color32::WHITE);
                    let (tx, tw) = (th.right() + 10.0, r.width() - thumb_w - 12.0);
                    let g = bidi::galley(ui.painter(), &v.title, bold(14.0), p.text, tw, 2);
                    let gh = g.size().y;
                    ui.painter().galley(pos2(bidi::draw_x(&g, tx, tx + tw), r.top()), g, p.text);
                    bidi::text(ui.painter(), pos2(tx, r.top() + gh + 4.0), Align2::LEFT_TOP, &v.channel, font(12.5), p.dim);
                    if resp.clicked() {
                        acts.push(Act::Playlist(pl.id.clone()));
                    }
                }
                Item::Channel(_) => {}
            }
            ui.add_space(8.0);
        }
        if w.related.cont.is_some() {
            let near = ui.clip_rect().bottom() + 400.0 > ui.min_rect().bottom();
            ui.vertical_centered(|ui| ui.spinner());
            if near {
                self.load_more_related();
            }
        }
        ui.add_space(20.0);
    }

    /// What you queued, in the order it plays: click one to play it now, × to take it out.
    /// "Save to": your playlists with the ones the video is in ticked, and a new one.
    fn save_popup(&mut self, resp: &egui::Response, video: &Video, acts: &mut Vec<Act>) {
        let p = self.pal;
        let menu = self.save_menu.as_ref().filter(|(id, _)| *id == video.id).and_then(|(_, r)| r.clone());
        let mut form = self.new_playlist.clone();
        // (above the button, where there's room for the list, also while it's loading)
        egui::Popup::menu(resp)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .align(egui::RectAlign::TOP_START)
            .align_alternatives(&[egui::RectAlign::BOTTOM_START])
            .show(|ui| {
            ui.set_min_width(260.0);
            ui.label(egui::RichText::new("Save to…").font(bold(15.0)).color(p.text));
            ui.add_space(4.0);
            match &menu {
                None => {
                    ui.spinner();
                }
                Some(Err(e)) => {
                    ui.label(egui::RichText::new(e).color(p.dim));
                }
                Some(Ok(opts)) => {
                    egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
                        for o in opts {
                            // a row with a tick box that shows on the dark popup too
                            let w = ui.available_width();
                            let (r, row) = ui.allocate_exact_size(vec2(w, 32.0), Sense::click());
                            if row.hovered() {
                                ui.painter().rect_filled(r, 6.0, p.hover);
                            }
                            let bx = Rect::from_center_size(pos2(r.left() + 16.0, r.center().y), vec2(18.0, 18.0));
                            if o.has {
                                ui.painter().rect_filled(bx, 4.0, p.text);
                                ui.painter().text(bx.center(), Align2::CENTER_CENTER, icon::CHECK, icon_font(12.0), p.bg);
                            } else {
                                ui.painter().rect_stroke(bx, 4.0, Stroke::new(1.5, p.dim), egui::StrokeKind::Inside);
                            }
                            let privacy = match o.privacy.as_str() {
                                "PRIVATE" => "Private",
                                "UNLISTED" => "Unlisted",
                                _ => "",
                            };
                            let pw = if privacy.is_empty() { 0.0 } else { 60.0 };
                            let g = bidi::galley(ui.painter(), &o.title, font(14.0), p.text, w - 40.0 - pw, 1);
                            let x = r.left() + 34.0;
                            ui.painter().galley(pos2(bidi::draw_x(&g, x, x + g.size().x), r.center().y - g.size().y / 2.0), g, p.text);
                            if !privacy.is_empty() {
                                ui.painter().text(pos2(r.right() - 6.0, r.center().y), Align2::RIGHT_CENTER, privacy, font(11.5), p.dim);
                            }
                            if row.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                acts.push(Act::SaveTo(video.clone(), o.id.clone(), o.title.clone(), !o.has));
                            }
                        }
                    });
                    ui.separator();
                    ui.label(egui::RichText::new("New playlist").font(bold(13.5)).color(p.text));
                    let te = bidi::text_edit(ui, &mut form.0, font(14.0), false, "new-playlist", |t| t.hint_text("Title").char_limit(150).desired_width(f32::INFINITY));
                    ui.horizontal(|ui| {
                        for (k, label) in [("PRIVATE", "Private"), ("UNLISTED", "Unlisted"), ("PUBLIC", "Public")] {
                            if ui.selectable_label(form.1 == k, label).clicked() {
                                form.1 = k;
                            }
                        }
                    });
                    let enter = te.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    let ok = !form.0.trim().is_empty();
                    if (ui.add_enabled(ok, egui::Button::new(format!("{}  Create", icon::ADD))).clicked() || enter) && ok {
                        acts.push(Act::CreatePlaylist(video.clone(), form.0.trim().to_string(), form.1.to_string()));
                    }
                }
            }
        });
        self.new_playlist = form;
    }

    /// The transcript: the current line lit, a click seeks there, and a search box.
    fn transcript_box(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let p = self.pal;
        let Some(mut tr) = self.now.as_mut().and_then(|n| n.transcript.take()) else { return };
        let (t_now, playing, speed) = self.player.as_ref().map_or((0.0, false, 1.0), |pl| pl.snapshot(|s| (s.time, !s.paused, s.speed)));
        let mut close = false;
        let mut switch = None;
        egui::Frame::new().stroke(Stroke::new(1.0, p.line)).corner_radius(12).inner_margin(10).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Transcript").font(bold(16.0)).color(p.text));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(28.0, 28.0), Sense::hover());
                    if icon_button(ui, r, icon::CLOSE, 12.0, p, "Close the transcript").clicked() {
                        close = true;
                    }
                    if tr.tracks.len() > 1 {
                        let name = |t: &(String, String, String, bool)| if t.1.is_empty() { t.0.clone() } else { t.1.clone() };
                        let now = bidi::wt(ui, tr.tracks.get(tr.track).map(name).unwrap_or_default());
                        egui::ComboBox::from_id_salt("transcript-lang").selected_text(now).show_ui(ui, |ui| {
                            for (i, t) in tr.tracks.iter().enumerate() {
                                if ui.selectable_label(i == tr.track, bidi::wt(ui, name(t))).clicked() && i != tr.track {
                                    switch = Some(i);
                                }
                            }
                        });
                    }
                });
            });
            bidi::text_edit(ui, &mut tr.search, font(14.0), false, "search-transcript", |t| t.hint_text("Search in the transcript").desired_width(f32::INFINITY));
            ui.add_space(6.0);
            match &tr.lines {
                None => skeleton_rows(ui, p, 60.0, 4),
                Some(Err(e)) => {
                    ui.label(egui::RichText::new(format!("Couldn't load the transcript: {e}")).color(p.dim));
                }
                Some(Ok(lines)) => {
                    let cur = lines.iter().rposition(|(s, _)| *s <= t_now + 0.25);
                    let q = tr.search.trim().to_lowercase();
                    let mut sa = egui::ScrollArea::vertical().id_salt("transcript").max_height(420.0).auto_shrink([false, true]);
                    if let Some(y) = tr.scroll_to.take() {
                        sa = sa.vertical_scroll_offset(y);
                    }
                    let mut scroll_to = None;
                    let mut found = 0;
                    sa.show(ui, |ui| {
                        let top = ui.min_rect().top();
                        let w = ui.available_width();
                        for (i, (at, text)) in lines.iter().enumerate() {
                            if !q.is_empty() && !text.to_lowercase().contains(&q) {
                                continue;
                            }
                            found += 1;
                            let time = ui.painter().layout_no_wrap(clock(*at), bold(12.0), p.dim);
                            let tw = 58.0;
                            let g = bidi::galley(ui.painter(), text, font(14.0), p.text, w - tw - 12.0, 8);
                            let (r, resp) = ui.allocate_exact_size(vec2(w, g.size().y.max(time.size().y) + 10.0), Sense::click());
                            let now_line = cur == Some(i);
                            if now_line || resp.hovered() {
                                ui.painter().rect_filled(r, 8.0, if now_line { p.surface } else { p.hover });
                            }
                            let tb = Rect::from_min_size(r.min + vec2(4.0, 5.0), vec2(time.size().x + 10.0, time.size().y + 2.0));
                            ui.painter().rect_filled(tb, 4.0, p.surface2);
                            ui.painter().galley(tb.min + vec2(5.0, 1.0), time, p.dim);
                            ui.painter().galley(pos2(bidi::draw_x(&g, r.left() + tw + 4.0, r.right() - 8.0), r.top() + 5.0), g, p.text);
                            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                acts.push(Act::Seek(*at));
                            }
                            if q.is_empty() && now_line && tr.last_line != cur {
                                // (only this list scrolls along, never the page)
                                scroll_to = Some((r.top() - top - 140.0).max(0.0));
                            }
                        }
                        if !q.is_empty() && found == 0 {
                            ui.label(egui::RichText::new("No lines match.").color(p.dim));
                        }
                    });
                    if q.is_empty() {
                        tr.last_line = cur;
                    }
                    if scroll_to.is_some() {
                        tr.scroll_to = scroll_to;
                        ui.ctx().request_repaint();
                    }
                    // (awake again when the next line starts)
                    if let Some((next, _)) = lines.get(cur.map_or(0, |c| c + 1)).filter(|_| playing) {
                        let wait = ((next - t_now) / speed.max(0.07)).clamp(0.05, 30.0);
                        ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(wait));
                    }
                }
            }
        });
        if let Some(n) = &mut self.now {
            if !close {
                n.transcript = Some(tr);
            }
        }
        if close {
            acts.push(Act::Transcript(None));
        } else if let Some(i) = switch {
            acts.push(Act::Transcript(Some(i)));
        }
    }

    fn queue_box(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let p = self.pal;
        let queue = self.queue.clone();
        let mut remove = None;
        let mut clear = false;
        egui::Frame::new().stroke(Stroke::new(1.0, p.line)).corner_radius(12).inner_margin(10).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Queue").font(bold(16.0)).color(p.text));
                ui.label(egui::RichText::new(format!("{}", queue.len())).color(p.dim));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.link("Clear").clicked() {
                        clear = true;
                    }
                });
            });
            ui.add_space(6.0);
            egui::ScrollArea::vertical().id_salt("queue-box").max_height(320.0).show(ui, |ui| {
                for (i, v) in queue.iter().enumerate() {
                    self.video_row(ui, v, 100.0, acts, Some(&mut |app: &mut App, ui: &mut Ui, r: Rect| {
                        if icon_button(ui, Rect::from_min_size(pos2(r.right() - 30.0, r.top()), vec2(28.0, 28.0)), icon::CLOSE, 11.0, app.pal, "Remove from queue").clicked() {
                            remove = Some(i);
                        }
                    }));
                    ui.add_space(4.0);
                }
            });
        });
        if clear {
            self.queue.clear();
        } else if let Some(i) = remove.filter(|i| *i < self.queue.len()) {
            self.queue.remove(i);
        }
    }

    /// One row of Shorts between the related videos, with the rest a click away.
    fn shorts_shelf(&mut self, ui: &mut Ui, shorts: &[Video], playing: &str, acts: &mut Vec<Act>) {
        let p = self.pal;
        let (w, gap) = (ui.available_width(), 10.0);
        let cols = (((w + gap) / (120.0 + gap)).floor() as usize).clamp(2, 8);
        let card = vec2((w - gap * (cols as f32 - 1.0)) / cols as f32, 0.0);
        let card = vec2(card.x, card.x * 16.0 / 9.0 + 90.0);
        let id = Id::new(("shorts-open", playing));
        let mut open = ui.data(|d| d.get_temp::<bool>(id)).unwrap_or(false);
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(icon::SHORTS).font(icon_font(17.0)).color(p.accent));
            ui.label(egui::RichText::new("Shorts").font(bold(16.0)).color(p.text));
            if shorts.len() > cols {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button(if open { "Show less" } else { "Show more" }).clicked() {
                        open = !open;
                        ui.data_mut(|d| d.insert_temp(id, open));
                    }
                });
            }
        });
        ui.add_space(6.0);
        let shown = if open { shorts } else { &shorts[..shorts.len().min(cols)] };
        let before = acts.len();
        for row in shown.chunks(cols) {
            let (r, _) = ui.allocate_exact_size(vec2(w, card.y), Sense::hover());
            if ui.is_rect_visible(r) {
                for (i, v) in row.iter().enumerate() {
                    self.short_card(ui, Rect::from_min_size(r.min + vec2(i as f32 * (card.x + gap), 0.0), card), v, acts);
                }
            }
            ui.add_space(8.0);
        }
        self.note_shorts(shorts, acts, before);
        ui.add_space(8.0);
    }

    // ------------------------------------------------------------------ mini player / full screen

    pub fn miniplayer(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let Some(now) = &self.now else { return };
        if !self.settings.miniplayer || self.player.is_none() || self.popout.is_some() {
            return;
        }
        let st = self.snap();
        if st.error.is_some() {
            return;
        }
        let p = self.pal;
        let title = self.title_of(&now.video.clone()).into_owned();
        let screen = ui.max_rect();
        let w = 400.0f32.min(screen.width() * 0.4);
        let h = w * 9.0 / 16.0;
        let bar_h = 64.0;
        // rises into place when it appears
        let rise = appear(ui, Id::new("mini-in"), 0.25);
        let video = Rect::from_min_size(pos2(screen.right() - w - 16.0, screen.bottom() - h - bar_h - 16.0 + 40.0 * (1.0 - rise)), vec2(w, h));
        let bar = Rect::from_min_size(pos2(video.left(), video.bottom()), vec2(w, bar_h));
        egui::Area::new(Id::new("mini")).order(egui::Order::Middle).fixed_pos(video.min).show(ui.ctx(), |ui| {
            if rise < 1.0 {
                ui.multiply_opacity(rise);
            }
            let (all, _) = ui.allocate_exact_size(vec2(w, h + bar_h), Sense::hover());
            ui.painter().rect_filled(all.expand(1.0), 10.0, p.line);
            ui.painter().rect_filled(bar, egui::CornerRadius { nw: 0, ne: 0, sw: 10, se: 10 }, if p.dark { theme::hex(0x212121) } else { Color32::WHITE });
            let resp = ui.interact(video, Id::new("mini-video"), Sense::click());
            if resp.clicked() {
                acts.push(Act::Go(Page::Watch));
            }
            if resp.hovered() && self.settings.wheel_volume {
                let dy = wheel(ui);
                if dy != 0.0 {
                    self.change_volume(if dy > 0.0 { 5.0 } else { -5.0 });
                }
            }
            // progress line
            // (a click or drag on it jumps there)
            let mut t = st.time;
            let mut thick = 2.0;
            if st.duration > 0.0 && !(st.live && !st.from_start) {
                let seek = ui.interact(Rect::from_min_size(bar.min, vec2(w, 11.0)), Id::new("mini-seek"), Sense::click_and_drag());
                let hot = ui.ctx().animate_bool_with_time(Id::new("mini-seek-hot"), seek.hovered() || seek.dragged(), 0.12);
                thick += 3.0 * hot;
                if let Some(pp) = seek.interact_pointer_pos() {
                    t = ((pp.x - bar.left()) / w).clamp(0.0, 1.0) as f64 * st.duration;
                }
                if seek.drag_stopped() || seek.clicked() {
                    if let (true, Some(pl)) = (seek.interact_pointer_pos().is_some() && !st.eof, &self.player) {
                        pl.seek_to(t);
                    } else {
                        acts.push(Act::Seek(t));
                    }
                }
            }
            let frac = if st.duration > 0.0 { (t / st.duration).clamp(0.0, 1.0) as f32 } else { 0.0 };
            ui.painter().rect_filled(Rect::from_min_size(bar.min, vec2(w, thick)), 0.0, p.line);
            ui.painter().rect_filled(Rect::from_min_size(bar.min, vec2(w * frac, thick)), 0.0, p.accent);
            let has_next = self.next_video().is_some();
            // (room for the buttons on the right: three, or four with Next)
            let buttons = if has_next { 158.0 } else { 120.0 };
            let g = bidi::galley(ui.painter(), &title, bold(13.5), p.text, w - buttons - 20.0, 1);
            ui.painter().galley(pos2(bidi::draw_x(&g, bar.left() + 12.0, bar.left() + w - buttons - 8.0), bar.top() + 12.0), g, p.text);
            if ui.interact(Rect::from_min_max(bar.min + vec2(8.0, 12.0), pos2(bar.right() - buttons, bar.bottom())), Id::new("mini-title"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                acts.push(Act::Go(Page::Watch));
            }
            ui.painter().text(pos2(bar.left() + 12.0, bar.top() + 34.0), Align2::LEFT_TOP, if st.live && !st.from_start { "● LIVE".to_string() } else { format!("{} / {}", clock(t), clock(st.duration)) }, font(12.0), if st.live && !st.from_start { theme::hex(0xff4e45) } else { p.dim });
            let cy = bar.center().y;
            let pal = p;
            if icon_button(ui, Rect::from_center_size(pos2(bar.right() - 22.0, cy), vec2(34.0, 34.0)), icon::CLOSE, 13.0, pal, "Close").clicked() {
                self.close_video();
                return;
            }
            // (Next goes between Close and Play: Close stays in its corner)
            let mut x = bar.right() - 60.0;
            if has_next {
                if icon_button(ui, Rect::from_center_size(pos2(x, cy), vec2(34.0, 34.0)), icon::NEXT, 14.0, pal, "Next (Shift+N)").clicked() {
                    acts.push(Act::PlayNext);
                }
                x -= 38.0;
            }
            if icon_button(ui, Rect::from_center_size(pos2(x, cy), vec2(34.0, 34.0)), if st.paused { icon::PLAY } else { icon::PAUSE }, 15.0, pal, "Play / pause").clicked() {
                if let Some(pl) = &self.player {
                    pl.toggle_pause();
                }
            }
            if icon_button(ui, Rect::from_center_size(pos2(x - 38.0, cy), vec2(34.0, 34.0)), icon::EXPAND, 14.0, pal, "Expand (i)").clicked() {
                acts.push(Act::Go(Page::Watch));
            }
        });
        if self.now.is_some() {
            self.video_rect = Some(video);
            self.video_round = [10.0, 0.0];
        }
    }

    pub fn watch_fullscreen(&mut self, ui: &mut Ui, r: Rect, acts: &mut Vec<Act>) {
        let st = self.snap();
        // while the video shows, the bars are handed to mpv to draw over it, see-through
        // (fading out toward the middle, as on YouTube); until then they're ours, solid
        let overlay = st.has_player && st.error.is_none() && self.popout.is_none() && self.now.is_some();
        self.overlay_video = overlay;
        if !overlay {
            ui.painter().rect_filled(r, 0.0, Color32::BLACK);
        }
        let popup_open = egui::Popup::is_any_open(ui.ctx());
        let show = st.paused || popup_open || self.mouse_moved.elapsed().as_secs_f32() < 2.5 || ui.rect_contains_pointer(Rect::from_min_max(pos2(r.left(), r.bottom() - CONTROLS_H - 20.0), r.max));
        self.video_area(ui, r, acts);
        if show {
            let controls = Rect::from_min_size(pos2(r.left(), r.bottom() - CONTROLS_H), vec2(r.width(), CONTROLS_H));
            let below = Rect::from_min_max(pos2(r.left(), controls.top() - 90.0), r.max);
            if overlay {
                gradient(ui.painter(), below, &[(0.0, 0), (90.0 / below.height(), 120), (1.0, 200)]);
            }
            self.controls(ui, controls, false, acts);
            if overlay {
                self.overlay_rects.push(below);
            } else {
                self.video_holes.push(controls);
            }
            // title at the top
            if let Some(n) = &self.now {
                let v = n.video.clone();
                let t = self.title_of(&v).into_owned();
                let top = Rect::from_min_size(r.min, vec2(r.width(), 52.0));
                let shade = Rect::from_min_size(r.min, vec2(r.width(), 110.0));
                if overlay {
                    gradient(ui.painter(), shade, &[(0.0, 190), (0.5, 110), (1.0, 0)]);
                } else {
                    ui.painter().rect_filled(top, 0.0, Color32::from_black_alpha(235));
                }
                let g = bidi::galley(ui.painter(), &t, bold(18.0), Color32::WHITE, r.width() - 40.0, 1);
                let x = r.left() + 20.0;
                ui.painter().galley(pos2(bidi::draw_x(&g, x, x + g.size().x), top.center().y - g.size().y / 2.0), g, Color32::WHITE);
                if overlay {
                    self.overlay_rects.push(shade);
                } else {
                    self.video_holes.push(top);
                }
            }
            if overlay {
                let ppp = ui.ctx().pixels_per_point();
                self.overlay_origin = [(r.left() * ppp).round() as i32, (r.top() * ppp).round() as i32];
            }
            let left = (2.6 - self.mouse_moved.elapsed().as_secs_f32()).max(0.05);
            ui.ctx().request_repaint_after(std::time::Duration::from_secs_f32(left));
        } else {
            ui.ctx().set_cursor_icon(egui::CursorIcon::None);
        }
    }

    /// Moves the mpv window over the reserved rect, cutting holes where our popups,
    /// menus and tooltips overlap it.
    pub fn place_video(&mut self) {
        let ctx = self.ctx.clone();
        let rect = self.video_rect.take();
        let mut holes = std::mem::take(&mut self.video_holes);
        if self.popout.is_some() {
            if let Some(pl) = &mut self.player {
                pl.stretch(false);
            }
            return; // the pop-out window has the video
        }
        let Some(pl) = &mut self.player else { return };
        let (active, size) = pl.snapshot(|s| (!s.video_id.is_empty() && s.error.is_none(), s.size));
        let Some(r) = rect.filter(|_| active) else {
            pl.place(None, vec![]);
            return;
        };
        // full screen on a screen of another shape (a landscape video on a portrait screen,
        // a short on a wide one): the bars glow with the video's colors (ambient mode)
        let screen = r.width() as f64 / r.height().max(1.0) as f64;
        let video = size.0 as f64 / size.1.max(1) as f64;
        let fill = self.fullscreen && self.overlay_video && self.settings.ambient && size.0 > 0 && (video / screen - 1.0).abs() > 0.03;
        pl.fill(fill.then_some(screen));
        let wide = r.height() as f64 * video;
        pl.stretch(size.0 > 0 && !fill && (wide - r.width() as f64).abs() < 1.5 + r.width() as f64 * 0.002);
        ctx.memory(|m| {
            for l in m.areas().visible_layer_ids() {
                // full screen's seek preview is drawn by mpv with the bars, no hole for it
                if l.id == Id::new("seek-tip") && self.fullscreen && self.overlay_video {
                    continue;
                }
                if matches!(l.order, egui::Order::Foreground | egui::Order::Tooltip | egui::Order::Debug) {
                    if let Some(a) = m.area_rect(l.id) {
                        holes.push(a.expand(2.0));
                    }
                }
            }
        });
        let ppp = ctx.pixels_per_point();
        let phys = [(r.left() * ppp).round() as i32, (r.top() * ppp).round() as i32, (r.width() * ppp).round() as i32, (r.height() * ppp).round() as i32];
        let mut local: Vec<[i32; 4]> = holes
            .iter()
            .filter_map(|h| {
                let i = h.intersect(r);
                (i.width() > 0.0 && i.height() > 0.0).then(|| {
                    let x0 = ((i.left() - r.left()) * ppp).floor() as i32;
                    let y0 = ((i.top() - r.top()) * ppp).floor() as i32;
                    let x1 = ((i.right() - r.left()) * ppp).ceil() as i32;
                    let y1 = ((i.bottom() - r.top()) * ppp).ceil() as i32;
                    [x0, y0, x1, y1]
                })
            })
            .collect();
        self.corners = None;
        let round = self.video_round.map(|r| (r * ppp).round() as i32);
        if !self.fullscreen && round != [0, 0] {
            let c = Corners { video: phys, round };
            local.extend(c.holes());
            // while the size changes, mpv would draw them in the wrong place
            if std::mem::replace(&mut self.corner_size, [phys[2], phys[3]]) == [phys[2], phys[3]] {
                self.corners = Some(c);
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(60));
            }
        }
        pl.place(Some(phys), local);
    }
}

/// The video's round corners (all in pixels). A window's shape has hard, jagged edges, so the
/// shape only leaves out what's fully outside, and mpv draws the page's own colors over the
/// edge itself, see-through as far as the curve covers each pixel.
pub struct Corners {
    /// x, y, w, h in our window
    video: [i32; 4],
    /// radius at the top and the bottom
    round: [i32; 2],
}

impl Corners {
    /// How much of pixel `x`, `y` (counted from the corner) is inside a corner of radius `r`.
    fn inside(x: i32, y: i32, r: i32) -> f32 {
        let c = |v: i32| r as f32 - v as f32 - 0.5;
        (r as f32 - c(x).hypot(c(y)) + 0.5).clamp(0.0, 1.0)
    }

    /// The round ones: which (right, bottom), and the radius.
    fn each(&self) -> impl Iterator<Item = (bool, bool, i32)> + '_ {
        [(false, false), (true, false), (false, true), (true, true)].into_iter().map(|(right, bottom)| (right, bottom, self.round[bottom as usize])).filter(|c| c.2 > 0)
    }

    /// What to cut out of the video window: x0, y0, x1, y1, row by row.
    fn holes(&self) -> Vec<[i32; 4]> {
        let [_, _, w, h] = self.video;
        let mut v = vec![];
        for (right, bottom, r) in self.each() {
            for y in 0..r {
                let n = (0..r).take_while(|x| Self::inside(*x, y, r) <= 0.0).count() as i32;
                if n > 0 {
                    let (x0, y0) = (if right { w - n } else { 0 }, if bottom { h - 1 - y } else { y });
                    v.push([x0, y0, x0 + n, y0 + 1]);
                }
            }
        }
        v
    }

    /// The squares around the corners, in our window: x, y, w, h.
    pub fn parts(&self) -> Vec<[i32; 4]> {
        let [x, y, w, h] = self.video;
        self.each().map(|(right, bottom, r)| [if right { x + w - r } else { x }, if bottom { y + h - r } else { y }, r, r]).collect()
    }

    /// The pictures for mpv to show over the corners (in the video window, premultiplied
    /// BGRA), from the page's pixels there.
    pub fn pictures(&self, page: &[Vec<u32>]) -> Vec<([i32; 4], Vec<u8>)> {
        let [vx, vy, ..] = self.video;
        self.each()
            .zip(self.parts())
            .zip(page)
            .map(|(((right, bottom, r), [x, y, w, h]), px)| {
                let mut out = Vec::with_capacity(px.len() * 4);
                for (i, c) in px.iter().enumerate() {
                    let (i, j) = (i as i32 % r, i as i32 / r);
                    let a = 1.0 - Self::inside(if right { r - 1 - i } else { i }, if bottom { r - 1 - j } else { j }, r);
                    // (in steps of 4, so a faint change in the glow isn't a new picture)
                    let ch = |s: u32| (((c >> s) & 0xfc) as f32 * a) as u8;
                    out.extend_from_slice(&[ch(0), ch(8), ch(16), (a * 255.0) as u8]);
                }
                ([x - vx, y - vy, w, h], out)
            })
            .collect()
    }
}

/// The theater player's height in a page of this size: at its tallest (all of it but the
/// controls), and scrolled down.
fn theater_heights(page: egui::Vec2) -> (f32, f32) {
    let wide = page.x * 9.0 / 16.0;
    let tall = wide.min(page.y - CONTROLS_H).max(200.0);
    (tall, wide.min(page.y * 0.72).clamp(200.0, tall))
}

/// Scrolls the theater player's height by `dy` (up is positive): the new fold, and what's left
/// of `dy` for the page below.
fn fold_scroll(fold: f32, room: f32, dy: f32, at_top: bool) -> (f32, f32) {
    if dy > 0.0 && !at_top {
        return (fold, dy);
    }
    let new = (fold - dy).clamp(0.0, room);
    (new, dy + (new - fold))
}

/// The "Most replayed" graph, `w` × `h` pixels: white and see-through, rising from the bottom
/// as high as each part is watched, with a brighter edge (premultiplied BGRA, for mpv).
pub fn heat_picture(heat: &[f32], w: usize, h: usize) -> Vec<u8> {
    let n = heat.len() as isize;
    let at = |i: isize| heat[i.clamp(0, n - 1) as usize];
    let low = h as f32 * 0.1;
    let mut out = vec![0u8; w * h * 4];
    for x in 0..w {
        // a smooth curve (Catmull-Rom) through the points, each in the middle of its stretch
        let f = (x as f32 + 0.5) / w as f32 * n as f32 - 0.5;
        let i = f.floor() as isize;
        let t = f - i as f32;
        let (p0, p1, p2, p3) = (at(i - 1), at(i), at(i + 1), at(i + 2));
        let v = 0.5 * (2.0 * p1 + (p2 - p0) * t + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * t * t + (3.0 * p1 - p0 - 3.0 * p2 + p3) * t * t * t);
        let top = h as f32 - (low + v.clamp(0.0, 1.0) * (h as f32 - low));
        for y in 0..h {
            let cover = ((y + 1) as f32 - top).clamp(0.0, 1.0);
            let a = cover * if (y as f32) < top + 1.5 { 0.6 } else { 0.3 };
            let c = (a * 255.0).round() as u8;
            out[(y * w + x) * 4..(y * w + x) * 4 + 4].copy_from_slice(&[c, c, c, c]);
        }
    }
    out
}

/// Where a link in a description or a comment leads.
#[derive(Debug, PartialEq)]
enum Link {
    Url(String),
    Seek(f64),
    Tag(String),
}

/// A line of a description or a comment as it's shown (addresses are shorter), and which bytes of
/// that are links.
fn links_in(line: &str) -> (String, Vec<(std::ops::Range<usize>, Link)>) {
    let (mut out, mut links) = (String::new(), vec![]);
    for (i, word) in line.split(' ').enumerate() {
        if i > 0 {
            out.push(' ');
        }
        let core = word.trim_matches(|c: char| !c.is_ascii_digit() && c != ':');
        let (before, shown, after, link) = if is_url(word) {
            let bare = word.trim_start_matches("https://").trim_start_matches("http://").trim_start_matches("www.");
            let mut shown: String = bare.chars().take(48).collect();
            if bare.chars().count() > 48 {
                shown.push('…');
            }
            ("", shown, "", Link::Url(word.to_string()))
        } else if let Some(t) = core.contains(':').then(|| crate::yt::parse_clock(core)).flatten() {
            let (before, after) = word.split_once(core).unwrap_or(("", ""));
            (before, core.to_string(), after, Link::Seek(t))
        } else if word.starts_with('#') && word.len() > 1 {
            ("", word.to_string(), "", Link::Tag(word.to_string()))
        } else {
            out.push_str(word);
            continue;
        };
        out.push_str(before);
        links.push((out.len()..out.len() + shown.len(), link));
        out.push_str(&shown);
        out.push_str(after);
    }
    (out, links)
}

fn is_url(w: &str) -> bool {
    w.starts_with("https://") || w.starts_with("http://")
}

fn trim_num(s: f64) -> String {
    let t = format!("{s:.2}");
    t.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// Mouse wheel movement this frame (raw, before any scroll area takes it).
fn wheel(ui: &Ui) -> f32 {
    ui.input(|i| i.raw.events.iter().map(|e| if let egui::Event::MouseWheel { delta, .. } = e { delta.y } else { 0.0 }).sum())
}

/// The player's time / chapter / status text on one line between `x` and `limit`: the long
/// form when it fits, else the short one, cut with "…" if even that doesn't fit.
fn draw_status(ui: &Ui, long: &str, short: &str, x: f32, limit: f32, row_y: f32, fg: Color32) -> Rect {
    let room = (limit - x).max(40.0);
    let fits = |t: &str| ui.painter().layout_no_wrap(t.to_string(), font(13.5), fg).size().x <= room;
    let text = if fits(long) { long } else { short };
    if bidi::has_rtl(text) {
        // (a chapter's name)
        let g = bidi::galley(ui.painter(), text, font(13.5), fg, room, 1);
        let r = Rect::from_min_size(pos2(x, row_y - g.size().y / 2.0), g.size());
        ui.painter().galley(pos2(bidi::draw_x(&g, r.left(), r.right()), r.top()), g, fg);
        return r;
    }
    let mut job = egui::text::LayoutJob::default();
    // (a live stream's dot is red, as on YouTube)
    let (dot, rest) = text.strip_prefix('●').map_or(("", text), |r| ("●", r));
    job.append(dot, 0.0, egui::TextFormat::simple(font(13.5), theme::hex(0xff4e45)));
    job.append(rest, 0.0, egui::TextFormat::simple(font(13.5), fg));
    job.wrap = egui::text::TextWrapping { max_width: room, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
    let g = ui.painter().layout_job(job);
    let r = Rect::from_min_size(pos2(x, row_y - g.size().y / 2.0), g.size());
    ui.painter().galley(r.min, g, fg);
    r
}

/// The beginning of a long comment; `None` when it's short enough to show whole.
pub fn beginning(text: &str) -> Option<String> {
    const LINES: usize = 5;
    const CHARS: usize = 450;
    let mut out = String::new();
    let mut n = 0;
    for (i, line) in text.lines().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let room = CHARS.saturating_sub(n);
        let len = line.chars().count();
        if len > room {
            let cut: String = line.chars().take(room).collect();
            // at a word, unless there's none
            out.push_str(cut.rsplit_once(' ').map_or(cut.as_str(), |(a, _)| a));
            break;
        }
        out.push_str(line);
        n += len;
        if i + 1 == LINES {
            break;
        }
    }
    let out = out.trim_end();
    // (nothing is gained by hiding a few words or one more line)
    let hidden = text.chars().count() - out.chars().count();
    let more_lines = text.trim_end().lines().count().saturating_sub(out.lines().count());
    (hidden > 80 || more_lines > 2).then(|| format!("{out}…"))
}

/// A round icon button whose icon morphs between `icons.0` (off) and `icons.1` (on): the old
/// one shrinks and fades as the new one grows in.
#[allow(clippy::too_many_arguments)]
fn morph_button(ui: &mut Ui, r: Rect, salt: &str, icons: (&str, &str), on: bool, size: f32, p: theme::Pal, fg: Color32, tip: &str) -> egui::Response {
    let resp = ui.interact(r, Id::new(salt), Sense::click());
    let h = crate::views::hover_fade(ui, resp.id, resp.hovered());
    if h > 0.0 {
        let press = if resp.is_pointer_button_down_on() { 0.9 } else { 1.0 };
        ui.painter().circle_filled(r.center(), r.width().min(r.height()) / 2.0 * press, p.hover.gamma_multiply(h));
    }
    let t = ui.ctx().animate_bool_with_time_and_easing(resp.id.with("on"), on, 0.16, egui::emath::easing::cubic_out);
    for (ic, a) in [(icons.0, 1.0 - t), (icons.1, t)] {
        if a > 0.02 {
            ui.painter().text(r.center(), Align2::CENTER_CENTER, ic, icon_font(size * (0.6 + 0.4 * a)), fg.gamma_multiply(a));
        }
    }
    if tip.is_empty() { resp } else { resp.tip(tip) }
}

/// Fills `r` with black whose opacity runs top to bottom through `stops` (fraction, alpha).
fn gradient(painter: &egui::Painter, r: Rect, stops: &[(f32, u8)]) {
    let mut mesh = egui::Mesh::default();
    for (i, (f, a)) in stops.iter().enumerate() {
        let y = r.top() + r.height() * f.clamp(0.0, 1.0);
        let c = Color32::from_black_alpha(*a);
        mesh.colored_vertex(pos2(r.left(), y), c);
        mesh.colored_vertex(pos2(r.right(), y), c);
        if i > 0 {
            let b = (i as u32 - 1) * 2;
            mesh.add_triangle(b, b + 1, b + 2);
            mesh.add_triangle(b + 1, b + 3, b + 2);
        }
    }
    painter.add(egui::Shape::mesh(mesh));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_in_a_line() {
        let shown = |s: &str| {
            let (line, links) = links_in(s);
            let parts: Vec<String> = links.iter().map(|(r, _)| line[r.clone()].to_string()).collect();
            (line, parts, links.into_iter().map(|l| l.1).collect::<Vec<_>>())
        };
        let (line, parts, links) = shown("פרק (1:23) ואז https://www.example.com/a  #תגית וגם 7:00-8:00 סוף");
        assert_eq!(line, "פרק (1:23) ואז example.com/a  #תגית וגם 7:00-8:00 סוף");
        assert_eq!(parts, ["1:23", "example.com/a", "#תגית"]);
        assert_eq!(links, [Link::Seek(83.0), Link::Url("https://www.example.com/a".into()), Link::Tag("#תגית".into())]);
        let (line, parts, _) = shown(&format!("http://example.com/{}", "x".repeat(60)));
        assert_eq!((line.chars().count(), parts.len()), (49, 1));
        assert!(line.ends_with('…'));
        assert_eq!(shown("nothing # here: 5, a:b").1, Vec::<String>::new());
    }

    #[test]
    fn theater_fills_the_height() {
        // short window: all but the controls; scrolled, room for the page
        assert_eq!(theater_heights(vec2(1920.0, 900.0)), (900.0 - CONTROLS_H, 648.0));
        // tall window: the width is the limit
        assert_eq!(theater_heights(vec2(1600.0, 2000.0)), (900.0, 900.0));
        let (tall, short) = theater_heights(vec2(760.0, 250.0));
        assert!(short <= tall);
    }

    #[test]
    fn the_theater_player_scrolls_before_the_page() {
        assert_eq!(fold_scroll(0.0, 100.0, -30.0, true), (30.0, 0.0));
        // the rest goes to the page
        assert_eq!(fold_scroll(90.0, 100.0, -30.0, true), (100.0, -20.0));
        assert_eq!(fold_scroll(100.0, 100.0, -30.0, false), (100.0, -30.0));
        // back up: the page first
        assert_eq!(fold_scroll(100.0, 100.0, 30.0, false), (100.0, 30.0));
        assert_eq!(fold_scroll(100.0, 100.0, 30.0, true), (70.0, 0.0));
        assert_eq!(fold_scroll(10.0, 100.0, 30.0, true), (0.0, 20.0));
    }

    #[test]
    fn long_comments_are_cut() {
        assert_eq!(super::beginning("short"), None);
        assert_eq!(super::beginning(&"a\n".repeat(7)), None);
        assert_eq!(super::beginning(&"ab\n".repeat(30)).unwrap(), "ab\nab\nab\nab\nab…");
        let long = super::beginning(&"word ".repeat(300)).unwrap();
        assert!(long.chars().count() <= 451 && long.ends_with("word…"), "{long}");
        // letters of more than one byte
        assert!(super::beginning(&"שלום ".repeat(300)).unwrap().ends_with("שלום…"));
    }

    #[test]
    fn corners_are_round_and_alike() {
        let c = Corners { video: [100, 50, 200, 120], round: [12, 0] };
        let parts = c.parts();
        assert_eq!(parts, vec![[100, 50, 12, 12], [288, 50, 12, 12]]);
        // cut only in the top corners, the same on both sides
        let holes = c.holes();
        assert!(holes.iter().all(|h| h[3] <= 12 && (h[2] <= 12 || h[0] >= 188)));
        let cut = |left: bool| holes.iter().filter(|h| (h[0] == 0) == left).map(|h| h[2] - h[0]).sum::<i32>();
        assert_eq!(cut(true), cut(false));
        assert!(cut(true) > 12);
        // a white page: opaque in the corner itself, gone where the video is
        let page = vec![vec![0x00ff_ffff; 144]; 2];
        let pics = c.pictures(&page);
        assert_eq!(pics[0].0, [0, 0, 12, 12]);
        assert_eq!(pics[1].0, [188, 0, 12, 12]);
        let alpha = |p: usize, x: usize, y: usize| pics[p].1[(y * 12 + x) * 4 + 3];
        assert_eq!((alpha(0, 0, 0), alpha(0, 11, 11)), (255, 0));
        assert_eq!((alpha(1, 11, 0), alpha(1, 0, 11)), (255, 0));
        // the edge is soft
        assert!((0..12).any(|x| (1..255).contains(&alpha(0, x, 1))));
    }
}

/// "12:34" left on the sleep timer, or "end of video".
fn sleep_label(s: crate::app::Sleep) -> String {
    match s {
        crate::app::Sleep::At(at) => clock(at.saturating_duration_since(std::time::Instant::now()).as_secs_f64().ceil()),
        crate::app::Sleep::EndOfVideo => "end of video".into(),
    }
}

/// A round icon button that stays lit while its setting is on.
fn toggle_icon(ui: &mut Ui, on: bool, ic: &str, tip: &str, p: theme::Pal) -> bool {
    let (r, resp) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::click());
    let h = crate::views::hover_fade(ui, resp.id, resp.hovered());
    if on {
        ui.painter().circle_filled(r.center(), 16.0, p.chip_on);
    } else if h > 0.0 {
        ui.painter().circle_filled(r.center(), 16.0, p.hover.gamma_multiply(h));
    }
    ui.painter().text(r.center(), Align2::CENTER_CENTER, ic, icon_font(15.0), if on { p.chip_on_text } else { p.text });
    resp.tip(tip).clicked()
}
