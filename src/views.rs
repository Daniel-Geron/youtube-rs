//! Drawing: the frame (top bar, sidebar), video cards and lists, and every page except the
//! watch page (see `watch.rs`).

use crate::app::{Act, App, ChannelPage, FEED_HISTORY, FEED_PLAYLISTS, FEED_RECS, Page, PlaylistPage, SearchPage, Undo};
use crate::bidi::{self, Tip};
use crate::ext::{Category, SegAction};
use crate::feed;
use crate::store::{Codec, ThemePref};
use crate::theme::{self, bold, font, icon, icon_font};
use crate::tools::{self, Format};
use crate::yt::{ChannelItem, ChannelTab, Item, PlaylistItem, SearchFilter, Video};
use egui::{Align2, Color32, CornerRadius, Id, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2};

pub const TOP_H: f32 = 56.0;
const SIDE_W: f32 = 228.0;

impl App {
    pub fn draw(&mut self, ui: &mut Ui) {
        let full = ui.max_rect();
        // (full screen video: it fills the window itself, and its bars must stay see-through)
        if !(self.fullscreen && matches!(self.page, Page::Watch)) {
            ui.painter().rect_filled(full, 0.0, self.pal.bg);
        }
        self.backdrop = None;
        if !self.fullscreen {
            let tint = self.page_tint();
            let r = Rect::from_min_size(full.min, vec2(full.width(), full.height() * 0.6));
            crate::look::backdrop(ui.painter(), r, tint, self.pal.dark);
            self.backdrop = Some(crate::look::Backdrop { r, tint, dark: self.pal.dark });
        }
        let mut acts: Vec<Act> = vec![];
        self.video_rect = None;
        self.video_round = [0.0; 2];
        let page = std::mem::replace(&mut self.page, Page::Home);
        let mut page = page;
        if self.fullscreen && matches!(page, Page::Watch) {
            crate::frame::clear_caption();
            self.watch_fullscreen(ui, full, &mut acts);
        } else {
            let top = Rect::from_min_size(full.min, vec2(full.width(), TOP_H));
            // the menu button slides the sidebar in and out (pages without it switch at once)
            let open = ui.ctx().animate_bool_with_time_and_easing(Id::new("sidebar-open"), self.sidebar_open, 0.22, egui::emath::easing::cubic_out);
            let can_side = full.width() >= 900.0 && !matches!(page, Page::Watch);
            let side_w = if can_side { SIDE_W * open } else { 0.0 };
            let side = Rect::from_min_size(pos2(full.left(), top.bottom()), vec2(side_w, full.height() - TOP_H));
            let main = Rect::from_min_max(pos2(side.right(), top.bottom()), full.max);
            if side_w > 0.5 {
                let mut c = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_size(pos2(side.right() - SIDE_W, side.top()), vec2(SIDE_W, side.height()))).id_salt("side"));
                c.set_clip_rect(side);
                if open < 1.0 {
                    c.multiply_opacity(open);
                }
                self.sidebar(&mut c, &page, &mut acts);
            }
            {
                // a new page fades in, rising a few points (not the watch page: its video is a
                // separate window, which can't fade)
                let key = format!("{:?}{}", std::mem::discriminant(&page), page_salt(&page));
                let now = ui.input(|i| i.time);
                if key != self.page_key {
                    self.page_key = key;
                    self.page_since = now;
                }
                let raw = (((now - self.page_since) / 0.18) as f32).clamp(0.0, 1.0);
                // the watch page fades only what's around the video (see watch_page)
                self.page_fade = 1.0 - (1.0 - raw).powi(3);
                let t = if matches!(page, Page::Watch) { 1.0 } else { raw };
                let ease = 1.0 - (1.0 - t).powi(3);
                if raw < 1.0 {
                    ui.ctx().request_repaint();
                }
                let mut c = ui.new_child(egui::UiBuilder::new().max_rect(main.translate(vec2(0.0, 10.0 * (1.0 - ease)))).id_salt(("main", page_salt(&page))));
                c.set_clip_rect(main);
                if t < 1.0 {
                    c.multiply_opacity(ease);
                    ui.ctx().request_repaint();
                }
                match &mut page {
                    Page::Home => self.home(&mut c, &mut acts),
                    Page::Search(s) => self.search_page(&mut c, s, &mut acts),
                    Page::Watch => self.watch_page(&mut c, &mut acts),
                    Page::Channel(ch) => self.channel_page(&mut c, ch, &mut acts),
                    Page::Playlist(p) => self.playlist_page(&mut c, p, &mut acts),
                    Page::History(q) => self.history_page(&mut c, q, &mut acts),
                    Page::WatchLater => self.later_page(&mut c, &mut acts),
                    Page::Subscriptions => self.subs_page(&mut c, &mut acts),
                    Page::Downloads => self.downloads_page(&mut c, &mut acts),
                    Page::Settings => self.settings_page(&mut c, &mut acts),
                    Page::Playlists => self.playlists_page(&mut c, &mut acts),
                }
            }
            // top bar last, so the suggestions drop-down is above the page
            let mut c = ui.new_child(egui::UiBuilder::new().max_rect(top).id_salt("top"));
            self.topbar(&mut c, &page, &mut acts);
            if can_side {
                self.drawer = false;
            }
            self.drawer(ui, Rect::from_min_max(pos2(full.left(), top.bottom()), full.max), &page, &mut acts);
        }
        self.page = page;
        if !matches!(self.page, Page::Watch) {
            self.miniplayer(ui, &mut acts);
        }
        self.toasts(ui, &mut acts);
        self.shortcuts(ui);
        for a in acts {
            self.act(a);
        }
        self.place_video();
    }

    // ------------------------------------------------------------------ frame

    /// The color the page is tinted with: the playing video's, else YouTube red.
    pub fn page_tint(&mut self) -> Color32 {
        let id = self.now.as_ref().filter(|n| self.settings.ambient && n.video.on_youtube()).map(|n| n.video.id.clone());
        id.and_then(|id| self.images.glow(&format!("https://i.ytimg.com/vi/{id}/mqdefault.jpg"))).map(|g| g.tint).unwrap_or(self.pal.accent)
    }

    fn topbar(&mut self, ui: &mut Ui, page: &Page, acts: &mut Vec<Act>) {
        // also the window's title bar: no fill (the backdrop shows through), empty parts drag
        // the window, and the window buttons sit on the right
        let r = ui.max_rect();
        let p = self.pal;
        let cy = r.center().y;
        let mut controls: Vec<Rect> = vec![];
        let mut x = r.left() + 10.0;

        // menu, back, forward
        let mr = Rect::from_center_size(pos2(x + 18.0, cy), vec2(38.0, 38.0));
        controls.push(mr);
        if icon_button(ui, mr, icon::LIST, 17.0, p, "Menu").clicked() {
            // no room beside the video or in a narrow window: over the page instead
            if matches!(page, Page::Watch) || r.width() < 900.0 {
                self.drawer = !self.drawer;
            } else {
                self.sidebar_open = !self.sidebar_open;
            }
        }
        x += 44.0;
        let can_back = !self.back.is_empty() || !matches!(page, Page::Home);
        let can_fwd = !self.forward.is_empty();
        for (ic, enabled, tip, act) in [(icon::BACK, can_back, "Back (Alt+←)", Act::Back), (icon::FORWARD, can_fwd, "Forward (Alt+→)", Act::Forward)] {
            let br = Rect::from_center_size(pos2(x + 17.0, cy), vec2(34.0, 34.0));
            controls.push(br);
            if enabled {
                if icon_button(ui, br, ic, 13.0, p, tip).clicked() {
                    acts.push(act);
                }
            } else {
                ui.painter().text(br.center(), Align2::CENTER_CENTER, ic, icon_font(13.0), p.dim.gamma_multiply(0.35));
            }
            x += 36.0;
        }

        // in a narrow window the search box needs the room: the logo loses its name, and
        // the keep-on-top (then the downloads) button goes (both are in Settings / the sidebar)
        let narrow = r.width() < 820.0;
        let very_narrow = r.width() < 600.0;
        // logo
        let logo = Rect::from_min_size(pos2(x + 10.0, cy - 14.0), vec2(if narrow { 29.0 } else { 112.0 }, 28.0));
        controls.push(logo);
        let lr = ui.interact(logo, Id::new("logo"), Sense::click());
        let badge = Rect::from_min_size(pos2(logo.left(), cy - 10.0), vec2(29.0, 20.0));
        ui.painter().rect_filled(badge, 6.0, p.accent);
        let tri = vec![pos2(badge.left() + 11.0, badge.top() + 5.5), pos2(badge.left() + 11.0, badge.bottom() - 5.5), pos2(badge.left() + 20.0, badge.center().y)];
        ui.painter().add(egui::Shape::convex_polygon(tri, Color32::WHITE, Stroke::NONE));
        if !narrow {
            ui.painter().text(pos2(badge.right() + 5.0, cy), Align2::LEFT_CENTER, "YouTube", bold(19.0), p.text);
        }
        if lr.clicked() {
            acts.push(Act::Go(Page::Home));
        }
        lr.on_hover_text("Home");

        // window buttons (when the app draws the title bar)
        let mut right = r.right();
        let mut max_button = None;
        if crate::frame::custom() {
            let bw = 46.0;
            let close = Rect::from_min_max(pos2(right - bw, r.top()), pos2(right, r.bottom()));
            let max = close.translate(vec2(-bw, 0.0));
            let min = max.translate(vec2(-bw, 0.0));
            right = min.left() - 4.0;
            let glyph = |ui: &Ui, rr: Rect, ic: &str, c: Color32| {
                ui.painter().text(rr.center(), Align2::CENTER_CENTER, ic, icon_font(10.0), c);
            };
            let mresp = ui.interact(min, Id::new("win-min"), Sense::click());
            if mresp.hovered() {
                ui.painter().rect_filled(min, 0.0, p.hover);
            }
            glyph(ui, min, icon::MINIMIZE, p.text);
            if mresp.clicked() {
                crate::frame::minimize();
            }
            // Windows routes the pointer over the maximize button to the frame (for the snap
            // layouts), so its hover and click come from there
            let (hover, clicked) = crate::frame::max_button_state();
            let xresp = ui.interact(max, Id::new("win-max"), Sense::click());
            if hover || xresp.hovered() {
                ui.painter().rect_filled(max, 0.0, p.hover);
            }
            glyph(ui, max, if crate::frame::maximized() { icon::RESTORE } else { icon::MAXIMIZE }, p.text);
            if clicked || xresp.clicked() {
                crate::frame::toggle_maximize();
            }
            max_button = Some(max);
            let cresp = ui.interact(close, Id::new("win-close"), Sense::click());
            if cresp.hovered() {
                ui.painter().rect_filled(close, 0.0, theme::hex(0xc42b1c));
            }
            glyph(ui, close, icon::CLOSE, if cresp.hovered() { Color32::WHITE } else { p.text });
            if cresp.clicked() {
                crate::frame::close();
            }
            controls.extend([min, close]);
        }

        // you (signed in), settings, downloads, keep on top
        let mut rx = right - 26.0;
        if let Some(me) = self.me.clone() {
            let ar = Rect::from_center_size(pos2(rx, cy), vec2(32.0, 32.0));
            controls.push(ar.expand(4.0));
            let resp = ui.interact(ar, Id::new("me-btn"), Sense::click());
            if resp.hovered() {
                ui.painter().circle_stroke(ar.center(), 18.0, Stroke::new(2.0, p.line));
            }
            self.avatar(ui, ar, &me.avatar, &me.name);
            let resp = resp.tip(&me.name);
            egui::Popup::menu(&resp).show(|ui| {
                ui.set_min_width(240.0);
                ui.horizontal(|ui| {
                    let (ar, _) = ui.allocate_exact_size(vec2(40.0, 40.0), Sense::hover());
                    self.avatar(ui, ar, &me.avatar, &me.name);
                    ui.vertical(|ui| {
                        bidi::label(ui, egui::RichText::new(&me.name).font(bold(15.0)).color(p.text));
                        bidi::label(ui, egui::RichText::new(&me.handle).color(p.dim));
                    });
                });
                ui.separator();
                if !me.handle.is_empty() && ui.button(format!("{}   Your channel", icon::SUBS)).clicked() {
                    acts.push(Act::ChannelUrl(format!("https://www.youtube.com/{}", me.handle)));
                }
                if ui.button(format!("{}   Liked videos", icon::LIKE)).clicked() {
                    acts.push(Act::Playlist("LL".into()));
                }
                if ui.button(format!("{}   Watch later", icon::CLOCK)).clicked() {
                    acts.push(Act::Playlist("WL".into()));
                }
                if ui.button(format!("{}   Settings", icon::SETTINGS)).clicked() {
                    acts.push(Act::Go(Page::Settings));
                }
                if self.identities.len() > 1 {
                    ui.separator();
                    ui.label(egui::RichText::new("Switch channel").color(p.dim));
                    channel_choices(ui, &self.identities, acts);
                }
                ui.separator();
                if ui.button("Sign out").clicked() {
                    acts.push(Act::SignOut);
                }
            });
            rx -= 44.0;
            // notifications
            let nr = Rect::from_center_size(pos2(rx, cy), vec2(38.0, 38.0));
            controls.push(nr);
            let nresp = icon_button(ui, nr, icon::BELL, 17.0, p, "Notifications");
            if self.unseen > 0 {
                let label = if self.unseen > 9 { "9+".to_string() } else { self.unseen.to_string() };
                let b = Rect::from_center_size(pos2(nr.right() - 9.0, nr.top() + 9.0), vec2(if self.unseen > 9 { 22.0 } else { 16.0 }, 16.0));
                ui.painter().rect_filled(b, 8.0, theme::hex(0xcc0000));
                ui.painter().text(b.center(), Align2::CENTER_CENTER, label, bold(10.5), Color32::WHITE);
            }
            if nresp.clicked() {
                acts.push(Act::Notifications);
            }
            self.notifications_popup(&nresp, acts);
            rx -= 42.0;
        }
        let sr = Rect::from_center_size(pos2(rx, cy), vec2(38.0, 38.0));
        controls.push(sr);
        if icon_button(ui, sr, icon::SETTINGS, 17.0, p, "Settings (Ctrl+,)").clicked() {
            acts.push(Act::Go(Page::Settings));
        }
        let mut icons_left = sr.left();
        if !very_narrow {
            rx -= 42.0;
            let active = self.downloads.iter().filter(|d| d.done.is_none() && d.error.is_none()).count();
            let dr = Rect::from_center_size(pos2(rx, cy), vec2(38.0, 38.0));
            controls.push(dr);
            if icon_button(ui, dr, icon::DOWNLOAD, 17.0, p, "Downloads").clicked() {
                acts.push(Act::Go(Page::Downloads));
            }
            if active > 0 {
                let b = Rect::from_center_size(pos2(dr.right() - 8.0, dr.top() + 9.0), vec2(16.0, 16.0));
                ui.painter().circle_filled(b.center(), 8.0, p.accent);
                ui.painter().text(b.center(), Align2::CENTER_CENTER, active.to_string(), bold(10.5), Color32::WHITE);
            }
            icons_left = dr.left();
        }
        if !narrow {
            rx -= 42.0;
            let pin = if self.on_top { icon::UNPIN } else { icon::PIN };
            let pr = Rect::from_center_size(pos2(rx, cy), vec2(38.0, 38.0));
            controls.push(pr);
            if self.on_top {
                ui.painter().rect_filled(pr.shrink(2.0), 17.0, p.surface);
            }
            if icon_button(ui, pr, pin, 15.0, p, if self.on_top { "Stop keeping on top" } else { "Keep window on top" }).clicked() {
                let on = !self.on_top;
                self.set_on_top(on);
                self.settings.always_on_top = on;
                self.settings_dirty = true;
            }
            icons_left = pr.left();
        }

        // search, as on YouTube: the field, then the search button joined to it; while you
        // type, a magnifier shows inside the field too. Centered in the space between.
        let left_lim = logo.right() + 24.0;
        let right_lim = icons_left - 14.0;
        let w = (right_lim - left_lim).min(640.0).max(160.0);
        let sx = (r.center().x - w / 2.0).min(right_lim - w).max(left_lim);
        let whole = Rect::from_min_size(pos2(sx, cy - 20.0), vec2(w, 40.0));
        let bw = if w < 260.0 { 48.0 } else { 64.0 };
        let sbox = Rect::from_min_max(whole.min, pos2(whole.right() - bw, whole.bottom()));
        let btn = Rect::from_min_max(pos2(sbox.right(), whole.top()), whole.max);
        controls.push(whole);
        let focused = self.search_focus_active();
        let sresp = ui.interact(sbox, Id::new("search-area"), Sense::click());
        ui.painter().rect(sbox, CornerRadius { nw: 20, sw: 20, ne: 0, se: 0 }, p.field, Stroke::new(1.0, if focused { p.link } else { p.line }), StrokeKind::Inside);
        let ir = ui.interact(btn, Id::new("search-btn"), Sense::click());
        let bh = hover_fade(ui, ir.id, ir.hovered());
        let bfill = lerp_color(p.surface2, p.surface, bh);
        ui.painter().rect(btn, CornerRadius { nw: 0, sw: 0, ne: 20, se: 20 }, bfill, Stroke::new(1.0, p.line), StrokeKind::Inside);
        ui.painter().text(btn.center(), Align2::CENTER_CENTER, icon::SEARCH, icon_font(16.0), p.text);
        let ir = ir.on_hover_text("Search");
        if focused {
            ui.painter().text(pos2(sbox.left() + 22.0, cy), Align2::CENTER_CENTER, icon::SEARCH, icon_font(14.0), p.text);
        }
        let has_text = !self.search_text.is_empty();
        let field = Rect::from_min_max(pos2(sbox.left() + if focused { 42.0 } else { 16.0 }, sbox.top()), pos2(sbox.right() - if has_text { 38.0 } else { 12.0 }, sbox.bottom()));
        if sresp.clicked() {
            self.search_focus = true;
        }
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(field.shrink2(vec2(2.0, 5.0))));
        child.style_mut().visuals.extreme_bg_color = Color32::TRANSPARENT;
        child.style_mut().visuals.widgets.inactive.bg_stroke = Stroke::NONE;
        child.style_mut().visuals.widgets.hovered.bg_stroke = Stroke::NONE;
        child.style_mut().visuals.selection.stroke = Stroke::NONE;
        // suggestions (or recent searches): ↑ / ↓ pick one, Enter searches it
        let recent = self.search_text.trim().is_empty();
        let list: Vec<String> = match (focused, recent) {
            (false, _) => vec![],
            (_, true) => self.lib.searches.iter().take(10).cloned().collect(),
            _ => self.suggestions.clone(),
        };
        if list.is_empty() {
            self.sugg_sel = None;
        } else {
            let n = list.len();
            let (up, down) = ui.input_mut(|i| (i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp), i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown)));
            if down {
                self.sugg_sel = Some(self.sugg_sel.map_or(0, |s| (s + 1) % n));
            } else if up {
                self.sugg_sel = Some(self.sugg_sel.map_or(n - 1, |s| (s + n - 1) % n));
            }
        }
        let before = self.search_text.clone();
        let te = bidi::text_edit(&mut child, &mut self.search_text, font(15.5), false, "search", |t| {
            t.id(Id::new("search-box")).hint_text("Search or paste a YouTube link").frame(egui::Frame::NONE).desired_width(f32::INFINITY).vertical_align(egui::Align::Center)
        });
        if self.search_text != before {
            self.sugg_at = std::time::Instant::now();
            self.sugg_sel = None;
        }
        if self.search_focus {
            // like a browser's address bar: focusing selects what's there, so typing replaces it
            te.request_focus();
            self.search_focus = false;
            let id = Id::new("search-box");
            if let Some(mut st) = egui::TextEdit::load_state(ui.ctx(), id) {
                let n = self.search_text.chars().count();
                st.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(n))));
                st.store(ui.ctx(), id);
            }
        }
        if has_text {
            let cr = Rect::from_center_size(pos2(sbox.right() - 20.0, cy), vec2(30.0, 30.0));
            if icon_button(ui, cr, icon::CLOSE, 11.0, p, "Clear").clicked() {
                self.search_text.clear();
                self.search_focus = true;
            }
        }
        let enter = te.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if let Some(s) = self.sugg_sel.take_if(|_| enter).and_then(|i| list.get(i).cloned()) {
            self.search_text = s.clone();
            acts.push(Act::Search(s));
        } else if (enter || ir.clicked()) && !self.search_text.trim().is_empty() {
            acts.push(Act::Search(self.search_text.clone()));
            ui.memory_mut(|m| m.surrender_focus(Id::new("search-box")));
        }
        if focused {
            if !list.is_empty() {
                let lw = sbox.width();
                egui::Area::new(Id::new("suggest")).order(egui::Order::Foreground).fixed_pos(pos2(sbox.left(), sbox.bottom() + 6.0)).show(ui.ctx(), |ui| {
                    egui::Frame::popup(ui.style()).corner_radius(14).inner_margin(egui::Margin::symmetric(0, 8)).show(ui, |ui| {
                        ui.set_width(lw);
                        for (i, s) in list.into_iter().enumerate() {
                            let (rr, resp) = ui.allocate_exact_size(vec2(lw, 36.0), Sense::click());
                            let hover = ui.rect_contains_pointer(rr);
                            if hover || self.sugg_sel == Some(i) {
                                ui.painter().rect_filled(rr, 0.0, if self.sugg_sel == Some(i) { p.line } else { p.hover });
                            }
                            ui.painter().text(pos2(rr.left() + 20.0, rr.center().y), Align2::CENTER_CENTER, if recent { icon::HISTORY } else { icon::SEARCH }, icon_font(14.0), p.dim);
                            let g = bidi::galley(ui.painter(), &s, bold(15.0), p.text, rr.width() - 60.0 - if recent { 34.0 } else { 0.0 }, 1);
                            ui.painter().galley(pos2(bidi::draw_x(&g, rr.left() + 44.0, rr.right() - 44.0), rr.center().y - g.size().y / 2.0), g, p.text);
                            if recent && hover {
                                let xr = Rect::from_center_size(pos2(rr.right() - 24.0, rr.center().y), vec2(28.0, 28.0));
                                let x = ui.interact(xr, Id::new(("forget-search", &s)), Sense::click());
                                ui.painter().text(xr.center(), Align2::CENTER_CENTER, icon::CLOSE, icon_font(11.0), if x.hovered() { p.text } else { p.dim });
                                if x.is_pointer_button_down_on() || x.clicked() {
                                    self.lib.searches.retain(|q| *q != s);
                                    self.lib_dirty = true;
                                    self.sugg_sel = None;
                                    self.search_focus = true; // (the press took it)
                                    continue;
                                }
                                x.on_hover_text("Remove from your searches");
                            }
                            // a press (not click): the text box loses focus on mouse down
                            if resp.is_pointer_button_down_on() || resp.clicked() {
                                self.search_text = s.clone();
                                acts.push(Act::Search(s.clone()));
                                ui.memory_mut(|m| m.surrender_focus(Id::new("search-box")));
                            }
                        }
                    });
                });
            }
        }
        crate::frame::set_caption(ui.ctx(), r, &controls, max_button);
    }

    /// Your notifications: a click opens what it's about.
    fn notifications_popup(&mut self, resp: &egui::Response, acts: &mut Vec<Act>) {
        let p = self.pal;
        let list = self.notifications.clone();
        egui::Popup::menu(resp).show(|ui| {
            ui.set_width(420.0);
            ui.label(egui::RichText::new("Notifications").font(bold(16.0)).color(p.text));
            ui.separator();
            match &list {
                None => {
                    ui.add_space(20.0);
                    ui.vertical_centered(|ui| ui.spinner());
                    ui.add_space(20.0);
                }
                Some(Err(e)) => {
                    ui.label(egui::RichText::new(format!("Couldn't load your notifications: {e}")).color(p.dim));
                }
                Some(Ok((items, _))) if !items.is_empty() => {
                    panel_list(ui).show(ui, |ui| {
                        for n in items {
                            let w = ui.available_width();
                            let thumb_w = if n.thumb.is_empty() { 0.0 } else { 86.0 };
                            let tw = w - 52.0 - thumb_w - 12.0;
                            let g = bidi::galley(ui.painter(), &n.text, if n.read { font(13.5) } else { bold(13.5) }, p.text, tw, 3);
                            let h = (g.size().y + 22.0).max(56.0);
                            let (r, row) = ui.allocate_exact_size(vec2(w, h), Sense::click());
                            if row.hovered() {
                                ui.painter().rect_filled(r, 8.0, p.hover);
                            }
                            if !n.read {
                                ui.painter().circle_filled(pos2(r.left() + 5.0, r.center().y), 3.0, p.accent);
                            }
                            let ar = Rect::from_center_size(pos2(r.left() + 28.0, r.top() + 24.0), vec2(36.0, 36.0));
                            self.avatar(ui, ar, &n.avatar, "");
                            let tx = r.left() + 52.0;
                            let gh = g.size().y;
                            ui.painter().galley(pos2(bidi::draw_x(&g, tx, tx + tw), r.top() + 6.0), g, p.text);
                            ui.painter().text(pos2(tx, r.top() + 8.0 + gh), Align2::LEFT_TOP, &n.when, font(12.0), p.dim);
                            if thumb_w > 0.0 {
                                let th = Rect::from_min_size(pos2(r.right() - thumb_w - 4.0, r.top() + 6.0), vec2(thumb_w, thumb_w * 9.0 / 16.0));
                                match self.images.get(&n.thumb, 320) {
                                    Some(t) => egui::Image::new(&t).corner_radius(6).paint_at(ui, th),
                                    None => {
                                        ui.painter().rect_filled(th, 6.0, p.surface);
                                    }
                                }
                            }
                            if row.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && !n.url.is_empty() {
                                let url = format!("https://www.youtube.com{}", n.url);
                                acts.push(if crate::yt::parse_link(&url).is_some() { Act::Search(url) } else { Act::Browser(url) });
                                ui.close();
                            }
                        }
                    });
                }
                Some(Ok((_, empty))) => {
                    ui.add_space(16.0);
                    ui.vertical_centered(|ui| {
                        ui.label(egui::RichText::new(icon::BELL).font(icon_font(34.0)).color(p.dim));
                        ui.add_space(8.0);
                        ui.label(egui::RichText::new(if empty.is_empty() { "No notifications" } else { empty.as_str() }).color(p.dim));
                    });
                    ui.add_space(16.0);
                }
            }
        });
    }

    fn sidebar(&mut self, ui: &mut Ui, page: &Page, acts: &mut Vec<Act>) {
        let p = self.pal;
        let r = ui.max_rect();
        // signed in, Subscriptions is the feed of new videos (as on youtube.com); the channel
        // list is a "Manage" button there
        let subs_feed = self.signed_in && matches!(page, Page::Home) && self.home_tab == 1;
        let signed_in = self.signed_in;
        // the rows, in the user's order (dragged into place; see `NAV`); Liked videos and
        // Playlists are YouTube's, so only signed in
        let order = crate::store::nav_order(&self.settings.nav_order);
        let entries: Vec<(&'static str, &str, &str, Act, bool)> = order
            .iter()
            .filter_map(|k| {
                let (ic, label, act, on) = match *k {
                    "home" => (icon::HOME, "Home", Act::Go(Page::Home), matches!(page, Page::Home) && !subs_feed),
                    // signed in, Subscriptions is the Home page's second tab
                    "subs" => (icon::SUBS, "Subscriptions", Act::Go(if signed_in { Page::Home } else { Page::Subscriptions }), matches!(page, Page::Subscriptions) || subs_feed),
                    "history" => (icon::HISTORY, "History", Act::Go(Page::History(String::new())), matches!(page, Page::History(_))),
                    // signed in, Watch later is your YouTube playlist
                    "later" => (icon::CLOCK, "Watch later", if signed_in { Act::Playlist("WL".into()) } else { Act::Go(Page::WatchLater) }, matches!(page, Page::WatchLater) || matches!(page, Page::Playlist(pl) if pl.id == "WL")),
                    "liked" if signed_in => (icon::LIKE, "Liked videos", Act::Playlist("LL".into()), matches!(page, Page::Playlist(pl) if pl.id == "LL")),
                    "playlists" if signed_in => (icon::LIST, "Playlists", Act::Go(Page::Playlists), matches!(page, Page::Playlists)),
                    "downloads" => (icon::DOWNLOAD, "Downloads", Act::Go(Page::Downloads), matches!(page, Page::Downloads)),
                    "settings" => (icon::SETTINGS, "Settings", Act::Go(Page::Settings), matches!(page, Page::Settings)),
                    _ => return None,
                };
                Some((*k, ic, label, act, on))
            })
            .collect();
        let mut tab = None;
        let drag_id = Id::new("nav-drag");
        // (the row being dragged, where on it it was picked up)
        let dragging: Option<(String, f32)> = ui.data(|d| d.get_temp(drag_id));
        let mut moved: Option<(String, String)> = None;
        egui::ScrollArea::vertical().id_salt("side-scroll").auto_shrink([false, false]).show(ui, |ui| {
            ui.add_space(6.0);
            let mut slots = vec![];
            for (key, ic, label, act, on) in entries {
                let (rr, resp) = ui.allocate_exact_size(vec2(r.width(), 40.0), Sense::click_and_drag());
                let held = dragging.as_ref().is_some_and(|(k, _)| k == key);
                // rows glide to their new places as the order changes
                let y = ui.ctx().animate_value_with_time(Id::new(("nav-y", key)), rr.top(), 0.12);
                let mut row = Rect::from_min_size(pos2(rr.left(), y), rr.size()).shrink2(vec2(12.0, 0.0));
                if let (true, Some((_, grab)), Some(ptr)) = (held, &dragging, ui.ctx().pointer_interact_pos()) {
                    row = Rect::from_min_size(pos2(row.left(), ptr.y - grab), row.size());
                }
                slots.push((key, rr, row, held, ic, label, on));
                if resp.drag_started() {
                    let grab = resp.interact_pointer_pos().map_or(20.0, |p| p.y - rr.top());
                    ui.data_mut(|d| d.insert_temp(drag_id, (key.to_string(), grab)));
                }
                if resp.dragged() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                }
                if resp.clicked() {
                    if signed_in && matches!(key, "home" | "subs") {
                        tab = Some(usize::from(key == "subs"));
                    }
                    acts.push(act);
                }
            }
            // the held row swaps places with the one it's dragged over
            if let (Some((k, _)), Some(ptr)) = (&dragging, ui.ctx().pointer_interact_pos()) {
                if let Some(over) = slots.iter().find(|s| s.0 != k && s.1.contains(pos2(s.1.center().x, ptr.y))) {
                    moved = Some((k.clone(), over.0.to_string()));
                }
            }
            let painter = ui.painter().clone();
            // the held row last, over the others, with a shadow
            slots.sort_by_key(|s| s.3);
            for (_, rr, row, held, ic, label, on) in slots {
                if held {
                    painter.add(egui::epaint::RectShape::filled(row, 10.0, p.surface));
                    painter.add(egui::Shape::rect_stroke(row, 10.0, Stroke::new(1.0, p.line), egui::StrokeKind::Inside));
                } else if on || ui.rect_contains_pointer(rr) && dragging.is_none() {
                    painter.rect_filled(row, 10.0, if on { p.surface } else { p.hover });
                }
                painter.text(pos2(row.left() + 14.0, row.center().y), Align2::LEFT_CENTER, ic, icon_font(17.0), p.text);
                painter.text(pos2(row.left() + 50.0, row.center().y), Align2::LEFT_CENTER, label, if on { bold(14.0) } else { font(14.0) }, p.text);
            }
            ui.add_space(8.0);
            ui.painter().hline(r.left() + 12.0..=r.right() - 12.0, ui.cursor().top(), Stroke::new(1.0, p.line));
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.add_space(24.0);
                ui.label(egui::RichText::new("Subscriptions").font(bold(15.0)).color(p.text));
            });
            ui.add_space(4.0);
            let subs = self.lib.subs.clone();
            if subs.is_empty() {
                ui.horizontal(|ui| {
                    ui.add_space(24.0);
                    ui.label(egui::RichText::new("None yet").color(p.dim));
                });
            }
            let feed_recent: std::collections::HashSet<&str> = {
                let day = chrono::Utc::now().timestamp() - 86400;
                self.feed.videos.iter().filter(|v| v.ts > day && !self.lib.watched(&v.id)).map(|v| v.channel_id.as_str()).collect()
            };
            let recent: Vec<bool> = subs.iter().map(|s| feed_recent.contains(s.id.as_str())).collect();
            for (s, new) in subs.iter().zip(recent) {
                let (rr, resp) = ui.allocate_exact_size(vec2(r.width(), 38.0), Sense::click());
                let row = rr.shrink2(vec2(12.0, 0.0));
                if resp.hovered() {
                    ui.painter().rect_filled(row, 10.0, p.hover);
                }
                self.avatar(ui, Rect::from_center_size(pos2(row.left() + 24.0, row.center().y), vec2(24.0, 24.0)), &s.avatar, &s.name);
                line_at(ui, pos2(row.left() + 50.0, row.center().y - 10.0), &s.name, font(14.0), p.text, row.width() - 80.0);
                if new {
                    ui.painter().circle_filled(pos2(row.right() - 12.0, row.center().y), 3.5, p.link);
                }
                if resp.clicked() {
                    acts.push(Act::Channel(s.id.clone()));
                }
            }
            ui.add_space(20.0);
        });
        if dragging.is_some() {
            ui.ctx().request_repaint();
            if !ui.input(|i| i.pointer.any_down()) {
                ui.data_mut(|d| d.remove::<(String, f32)>(drag_id));
                self.settings_dirty = true;
            }
        }
        if let Some((from, to)) = moved {
            let mut o: Vec<String> = order.iter().map(|k| k.to_string()).collect();
            if let (Some(i), Some(j)) = (o.iter().position(|k| *k == from), o.iter().position(|k| *k == to)) {
                let k = o.remove(i);
                o.insert(j, k);
            }
            self.settings.nav_order = o;
        }
        if let Some(t) = tab {
            // Home again while on Home: back to "All", as on YouTube
            let f = &mut self.feeds[FEED_RECS];
            if t == 0 && self.home_tab == 0 && matches!(page, Page::Home) && f.chip != 0 {
                f.chip = 0;
                f.page.items.clear();
                f.page.cont = None;
            }
            self.home_tab = t;
        }
    }

    /// The sidebar, slid in over the page.
    fn drawer(&mut self, ui: &mut Ui, r: Rect, page: &Page, acts: &mut Vec<Act>) {
        let open = ui.ctx().animate_bool_with_time_and_easing(Id::new("drawer-open"), self.drawer, 0.18, egui::emath::easing::cubic_out);
        if open <= 0.0 {
            return;
        }
        let p = self.pal;
        let before = acts.len();
        let size = vec2(SIDE_W + 8.0, r.height());
        let at = pos2(r.left() - size.x * (1.0 - open), r.top());
        egui::Area::new(Id::new("drawer")).order(egui::Order::Foreground).constrain(false).fixed_pos(at).show(ui.ctx(), |ui| {
            let (all, _) = ui.allocate_exact_size(size, Sense::click());
            ui.painter().rect_filled(all, 0.0, p.bg);
            ui.painter().vline(all.right() - 0.5, all.y_range(), Stroke::new(1.0, p.line));
            let mut c = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_size(all.min, vec2(SIDE_W, all.height()))).id_salt("drawer-side"));
            self.sidebar(&mut c, page, acts);
        });
        // picking something or clicking beside it closes it (the menu button does that itself)
        let outside = ui.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|pos| r.contains(pos) && pos.x > at.x + size.x));
        if acts.len() > before || outside {
            self.drawer = false;
        }
    }

    /// The keyboard shortcuts, over everything (`?`).
    fn shortcuts(&mut self, ui: &mut Ui) {
        if !self.show_keys {
            return;
        }
        let p = self.pal;
        let screen = ui.ctx().content_rect();
        let two = screen.width() >= 900.0;
        let area = egui::Area::new(Id::new("shortcuts")).order(egui::Order::Foreground).anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0)).show(ui.ctx(), |ui| {
            egui::Frame::new().fill(p.bg).stroke(Stroke::new(1.0, p.line)).corner_radius(14).inner_margin(20).show(ui, |ui| {
                let w = if two { 760.0 } else { (screen.width() - 80.0).min(400.0) };
                ui.set_width(w);
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Keyboard shortcuts").font(bold(20.0)).color(p.text));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let (r, _) = ui.allocate_exact_size(vec2(34.0, 34.0), Sense::hover());
                        if icon_button(ui, r, icon::CLOSE, 13.0, p, "Close (Esc)").clicked() {
                            self.show_keys = false;
                        }
                    });
                });
                ui.add_space(8.0);
                // (as tall as it needs to be: an area measures its content before it has room)
                let room = (screen.height() - 180.0).max(120.0);
                egui::ScrollArea::vertical().id_salt("shortcuts-scroll").max_height(room).min_scrolled_height(room).show(ui, |ui| {
                    let list = |ui: &mut Ui, keys: &[(&str, &str)]| {
                        ui.spacing_mut().item_spacing.y = 5.0;
                        for (k, d) in keys {
                            shortcut_row(ui, p, k, d, 150.0);
                        }
                    };
                    if two {
                        ui.horizontal_top(|ui| {
                            let (a, b) = SHORTCUTS.split_at(SHORTCUTS.len().div_ceil(2));
                            for half in [a, b] {
                                ui.vertical(|ui| {
                                    ui.set_width(w / 2.0 - 8.0);
                                    list(ui, half);
                                });
                            }
                        });
                    } else {
                        list(ui, SHORTCUTS);
                    }
                });
            });
        });
        let r = area.response.rect;
        if ui.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|pos| !r.contains(pos))) {
            self.show_keys = false;
        }
    }

    /// Page Up / Page Down, Home / End and the arrows scroll the page (call inside its scroll
    /// area). While a video is open the arrows and Home are the player's.
    pub fn scroll_keys(&self, ui: &Ui) {
        let ctx = ui.ctx();
        if ctx.egui_wants_keyboard_input() || egui::Popup::is_any_open(ctx) || self.show_keys {
            return;
        }
        let page = ui.clip_rect().height() * 0.9;
        let dy: f32 = ui.input_mut(|i| {
            [(egui::Key::PageDown, -page), (egui::Key::PageUp, page), (egui::Key::End, -1e7), (egui::Key::Home, 1e7), (egui::Key::ArrowDown, -90.0), (egui::Key::ArrowUp, 90.0)]
                .into_iter()
                .filter(|(k, _)| i.consume_key(egui::Modifiers::NONE, *k))
                .map(|(_, d)| d)
                .sum()
        });
        if dy != 0.0 {
            ui.scroll_with_delta(vec2(0.0, dy));
        }
    }

    /// "Watch later" on a thumbnail under the mouse.
    fn later_button(&mut self, ui: &mut Ui, th: Rect, v: &Video, acts: &mut Vec<Act>) {
        if !v.on_youtube() || !ui.rect_contains_pointer(th) {
            return;
        }
        let saved = self.lib.watch_later.iter().any(|w| w.id == v.id);
        let r = Rect::from_min_size(pos2(th.right() - 38.0, th.top() + 6.0), vec2(32.0, 32.0));
        let resp = ui.interact(r, Id::new(("later", &v.id, th.min.x as i32, th.min.y as i32)), Sense::click());
        ui.painter().rect_filled(r, 8.0, Color32::from_black_alpha(if resp.hovered() { 235 } else { 175 }));
        ui.painter().text(r.center(), Align2::CENTER_CENTER, if saved { icon::CHECK } else { icon::CLOCK }, icon_font(15.0), Color32::WHITE);
        if resp.on_hover_text(if saved { "Remove from Watch later" } else { "Save to Watch later" }).clicked() {
            acts.push(Act::ToggleWatchLater(v.clone()));
        }
    }

    fn toasts(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let Some((msg, at)) = &self.toast else { return };
        let age = at.elapsed().as_secs_f32();
        let (secs, undo) = (self.toast_secs(), self.undo.is_some());
        if age > secs {
            self.toast = None;
            self.undo = None;
            return;
        }
        // rises in, fades out at the end
        let msg = msg.clone();
        let screen = ui.ctx().content_rect();
        let p = self.pal;
        let rise = appear(ui, Id::new("toast").with(&msg), 0.22);
        let out = ((secs - age) / 0.3).clamp(0.0, 1.0);
        ui.ctx().request_repaint_after(std::time::Duration::from_secs_f32((secs - 0.3 - age).max(0.0)));
        egui::Area::new(Id::new("toast")).order(egui::Order::Tooltip).anchor(Align2::LEFT_BOTTOM, vec2(20.0, -20.0 + 16.0 * (1.0 - rise))).interactable(undo).show(ui.ctx(), |ui| {
            ui.multiply_opacity(rise * out);
            egui::Frame::new().fill(if p.dark { theme::hex(0xf1f1f1) } else { theme::hex(0x0f0f0f) }).corner_radius(8).inner_margin(egui::Margin::symmetric(16, 12)).show(ui, |ui| {
                ui.set_max_width((screen.width() - 40.0).min(520.0));
                let fg = if p.dark { theme::hex(0x0f0f0f) } else { theme::hex(0xf1f1f1) };
                let text = egui::RichText::new(msg).color(fg).font(font(14.0));
                ui.style_mut().interaction.selectable_labels = false;
                if !undo {
                    bidi::label(ui, text);
                    return;
                }
                ui.horizontal(|ui| {
                    bidi::label(ui, text);
                    ui.add_space(14.0);
                    let link = if p.dark { theme::hex(0x065fd4) } else { theme::hex(0x3ea6ff) };
                    if ui.add(egui::Button::new(egui::RichText::new("Undo").font(bold(14.0)).color(link)).frame(false)).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        acts.push(Act::Undo);
                    }
                });
            });
        });
    }

    // ------------------------------------------------------------------ pieces

    pub fn avatar(&mut self, ui: &Ui, r: Rect, url: &str, name: &str) {
        let tex = self.images.get(url, 176);
        if let Some(t) = tex {
            let fade = self.images.fade(url);
            egui::Image::new(&t).corner_radius(CornerRadius::same((r.width() / 2.0) as u8)).tint(Color32::from_white_alpha((fade * 255.0) as u8)).paint_at(ui, r);
        } else {
            ui.painter().circle_filled(r.center(), r.width() / 2.0, theme::avatar_color(name));
            let initial: String = name.trim_start_matches('@').chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
            ui.painter().text(r.center(), Align2::CENTER_CENTER, initial, bold(r.width() * 0.45), Color32::WHITE);
        }
    }

    /// Thumbnail with the duration badge and the watched-progress bar.
    pub fn thumb(&mut self, ui: &Ui, r: Rect, v: &Video, radius: u8) {
        let p = self.pal;
        // the first choice that hasn't failed (the next is only fetched if this one fails)
        let mut url = String::new();
        let mut tex = None;
        let choices = self.thumb_choices(v);
        let mut all_failed = !choices.is_empty();
        for (i, u) in choices.iter().enumerate() {
            if !self.images.failed(u) {
                all_failed = false;
                tex = self.images.get(u, 480);
                url = u.clone();
                // while it loads, one already here stands in (DeArrow's answer can come after
                // YouTube's thumbnail was shown: no blank box in between)
                if tex.is_none() {
                    if let Some((t, w)) = choices[i + 1..].iter().find_map(|w| self.images.peek(w).map(|t| (t, w.clone()))) {
                        tex = Some(t);
                        url = w;
                    }
                }
                break;
            }
        }
        match tex {
            Some(t) => {
                let fade = self.images.fade(&url);
                if fade < 1.0 {
                    ui.painter().rect_filled(r, radius, p.surface);
                }
                let img = egui::Image::new(&t).corner_radius(radius).tint(Color32::from_white_alpha((fade * 255.0) as u8));
                // crop to 16:9 (DeArrow frames and 4:3 thumbnails)
                let sz = t.size_vec2();
                let ar = sz.x / sz.y.max(1.0);
                let target = r.width() / r.height();
                let uv = if ar > target + 0.01 {
                    let w = target / ar;
                    Rect::from_min_max(pos2((1.0 - w) / 2.0, 0.0), pos2((1.0 + w) / 2.0, 1.0))
                } else if ar < target - 0.01 {
                    let h = ar / target;
                    Rect::from_min_max(pos2(0.0, (1.0 - h) / 2.0), pos2(1.0, (1.0 + h) / 2.0))
                } else {
                    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0))
                };
                img.uv(uv).paint_at(ui, r);
            }
            None => {
                let c = if all_failed { p.surface } else { skeleton(ui, p) };
                ui.painter().rect_filled(r, radius, c);
            }
        }
        let badge = if v.live {
            Some(("LIVE".to_string(), theme::hex(0xcc0000)))
        } else if v.short && v.duration.is_empty() {
            Some(("SHORTS".to_string(), Color32::from_black_alpha(200)))
        } else if !v.duration.is_empty() {
            Some((v.duration.clone(), Color32::from_black_alpha(200)))
        } else {
            None
        };
        if let Some((text, bg)) = badge {
            let g = ui.painter().layout_no_wrap(text, bold(12.0), Color32::WHITE);
            let br = Rect::from_min_size(pos2(r.right() - g.size().x - 14.0, r.bottom() - g.size().y - 10.0), g.size() + vec2(8.0, 2.0));
            ui.painter().rect_filled(br, 4.0, bg);
            ui.painter().galley(br.min + vec2(4.0, 1.0), g, Color32::WHITE);
        }
        let prog = self.lib.progress(&v.id).max(v.progress as f32 / 100.0);
        if prog > 0.01 {
            let bar = Rect::from_min_max(pos2(r.left(), r.bottom() - 4.0), r.max);
            ui.painter().rect_filled(bar, CornerRadius { nw: 0, ne: 0, sw: radius, se: radius }, Color32::from_white_alpha(90));
            let played = Rect::from_min_max(bar.min, pos2(bar.left() + bar.width() * prog, bar.bottom()));
            ui.painter().rect_filled(played, CornerRadius { nw: 0, ne: 0, sw: radius, se: 0 }, p.accent);
        }
    }

    /// Hovered a moment, a thumbnail plays a slideshow of the video (its storyboard's
    /// frames, from start to end), standing in for YouTube's moving preview.
    pub fn hover_preview(&mut self, ui: &Ui, th: Rect, v: &Video, hovered: bool, radius: u8) {
        let key = Id::new(("preview-since", &v.id));
        let now = ui.input(|i| i.time);
        if !hovered {
            ui.data_mut(|d| d.remove::<f64>(key));
            return;
        }
        let since = ui.data_mut(|d| *d.get_temp_mut_or_insert_with(key, || now));
        let dur = v.duration_secs();
        let waited = now - since - 0.8;
        if waited < 0.0 || dur <= 0.0 || v.live {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
            return;
        }
        let Some(sb) = crate::streams::storyboard(&v.id) else {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
            return;
        };
        // a frame every 0.7 s, through the video in 16 steps (then around again)
        let step = (waited / 0.7) as u32 % 16;
        let t = dur * (step as f64 + 0.5) / 16.0;
        let (url, col, row) = sb.frame(t, dur);
        if let Some(tex) = self.images.get(&url, 4096) {
            let sz = tex.size_vec2();
            let (cw, ch) = (sb.w as f32 / sz.x, sb.h as f32 / sz.y);
            let uv = Rect::from_min_size(pos2(col as f32 * cw, row as f32 * ch), vec2(cw, ch));
            egui::Image::new(&tex).uv(uv).corner_radius(radius).paint_at(ui, th);
            // how far along, as YouTube's preview shows it
            let bar = Rect::from_min_max(pos2(th.left(), th.bottom() - 3.0), th.max);
            ui.painter().rect_filled(Rect::from_min_max(bar.min, pos2(bar.left() + bar.width() * (step as f32 + 1.0) / 16.0, bar.bottom())), CornerRadius { sw: radius, ..Default::default() }, self.pal.accent);
        }
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(120));
    }

    fn sub_avatar(&self, channel_id: &str) -> Option<String> {
        self.lib.subs.iter().find(|s| s.id == channel_id).map(|s| s.avatar.clone()).filter(|a| !a.is_empty())
    }

    pub fn meta_line(&self, v: &Video) -> String {
        let published = if v.published.is_empty() { feed::ago(v.ts) } else { friendly_schedule(&v.published).unwrap_or_else(|| v.published.clone()) };
        [v.views.as_str(), published.as_str()].iter().filter(|s| !s.is_empty()).cloned().collect::<Vec<_>>().join(" • ")
    }

    pub fn video_menu(&mut self, ui: &mut Ui, v: &Video, acts: &mut Vec<Act>, in_feed: bool) {
        ui.set_min_width(220.0);
        let later = self.lib.watch_later.iter().any(|w| w.id == v.id);
        if ui.button(format!("{}   Play", icon::PLAY)).clicked() {
            acts.push(Act::Play(v.clone(), None, None));
            ui.close();
        }
        if self.now.as_ref().is_some_and(|n| n.video.id != v.id) {
            if ui.button(format!("{}   Play next", icon::NEXT)).clicked() {
                acts.push(Act::Queue(v.clone(), true));
                ui.close();
            }
            if ui.button(format!("{}   Add to queue", icon::LIST)).clicked() {
                acts.push(Act::Queue(v.clone(), false));
                ui.close();
            }
        }
        if ui.button(format!("{}   {}", icon::CLOCK, if later { "Remove from Watch later" } else { "Save to Watch later" })).clicked() {
            acts.push(Act::ToggleWatchLater(v.clone()));
            ui.close();
        }
        ui.separator();
        if ui.button(format!("{}   Download MP4", icon::DOWNLOAD)).clicked() {
            acts.push(Act::Download(v.clone(), Format::Mp4));
            ui.close();
        }
        if ui.button(format!("{}   Download MP3", icon::AUDIO)).clicked() {
            acts.push(Act::Download(v.clone(), Format::Mp3));
            ui.close();
        }
        ui.separator();
        if !v.channel_id.is_empty() && ui.button(format!("{}   Go to channel", icon::SUBS)).clicked() {
            acts.push(Act::Channel(v.channel_id.clone()));
            ui.close();
        }
        if ui.button(format!("{}   Copy link", icon::SHARE)).clicked() {
            acts.push(Act::Copy(v.url()));
            ui.close();
        }
        if ui.button(format!("{}   Open in browser", icon::EXPAND)).clicked() {
            acts.push(Act::Browser(v.url()));
            ui.close();
        }
        if in_feed {
            ui.separator();
            if !self.lib.watched(&v.id) && ui.button(format!("{}   Mark as watched", icon::CHECK)).clicked() {
                acts.push(Act::MarkWatched(v.id.clone()));
                ui.close();
            }
            if ui.button(format!("{}   Not interested", icon::HIDE)).clicked() {
                acts.push(Act::NotInterested(v.clone(), false));
                ui.close();
            }
            if v.feedback.as_ref().is_some_and(|t| !t.1.is_empty()) && ui.button(format!("{}   Don't recommend channel", icon::CLOSE)).clicked() {
                acts.push(Act::NotInterested(v.clone(), true));
                ui.close();
            }
        }
    }

    /// A grid card: thumbnail on top, avatar + title + channel + views below.
    fn video_card(&mut self, ui: &mut Ui, r: Rect, v: &Video, acts: &mut Vec<Act>, in_feed: bool) {
        let p = self.pal;
        let resp = ui.interact(r, Id::new(("card", &v.id)), Sense::click());
        let th = Rect::from_min_size(r.min, vec2(r.width(), r.width() * 9.0 / 16.0));
        let h = hover_fade(ui, resp.id, resp.hovered());
        if h > 0.0 {
            ui.painter().rect_filled(r.expand(4.0 + 4.0 * h), 14.0, p.hover.gamma_multiply(h));
        }
        if resp.hovered() {
            self.prefetch(&v.id);
        }
        self.thumb(ui, th, v, 12);
        self.hover_preview(ui, th, v, resp.hovered(), 12);
        self.later_button(ui, th, v, acts);
        let avatar = self.sub_avatar(&v.channel_id).or_else(|| (!v.avatar.is_empty()).then(|| v.avatar.clone()));
        let mut tx = r.left();
        let mut avatar_clicked = false;
        if let Some(a) = &avatar {
            let ar = Rect::from_min_size(pos2(r.left(), th.bottom() + 12.0), vec2(36.0, 36.0));
            self.avatar(ui, ar, a, &v.channel);
            // (the picture goes to the channel, as on YouTube)
            avatar_clicked = !v.channel_id.is_empty() && ui.interact(ar, Id::new(("card-av", &v.id)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand).clicked();
            if avatar_clicked {
                acts.push(Act::Channel(v.channel_id.clone()));
            }
            tx += 48.0;
        }
        let title = self.title_of(v).into_owned();
        // room on the right for the "⋮" menu button
        let tw = r.right() - tx - 30.0;
        let more = Rect::from_center_size(pos2(r.right() - 10.0, th.bottom() + 24.0), vec2(30.0, 30.0));
        let menu_id = Id::new(("card", &v.id)).with("more");
        let menu_open = egui::Popup::is_id_open(ui.ctx(), menu_id);
        if resp.hovered() || menu_open || ui.rect_contains_pointer(more) {
            let mresp = icon_button(ui, more, icon::MORE, 15.0, p, "More");
            egui::Popup::menu(&mresp).id(menu_id).show(|ui| self.video_menu(ui, v, acts, in_feed));
        }
        let g = bidi::galley(ui.painter(), &title, bold(15.5), p.text, tw, 2);
        let gh = g.size().y;
        full_title(ui, Rect::from_min_size(pos2(tx, th.bottom() + 12.0), vec2(tw, gh)), &g, &title, resp.id);
        ui.painter().galley(pos2(bidi::draw_x(&g, tx, r.right()), th.bottom() + 12.0), g, p.text);
        let mut y = th.bottom() + 16.0 + gh;
        let cr = Rect::from_min_size(pos2(tx, y), bidi::galley(ui.painter(), &v.channel, font(13.5), p.dim, tw, 1).size());
        let chr = ui.interact(cr, Id::new(("card-ch", &v.id)), Sense::click());
        line_at(ui, cr.min, &v.channel, font(13.5), if chr.hovered() { p.text } else { p.dim }, tw);
        if chr.clicked() && !v.channel_id.is_empty() {
            acts.push(Act::Channel(v.channel_id.clone()));
        }
        y += 19.0;
        ui.painter().text(pos2(tx, y), Align2::LEFT_TOP, self.meta_line(v), font(13.5), p.dim);
        if resp.clicked() && !chr.clicked() && !avatar_clicked {
            acts.push(Act::Play(v.clone(), None, None));
        }
        if resp.hovered() {
            crate::autoscroll::take_click(ui);
        }
        if resp.middle_clicked() {
            acts.push(Act::ToggleWatchLater(v.clone()));
        }
        resp.context_menu(|ui| self.video_menu(ui, v, acts, in_feed));
    }

    /// A list row: thumbnail on the left, details on the right (search results, history,
    /// related videos).
    pub fn video_row(&mut self, ui: &mut Ui, v: &Video, thumb_w: f32, acts: &mut Vec<Act>, extra: Option<&mut dyn FnMut(&mut App, &mut Ui, Rect)>) {
        let p = self.pal;
        let compact = thumb_w < 240.0;
        let th_h = thumb_w * 9.0 / 16.0;
        let w = ui.available_width();
        let (r, resp) = ui.allocate_exact_size(vec2(w, th_h + 2.0), Sense::click());
        let h = hover_fade(ui, resp.id, resp.hovered());
        if h > 0.0 {
            ui.painter().rect_filled(r.expand2(vec2(4.0, 3.0) + vec2(4.0, 4.0) * h), 10.0, p.hover.gamma_multiply(h));
        }
        if resp.hovered() {
            self.prefetch(&v.id);
        }
        let th = Rect::from_min_size(r.min, vec2(thumb_w, th_h));
        // (a long list asks for the pictures near the screen first, not all of them at once)
        if ui.is_rect_visible(th.expand(th_h * 3.0)) {
            self.thumb(ui, th, v, if compact { 8 } else { 12 });
        }
        self.hover_preview(ui, th, v, resp.hovered() && thumb_w >= 160.0, if compact { 8 } else { 12 });
        if thumb_w >= 160.0 {
            self.later_button(ui, th, v, acts);
        }
        let tx = th.right() + if compact { 10.0 } else { 16.0 };
        let tw = (r.right() - tx - if extra.is_some() { 40.0 } else { 6.0 }).max(40.0);
        let title = self.title_of(v).into_owned();
        // (asked for only when in sight)
        let channel = if ui.is_rect_visible(r) { self.channel_of(v) } else { v.channel.clone() };
        let g = bidi::galley(ui.painter(), &title, bold(if compact { 14.0 } else { 17.0 }), p.text, tw, 2);
        let gh = g.size().y;
        full_title(ui, Rect::from_min_size(pos2(tx, r.top()), vec2(tw, gh)), &g, &title, resp.id);
        ui.painter().galley(pos2(bidi::draw_x(&g, tx, tx + tw), r.top()), g, p.text);
        let mut y = r.top() + gh + 4.0;
        let small = font(if compact { 12.5 } else { 13.0 });
        if compact {
            if !channel.is_empty() {
                line_at(ui, pos2(tx, y), &channel, small.clone(), p.dim, tw);
                y += 18.0;
            }
            ui.painter().text(pos2(tx, y), Align2::LEFT_TOP, self.meta_line(v), small, p.dim);
        } else {
            ui.painter().text(pos2(tx, y), Align2::LEFT_TOP, self.meta_line(v), small.clone(), p.dim);
            y += 26.0;
            if !channel.is_empty() {
                let avatar = self.sub_avatar(&v.channel_id).or_else(|| (!v.avatar.is_empty()).then(|| v.avatar.clone()));
                let mut cx = tx;
                if let Some(a) = avatar {
                    self.avatar(ui, Rect::from_min_size(pos2(tx, y - 2.0), vec2(24.0, 24.0)), &a, &channel);
                    cx += 32.0;
                }
                let cr = Rect::from_min_size(pos2(cx, y + 2.0), bidi::galley(ui.painter(), &channel, small.clone(), p.dim, tw, 1).size());
                let chr = ui.interact(cr, Id::new(("row-ch", &v.id, r.top() as i32)), Sense::click());
                line_at(ui, cr.min, &channel, small, if chr.hovered() { p.text } else { p.dim }, tw);
                // (verified channels get YouTube's check)
                if v.verified {
                    ui.painter().text(pos2(cr.right() + 5.0, cr.center().y), Align2::LEFT_CENTER, icon::CHECK, icon_font(11.0), p.dim);
                }
                if chr.clicked() && !v.channel_id.is_empty() {
                    acts.push(Act::Channel(v.channel_id.clone()));
                }
                y += 30.0;
            }
            // a bit of the description (search results), where there's room for it
            if !v.snippet.is_empty() && y + 34.0 <= r.bottom() {
                let g = bidi::galley(ui.painter(), &v.snippet, font(12.5), p.dim, tw.min(720.0), 2);
                let gh = g.size().y;
                ui.painter().galley(pos2(bidi::draw_x(&g, tx, tx + tw.min(720.0)), y), g, p.dim);
                y += gh + 8.0;
            }
            // "New", "4K", "CC"
            if !v.badges.is_empty() && y + 20.0 <= r.bottom() + 2.0 {
                let mut bx = tx;
                for b in &v.badges {
                    let g = ui.painter().layout_no_wrap(b.clone(), font(12.0), p.dim);
                    let br = Rect::from_min_size(pos2(bx, y), g.size() + vec2(8.0, 4.0));
                    ui.painter().rect_filled(br, 4.0, p.surface);
                    ui.painter().galley(br.min + vec2(4.0, 2.0), g, p.dim);
                    bx = br.right() + 6.0;
                }
            }
        }
        if let Some(f) = extra {
            f(self, ui, r);
        }
        if resp.clicked() {
            acts.push(Act::Play(v.clone(), None, None));
        }
        resp.context_menu(|ui| self.video_menu(ui, v, acts, false));
    }

    fn channel_row(&mut self, ui: &mut Ui, c: &ChannelItem, acts: &mut Vec<Act>) {
        let p = self.pal;
        let w = ui.available_width();
        let (r, resp) = ui.allocate_exact_size(vec2(w, 136.0), Sense::click());
        let av = Rect::from_center_size(pos2(r.left() + 180.0, r.center().y), vec2(120.0, 120.0));
        self.avatar(ui, av, &c.avatar, &c.name);
        let tx = r.left() + 380.0;
        line_at(ui, pos2(tx, r.top() + 30.0), &c.name, bold(18.0), p.text, r.right() - tx - 150.0);
        let sub = [bidi::isolate(&c.handle), c.subs.clone()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" • ");
        bidi::text(ui.painter(), pos2(tx, r.top() + 60.0), Align2::LEFT_TOP, sub, font(13.0), p.dim);
        let subbed = self.lib.subscribed(&c.id);
        let at = pos2(r.right() - 10.0 - subscribe_w(subbed), r.center().y - 18.0);
        let (br, sub) = subscribe_button(ui, at, 36.0, subbed, p);
        match sub {
            Some(true) => acts.push(Act::Subscribe(c.clone())),
            Some(false) => acts.push(Act::Unsubscribe(c.id.clone())),
            None if resp.clicked() && !ui.rect_contains_pointer(br) => acts.push(Act::Channel(c.id.clone())),
            None => {}
        }
    }

    fn playlist_row(&mut self, ui: &mut Ui, pl: &PlaylistItem, thumb_w: f32, acts: &mut Vec<Act>) {
        let p = self.pal;
        let th_h = thumb_w * 9.0 / 16.0;
        let w = ui.available_width();
        let (r, resp) = ui.allocate_exact_size(vec2(w, th_h + 2.0), Sense::click());
        if resp.hovered() {
            ui.painter().rect_filled(r.expand2(vec2(4.0, 3.0)), 10.0, p.hover);
        }
        let th = Rect::from_min_size(r.min, vec2(thumb_w, th_h));
        // stacked look
        ui.painter().rect_filled(th.translate(vec2(0.0, -6.0)).shrink2(vec2(12.0, 0.0)), 10.0, p.surface);
        match self.images.get(&pl.thumb, 480) {
            Some(t) => egui::Image::new(&t).corner_radius(12).paint_at(ui, th),
            None => {
                ui.painter().rect_filled(th, 12.0, p.surface);
            }
        }
        let label = if pl.count.is_empty() { "Playlist".to_string() } else { pl.count.clone() };
        let g = ui.painter().layout_no_wrap(format!("{}  {}", icon::LIST, label), font(12.0), Color32::WHITE);
        let br = Rect::from_min_size(pos2(th.right() - g.size().x - 14.0, th.bottom() - g.size().y - 10.0), g.size() + vec2(8.0, 2.0));
        ui.painter().rect_filled(br, 4.0, Color32::from_black_alpha(200));
        ui.painter().galley(br.min + vec2(4.0, 1.0), g, Color32::WHITE);
        let tx = th.right() + 16.0;
        let g = bidi::galley(ui.painter(), &pl.title, bold(17.0), p.text, r.right() - tx, 2);
        let gh = g.size().y;
        ui.painter().galley(pos2(bidi::draw_x(&g, tx, r.right()), r.top()), g, p.text);
        let sub = if pl.mix { "Mix".to_string() } else { pl.channel.clone() };
        bidi::text(ui.painter(), pos2(tx, r.top() + gh + 6.0), Align2::LEFT_TOP, sub, font(13.0), p.dim);
        if resp.clicked() {
            acts.push(Act::Playlist(pl.id.clone()));
        }
    }

    /// A post from a channel's Posts tab, in a card as YouTube shows it: who and when, the
    /// text (long ones open with "Read more"), its pictures, poll or video, then the likes
    /// and comments.
    fn post_card(&mut self, ui: &mut Ui, post: &crate::yt::Post, w: f32, acts: &mut Vec<Act>) {
        let p = self.pal;
        let url = format!("https://www.youtube.com/post/{}", post.id);
        let frame = egui::Frame::new().stroke(Stroke::new(1.0, p.line)).corner_radius(12).inner_margin(egui::Margin { left: 16, right: 16, top: 16, bottom: 10 });
        ui.allocate_ui(vec2(w, 0.0), |ui| {
            frame.show(ui, |ui| {
                ui.set_width(w - 34.0);
                ui.horizontal_top(|ui| {
                    let (ar, aresp) = ui.allocate_exact_size(vec2(40.0, 40.0), Sense::click());
                    self.avatar(ui, ar, &post.avatar, &post.author);
                    if aresp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && !post.author_id.is_empty() {
                        acts.push(Act::Channel(post.author_id.clone()));
                    }
                    ui.add_space(8.0);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 6.0;
                        let tw = ui.available_width();
                        ui.horizontal(|ui| {
                            bidi::label(ui, egui::RichText::new(&post.author).font(bold(13.0)).color(p.text));
                            ui.label(egui::RichText::new(&post.published).font(font(12.5)).color(p.dim));
                        });
                        if !post.text.is_empty() {
                            let key = Id::new(("post-open", &post.id));
                            let open = ui.data(|d| d.get_temp::<bool>(key)).unwrap_or(false);
                            let short = crate::watch::beginning(&post.text);
                            self.rich_text(ui, short.as_deref().filter(|_| !open).unwrap_or(&post.text), acts, usize::MAX);
                            if short.is_some() {
                                let label = egui::RichText::new(if open { "Show less" } else { "Read more" }).font(bold(13.0)).color(p.dim);
                                if ui.add(egui::Label::new(label).selectable(false).sense(Sense::click())).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                    ui.data_mut(|d| d.insert_temp(key, !open));
                                }
                            }
                        }
                        // pictures: one big, or a row you can scroll
                        if !post.images.is_empty() {
                            ui.add_space(4.0);
                            let side = if post.images.len() == 1 { tw.min(560.0) } else { tw.min(560.0) * 0.8 };
                            egui::ScrollArea::horizontal().id_salt(("post-pics", &post.id)).auto_shrink([true, true]).show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    for (i, img) in post.images.iter().enumerate() {
                                        let (r, resp) = ui.allocate_exact_size(vec2(side, side), Sense::click());
                                        match self.images.get(img, 640) {
                                            Some(t) => {
                                                // (fit, not crop: a picture can be any shape)
                                                let sz = t.size_vec2();
                                                let scale = (side / sz.x).min(side / sz.y);
                                                ui.painter().rect_filled(r, 12.0, p.surface);
                                                egui::Image::new(&t).corner_radius(12).paint_at(ui, Rect::from_center_size(r.center(), sz * scale));
                                            }
                                            None => {
                                                ui.painter().rect_filled(r, 12.0, p.surface);
                                            }
                                        }
                                        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Open in your browser").clicked() {
                                            acts.push(Act::Browser(url.clone()));
                                        }
                                        let _ = i;
                                    }
                                });
                            });
                        }
                        if let Some(v) = &post.video {
                            ui.add_space(4.0);
                            ui.allocate_ui(vec2(tw, 0.0), |ui| self.video_row(ui, v, 240.0_f32.min(tw * 0.45), acts, None));
                        }
                        // a poll: its choices (voting needs youtube.com)
                        if !post.poll.is_empty() {
                            ui.add_space(4.0);
                            for c in &post.poll {
                                let (r, resp) = ui.allocate_exact_size(vec2(tw.min(560.0), 40.0), Sense::click());
                                let h = hover_fade(ui, resp.id, resp.hovered());
                                ui.painter().rect(r, 8.0, lerp_color(p.bg, p.hover, h), Stroke::new(1.0, p.line), egui::StrokeKind::Inside);
                                line_at(ui, pos2(r.left() + 14.0, r.center().y - 9.0), c, font(14.0), p.text, r.width() - 28.0);
                                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Vote on YouTube").clicked() {
                                    acts.push(Act::Browser(url.clone()));
                                }
                            }
                            if !post.votes.is_empty() {
                                ui.label(egui::RichText::new(&post.votes).font(font(12.5)).color(p.dim));
                            }
                        }
                        // likes and comments
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            ui.label(egui::RichText::new(icon::LIKE).font(icon_font(15.0)).color(p.text));
                            ui.label(egui::RichText::new(&post.likes).font(font(12.5)).color(p.dim));
                            ui.add_space(14.0);
                            ui.label(egui::RichText::new(icon::DISLIKE).font(icon_font(15.0)).color(p.text));
                            ui.add_space(14.0);
                            let c = ui.add(egui::Button::new(egui::RichText::new(format!("{}  {}", icon::COMMENTS, post.comments)).font(font(12.5)).color(p.text)).fill(Color32::TRANSPARENT).corner_radius(16));
                            if c.on_hover_text("Comments, on YouTube").clicked() {
                                acts.push(Act::Browser(url.clone()));
                            }
                        });
                    });
                });
            });
        });
    }

    /// Playlists in a grid of cards, as YouTube lays them out.
    fn playlist_grid(&mut self, ui: &mut Ui, lists: &[PlaylistItem], acts: &mut Vec<Act>) {
        let gap = 16.0;
        let aw = ui.available_width();
        let cols = ((aw + gap) / (250.0 + gap)).floor().clamp(1.0, 6.0) as usize;
        let cw = (aw - gap * (cols as f32 - 1.0)) / cols as f32;
        let ch_h = cw * 9.0 / 16.0 + 8.0 + 96.0;
        for row in lists.chunks(cols) {
            let (rr, _) = ui.allocate_exact_size(vec2(aw, ch_h), Sense::hover());
            if ui.is_rect_visible(rr) {
                for (i, pl) in row.iter().enumerate() {
                    let cr = Rect::from_min_size(pos2(rr.left() + i as f32 * (cw + gap), rr.top()), vec2(cw, ch_h - 16.0));
                    self.playlist_card(ui, cr, pl, acts);
                }
            }
        }
    }

    /// A playlist as a grid card, like a channel's Playlists tab on YouTube: a stacked
    /// thumbnail with the video count, the title and "View full playlist".
    fn playlist_card(&mut self, ui: &mut Ui, r: Rect, pl: &PlaylistItem, acts: &mut Vec<Act>) {
        let p = self.pal;
        let resp = ui.interact(r, Id::new(("pl-card", &pl.id)), Sense::click());
        let h = hover_fade(ui, resp.id, resp.hovered());
        if h > 0.0 {
            ui.painter().rect_filled(r.expand(4.0 + 4.0 * h), 14.0, p.hover.gamma_multiply(h));
        }
        let th = Rect::from_min_size(r.min + vec2(0.0, 8.0), vec2(r.width(), r.width() * 9.0 / 16.0));
        // two cards peeking out behind, tinted from the thumbnail as YouTube stacks them
        let tint = self.images.glow(&pl.thumb).map(|g| g.tint).unwrap_or(p.line);
        ui.painter().rect_filled(th.translate(vec2(0.0, -8.0)).shrink2(vec2(18.0, 0.0)), 10.0, lerp_color(p.bg, tint, 0.4));
        ui.painter().rect_filled(th.translate(vec2(0.0, -4.0)).shrink2(vec2(9.0, 0.0)), 11.0, lerp_color(p.bg, tint, 0.7));
        match self.images.get(&pl.thumb, 480) {
            Some(t) => egui::Image::new(&t).corner_radius(12).paint_at(ui, th),
            None => {
                ui.painter().rect_filled(th, 12.0, p.surface);
            }
        }
        let label = if pl.mix { "Mix".to_string() } else if pl.count.is_empty() { "Playlist".to_string() } else { pl.count.clone() };
        let g = ui.painter().layout_no_wrap(format!("{}  {}", icon::LIST, label), font(12.0), Color32::WHITE);
        let br = Rect::from_min_size(pos2(th.right() - g.size().x - 14.0, th.bottom() - g.size().y - 10.0), g.size() + vec2(8.0, 2.0));
        ui.painter().rect_filled(br, 4.0, Color32::from_black_alpha(200));
        ui.painter().galley(br.min + vec2(4.0, 1.0), g, Color32::WHITE);
        let tw = r.width();
        let g = bidi::galley(ui.painter(), &pl.title, bold(15.5), p.text, tw, 2);
        let gh = g.size().y;
        full_title(ui, Rect::from_min_size(pos2(r.left(), th.bottom() + 12.0), vec2(tw, gh)), &g, &pl.title, resp.id);
        ui.painter().galley(pos2(bidi::draw_x(&g, r.left(), r.right()), th.bottom() + 12.0), g, p.text);
        let mut y = th.bottom() + 16.0 + gh;
        if !pl.channel.is_empty() && !pl.mix {
            line_at(ui, pos2(r.left(), y), &pl.channel, font(13.5), p.dim, tw);
            y += 19.0;
        }
        ui.painter().text(pos2(r.left(), y), Align2::LEFT_TOP, "View full playlist", font(13.5), if resp.hovered() { p.text } else { p.dim });
        if resp.clicked() {
            acts.push(Act::Playlist(pl.id.clone()));
        }
    }

    /// A responsive grid of video cards, virtualized (only visible rows are drawn). `shorts`
    /// go on a shelf of tall cards after the second row, like YouTube's.
    #[allow(clippy::too_many_arguments)]
    fn video_grid(&mut self, ui: &mut Ui, salt: &str, videos: &[Video], shorts: &[Video], acts: &mut Vec<Act>, in_feed: bool, has_more: bool, loading: bool, header: &mut dyn FnMut(&mut App, &mut Ui, &mut Vec<Act>)) -> bool {
        let pad = 24.0;
        let gap = 16.0;
        let avail = ui.available_width() - pad * 2.0;
        // all Shorts (a channel's Shorts tab): tall cards, as on YouTube
        let tall = !videos.is_empty() && shorts.is_empty() && videos.iter().all(|v| v.short);
        let min_w = if tall { 170.0 } else { 250.0 };
        // (6 across at most, but on very wide windows more, so the cards don't get huge)
        let cols = (((avail + gap) / (min_w + gap)).floor() as usize).clamp(1, if tall { 8 } else { 6 }).max((avail / 420.0) as usize);
        let card_w = (avail - gap * (cols as f32 - 1.0)) / cols as f32;
        let row_h = if tall { card_w * 16.0 / 9.0 + 100.0 } else { card_w * 9.0 / 16.0 + 112.0 };
        let acts_before = acts.len();
        let rows = videos.len().div_ceil(cols);
        // the Shorts shelf
        let n_shorts = (((avail + gap) / (150.0 + gap)).floor() as usize).clamp(2, 8).max((avail / 300.0) as usize).min(shorts.len());
        let short_w = (avail - gap * (n_shorts as f32 - 1.0)) / n_shorts.max(1) as f32;
        let shelf_after = rows.min(2);
        let shelf_h = if n_shorts == 0 { 0.0 } else { 56.0 + short_w * 16.0 / 9.0 + 102.0 };
        let mut near_end = false;
        egui::ScrollArea::vertical().id_salt(salt).auto_shrink([false, false]).show_viewport(ui, |ui, vp| {
            self.scroll_keys(ui);
            let top = ui.cursor().top();
            ui.horizontal(|ui| {
                ui.add_space(pad);
                ui.vertical(|ui| {
                    ui.set_width(avail);
                    header(self, ui, acts);
                });
            });
            let header_h = ui.cursor().top() - top;
            ui.add_space(8.0);
            let grid_top = ui.cursor().top();
            let shown_rows = if loading && videos.is_empty() { 2 } else { rows };
            let total_h = shown_rows as f32 * row_h + shelf_h + if has_more { 60.0 } else { 20.0 };
            ui.allocate_space(vec2(avail, total_h));
            let rel = |y: f32| y - grid_top + header_h + 8.0;
            let row_y = |row: usize| grid_top + row as f32 * row_h + if row >= shelf_after { shelf_h } else { 0.0 };
            let left = ui.min_rect().left() + pad;
            if loading && videos.is_empty() {
                let c = skeleton(ui, self.pal);
                for i in 0..cols * 2 {
                    let (row, col) = (i / cols, i % cols);
                    let r = Rect::from_min_size(pos2(left + col as f32 * (card_w + gap), grid_top + row as f32 * row_h), vec2(card_w, row_h - 16.0));
                    skeleton_card(ui, r, c);
                }
            }
            if !videos.is_empty() {
                let a = appear(ui, Id::new(("grid-in", salt)), 0.25);
                if a < 1.0 {
                    ui.multiply_opacity(a);
                }
            }
            let mut last_visible = 0;
            for row in 0..rows {
                let y = row_y(row);
                if rel(y) + row_h < vp.top() || rel(y) > vp.bottom() {
                    continue;
                }
                last_visible = row;
                for col in 0..cols {
                    let i = row * cols + col;
                    let Some(v) = videos.get(i) else { break };
                    let r = Rect::from_min_size(pos2(left + col as f32 * (card_w + gap), y), vec2(card_w, row_h - 16.0));
                    if tall {
                        self.short_card(ui, r, v, acts);
                    } else {
                        self.video_card(ui, r, v, acts, in_feed);
                    }
                }
            }
            if n_shorts > 0 {
                let y = grid_top + shelf_after as f32 * row_h;
                if rel(y) + shelf_h >= vp.top() && rel(y) <= vp.bottom() {
                    let p = self.pal;
                    ui.painter().text(pos2(left, y + 14.0), Align2::LEFT_TOP, icon::SHORTS, icon_font(20.0), p.accent);
                    ui.painter().text(pos2(left + 30.0, y + 12.0), Align2::LEFT_TOP, "Shorts", bold(20.0), p.text);
                    for (i, v) in shorts.iter().take(n_shorts).enumerate() {
                        let r = Rect::from_min_size(pos2(left + i as f32 * (short_w + gap), y + 52.0), vec2(short_w, shelf_h - 60.0));
                        self.short_card(ui, r, v, acts);
                    }
                }
            }
            if has_more {
                let y = grid_top + rows as f32 * row_h + shelf_h + 20.0;
                spinner(ui, pos2(ui.min_rect().center().x, y), self.pal);
            }
            near_end = last_visible + 2 >= rows;
        });
        self.note_shorts(if tall { videos } else { shorts }, acts, acts_before);
        near_end
    }

    /// A Short picked from a shelf or grid: the others there are what Up / Down go through.
    /// Shorts as tall cards: a shelf (one row, with YouTube's "Show more" under it) or the
    /// whole grid.
    fn shorts_block(&mut self, ui: &mut Ui, shorts: &[Video], key: Id, shelf: bool, acts: &mut Vec<Act>) {
        let p = self.pal;
        let (w, gap) = (ui.available_width(), 12.0);
        let cols = (((w + gap) / (190.0 + gap)).floor() as usize).clamp(2, 6);
        let cw = (w - gap * (cols as f32 - 1.0)) / cols as f32;
        let ch = cw * 16.0 / 9.0 + 104.0;
        let mut open = !shelf || ui.data(|d| d.get_temp::<bool>(key)).unwrap_or(false);
        if shelf {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(icon::SHORTS).font(icon_font(18.0)).color(p.accent));
                ui.label(egui::RichText::new("Shorts").font(bold(18.0)).color(p.text));
            });
            ui.add_space(10.0);
        }
        let shown = if open { shorts } else { &shorts[..shorts.len().min(cols)] };
        let before = acts.len();
        for row in shown.chunks(cols) {
            let (r, _) = ui.allocate_exact_size(vec2(w, ch), Sense::hover());
            if ui.is_rect_visible(r) {
                for (i, v) in row.iter().enumerate() {
                    self.short_card(ui, Rect::from_min_size(r.min + vec2(i as f32 * (cw + gap), 0.0), vec2(cw, ch - 10.0)), v, acts);
                }
            }
        }
        self.note_shorts(shorts, acts, before);
        if shelf && shorts.len() > cols {
            // a line across with the button in the middle, as YouTube has it
            let (r, _) = ui.allocate_exact_size(vec2(w, 40.0), Sense::hover());
            let label = if open { format!("Show less  {}", icon::UP) } else { format!("Show more  {}", icon::DOWN) };
            let g = ui.painter().layout_no_wrap(label, bold(14.0), p.text);
            let br = Rect::from_center_size(r.center(), vec2(g.size().x.max(280.0) + 32.0, 36.0));
            ui.painter().hline(r.left()..=br.left() - 12.0, r.center().y, Stroke::new(1.0, p.line));
            ui.painter().hline(br.right() + 12.0..=r.right(), r.center().y, Stroke::new(1.0, p.line));
            let resp = ui.interact(br, key.with("more"), Sense::click());
            let h = hover_fade(ui, resp.id, resp.hovered());
            ui.painter().rect(br, 18.0, lerp_color(p.bg, p.hover, h), Stroke::new(1.0, p.line), egui::StrokeKind::Inside);
            ui.painter().galley(br.center() - g.size() / 2.0, g, p.text);
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                open = !open;
                ui.data_mut(|d| d.insert_temp(key, open));
            }
        }
    }

    pub fn note_shorts(&mut self, list: &[Video], acts: &[Act], before: usize) {
        let picked = acts.get(before..).unwrap_or(&[]).iter().any(|a| matches!(a, Act::Play(v, _, _) if v.short && list.iter().any(|x| x.id == v.id)));
        if picked {
            self.shorts_seq = list.to_vec();
        }
    }

    /// A tall Shorts card: the vertical thumbnail, title, channel and views.
    pub fn short_card(&mut self, ui: &mut Ui, r: Rect, v: &Video, acts: &mut Vec<Act>) {
        let p = self.pal;
        let resp = ui.interact(r, Id::new(("short", &v.id)), Sense::click());
        let th = Rect::from_min_size(r.min, vec2(r.width(), r.width() * 16.0 / 9.0));
        if resp.hovered() {
            ui.painter().rect_filled(r.expand(6.0), 14.0, p.hover);
            self.prefetch(&v.id);
        }
        // the tall thumbnail; some Shorts have none, then the middle of the 4:3 one (where a
        // tall video sits between black bars)
        let tall = format!("https://i.ytimg.com/vi/{}/oardefault.jpg", v.id);
        let url = if self.images.failed(&tall) { format!("https://i.ytimg.com/vi/{}/hqdefault.jpg", v.id) } else { tall };
        match self.images.get(&url, 480) {
            Some(t) => {
                let sz = t.size_vec2();
                let (ar, target) = (sz.x / sz.y.max(1.0), th.width() / th.height());
                let uv = if ar > target {
                    let w = target / ar;
                    Rect::from_min_max(pos2((1.0 - w) / 2.0, 0.0), pos2((1.0 + w) / 2.0, 1.0))
                } else {
                    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0))
                };
                egui::Image::new(&t).corner_radius(12).uv(uv).paint_at(ui, th);
            }
            None => {
                ui.painter().rect_filled(th, 12.0, p.surface);
            }
        }
        let title = self.title_of(v).into_owned();
        let g = bidi::galley(ui.painter(), &title, bold(if r.width() < 140.0 { 13.0 } else { 14.5 }), p.text, r.width() - 4.0, 2);
        let gh = g.size().y;
        ui.painter().galley(pos2(bidi::draw_x(&g, r.left(), r.right()), th.bottom() + 10.0), g, p.text);
        let mut y = th.bottom() + 14.0 + gh;
        let channel = self.channel_of(v);
        if !channel.is_empty() {
            line_at(ui, pos2(r.left(), y), &channel, font(13.0), p.dim, r.width() - 4.0);
            y += 18.0;
        }
        line_at(ui, pos2(r.left(), y), &v.views, font(13.0), p.dim, r.width() - 4.0);
        if resp.clicked() {
            acts.push(Act::Play(v.clone(), None, None));
        }
        resp.context_menu(|ui| self.video_menu(ui, v, acts, true));
    }

    // ------------------------------------------------------------------ pages

    fn home(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let p = self.pal;
        if self.settings.hide_home {
            centered_note(ui, p, icon::SEARCH, "Home feed hidden", "Unhook: the home feed is turned off in Settings. Search for what you came for.");
            return;
        }
        if self.signed_in {
            self.account_home(ui, acts);
            return;
        }
        if self.lib.subs.is_empty() {
            self.welcome(ui, acts);
            return;
        }
        let all: Vec<Video> = self.feed.videos.iter().filter(|v| self.show_video(v, true)).cloned().collect();
        let (shorts, videos): (Vec<Video>, Vec<Video>) = all.into_iter().partition(|v| v.short);
        let progress = self.feed_progress;
        let updated = self.feed.updated;
        let loading = videos_empty_hint(self);
        let near_end = self.video_grid(ui, "home-grid", &videos, &shorts, acts, true, false, loading, &mut |app, ui, acts| {
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                let p = app.pal;
                ui.label(egui::RichText::new("Subscriptions").font(bold(20.0)).color(p.text));
                ui.add_space(12.0);
                for (label, on) in [("All", !app.feed_unwatched), ("Unwatched", app.feed_unwatched)] {
                    if chip(ui, label, on, p).clicked() {
                        app.feed_unwatched = label == "Unwatched";
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if let Some((d, t)) = progress {
                        ui.label(egui::RichText::new(format!("Checking {d} of {t} channels…")).color(p.dim));
                    } else {
                        if ui.button(format!("{}  Refresh", icon::REFRESH)).clicked() {
                            acts.push(Act::RefreshFeed);
                        }
                        if updated > 0 {
                            ui.label(egui::RichText::new(format!("Updated {}", feed::ago(updated))).color(p.dim));
                        }
                    }
                });
            });
            app.continue_card(ui, acts);
        });
        let _ = near_end;
    }

    /// Home when signed in: your recommendations, or your subscriptions feed, from YouTube.
    fn account_home(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let kind = self.home_tab;
        let subs = kind == 1;
        let f = &mut self.feeds[kind];
        // a topic chip picked while another list was loading: load it now
        if f.needs_load() || (f.chip != f.page_chip && !f.loading) {
            self.load_account_feed(kind, false);
        }
        let f = &self.feeds[kind];
        let all: Vec<Video> = f.page.items.iter().filter_map(|i| if let Item::Video(v) = i { Some(v) } else { None }).filter(|v| self.show_video(v, !subs)).cloned().collect();
        let (shorts, videos): (Vec<Video>, Vec<Video>) = all.into_iter().partition(|v| v.short);
        let (loading, error, has_more) = (f.loading, f.error.clone(), f.has_more(kind));
        // the chips stay put above the grid, as on YouTube
        ui.add_space(14.0);
        {
            let app = &mut *self;
            ui.horizontal(|ui| {
                ui.add_space(24.0);
                let p = app.pal;
                // YouTube's chips ("All", then its topics for you), with Subscriptions second
                let topics = &app.feeds[FEED_RECS].chips;
                let mut labels: Vec<&str> = vec![topics.first().map(|c| c.label.as_str()).unwrap_or("All"), "Subscriptions"];
                labels.extend(topics.iter().skip(1).map(|c| c.label.as_str()));
                let chip_now = app.feeds[FEED_RECS].chip;
                let on = if app.home_tab == 1 { 1 } else if chip_now == 0 { 0 } else { chip_now + 1 };
                let right_w = if app.home_tab == 1 { 234.0 } else { 144.0 };
                let w = (ui.available_width() - right_w).max(100.0);
                let picked = ui.allocate_ui(vec2(w, 36.0), |ui| chip_bar(ui, "home", &labels, on, p)).inner;
                if let Some(i) = picked.filter(|i| *i != on) {
                    app.home_tab = if i == 1 { 1 } else { 0 };
                    let chip = if i == 0 { 0 } else { i.saturating_sub(1) };
                    let f = &mut app.feeds[FEED_RECS];
                    if i != 1 && f.chip != chip {
                        f.chip = chip;
                        f.page.items.clear();
                        f.page.cont = None;
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add_space(24.0);
                    if loading {
                        ui.spinner();
                    } else if ui.button(format!("{}  Refresh", icon::REFRESH)).clicked() {
                        acts.push(Act::RefreshAccount(app.home_tab));
                    }
                    if app.home_tab == 1 && ui.button("Manage").on_hover_text("Your subscribed channels").clicked() {
                        acts.push(Act::Go(Page::Subscriptions));
                    }
                });
            });
        }
        ui.add_space(4.0);
        let near_end = self.video_grid(ui, if subs { "acct-subs" } else { "acct-recs" }, &videos, &shorts, acts, true, has_more && !videos.is_empty(), loading, &mut |app, ui, acts| {
            if app.home_tab == 1 {
                ui.add_space(4.0);
                ui.label(egui::RichText::new("Newest first").font(font(12.5)).color(app.pal.dim));
            }
            app.continue_card(ui, acts);
            if let Some(e) = &error {
                ui.add_space(30.0);
                ui.label(egui::RichText::new(e).color(app.pal.accent));
            }
        });
        if !near_end {
            self.feeds[kind].left_the_end();
        } else if has_more {
            self.load_account_feed(kind, true);
        }
    }

    /// On Home, while nothing plays: the video you last left partway, to pick it up where you were.
    fn continue_card(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        if self.now.is_some() || self.continue_closed {
            return;
        }
        let Some(v) = self.lib.history.first().map(|h| h.video.clone()) else { return };
        let Some(&(pos, dur)) = self.lib.positions.get(&v.id) else { return };
        if v.live || pos < 30.0 || dur <= 0.0 || pos / dur > 0.95 {
            return;
        }
        let p = self.pal;
        ui.add_space(14.0);
        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width().min(640.0), 92.0), Sense::click());
        let h = hover_fade(ui, resp.id, resp.hovered());
        ui.painter().rect_filled(r, 12.0, p.surface);
        if h > 0.0 {
            ui.painter().rect_filled(r, 12.0, p.hover.gamma_multiply(h));
        }
        let th = Rect::from_min_size(r.min + vec2(8.0, 8.0), vec2(135.0, 76.0));
        self.thumb(ui, th, &v, 8);
        let x = th.right() + 14.0;
        let tw = r.right() - x - 48.0;
        ui.painter().text(pos2(x, r.top() + 12.0), Align2::LEFT_TOP, "Continue watching", font(12.5), p.dim);
        let title = self.title_of(&v).into_owned();
        let g = bidi::galley(ui.painter(), &title, bold(15.0), p.text, tw, 1);
        ui.painter().galley(pos2(bidi::draw_x(&g, x, x + tw), r.top() + 32.0), g, p.text);
        let left = format!("{}  •  {} left", bidi::isolate(&v.channel), crate::watch::clock(dur - pos));
        bidi::text(ui.painter(), pos2(x, r.top() + 58.0), Align2::LEFT_TOP, left, font(12.5), p.dim);
        let close = icon_button(ui, Rect::from_min_size(pos2(r.right() - 40.0, r.top() + 8.0), vec2(32.0, 32.0)), icon::CLOSE, 12.0, p, "Not now");
        if close.clicked() {
            self.continue_closed = true;
        } else if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            acts.push(Act::Play(v, Some((pos - 2.0).max(0.0)), None));
        }
    }

    fn welcome(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let p = self.pal;
        let r = ui.max_rect();
        let w = 560.0f32.min(r.width() - 40.0);
        let mut c = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_center_size(pos2(r.center().x, r.top() + 300.0), vec2(w, 520.0))));
        c.vertical_centered(|ui| {
            ui.label(egui::RichText::new(icon::PLAY).font(icon_font(44.0)).color(p.accent));
            ui.add_space(8.0);
            ui.label(egui::RichText::new("Welcome").font(bold(26.0)).color(p.text));
            ui.add_space(4.0);
            ui.label(egui::RichText::new("Search above, or paste any YouTube link. For your own recommendations, sign in with a browser where you use YouTube. Or, without signing in, import your subscriptions for a private subscription feed.").color(p.dim));
            ui.add_space(20.0);
            ui.label(egui::RichText::new("Your recommendations").font(bold(15.0)).color(p.text));
            ui.add_space(6.0);
            sign_in_buttons(ui, p, self.signing_in, acts);
            ui.add_space(20.0);
            ui.label(egui::RichText::new("Import from a browser where you're signed in to YouTube").font(bold(15.0)).color(p.text));
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.add_space(((w - 4.0 * 104.0) / 2.0).max(0.0));
                for (label, key) in [("Firefox", "firefox"), ("Chrome", "chrome"), ("Edge", "edge"), ("Brave", "brave")] {
                    if ui.add_enabled(!self.importing, egui::Button::new(label).min_size(vec2(96.0, 34.0))).clicked() {
                        acts.push(Act::ImportBrowser(key));
                    }
                }
            });
            ui.add_space(4.0);
            ui.label(egui::RichText::new("Chrome, Edge and Brave open a window to sign in.").font(font(12.5)).color(p.dim));
            ui.add_space(16.0);
            if ui.add_enabled(!self.importing, egui::Button::new(format!("{}  Import a file (Google Takeout subscriptions.csv, NewPipe, FreeTube)", icon::FOLDER)).min_size(vec2(0.0, 36.0))).clicked() {
                acts.push(Act::ImportFile);
            }
            if self.importing {
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.add_space(w / 2.0 - 60.0);
                    ui.spinner();
                    ui.label(egui::RichText::new("Importing…").color(p.dim));
                });
            }
            if !self.missing.is_empty() {
                ui.add_space(24.0);
                ui.label(egui::RichText::new(format!("Missing for playback: {}.  Install with:  winget install shinchiro.mpv yt-dlp.yt-dlp Gyan.FFmpeg", self.missing.join(", "))).color(p.accent));
            }
        });
    }

    fn search_page(&mut self, ui: &mut Ui, s: &mut SearchPage, acts: &mut Vec<Act>) {
        let p = self.pal;
        let pad = 24.0;
        let mut new_filter = None;
        let mut new_chip = None;
        let items: Vec<Item> = s.page.items.iter().filter(|i| self.show_item(i)).cloned().collect();
        let has_more = s.page.cont.is_some();
        let mut near_end = false;
        let fkey = format!("{:?}{}", s.filter, s.chip);
        // (YouTube's chips stay put above the results)
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            ui.add_space(pad);
            // YouTube's chips, then its Filters button
            let f = s.filter;
            // (no Shorts or Live chip when Unhook hides those)
            let (hide_shorts, hide_live) = (self.settings.hide_shorts, self.settings.hide_live);
            let shown: Vec<usize> = (0..s.chips.len()).filter(|&i| i == 0 || !matches!(s.chips[i].label.as_str(), "Shorts" if hide_shorts) && !matches!(s.chips[i].label.as_str(), "Live" if hide_live)).collect();
            if shown.len() > 1 {
                let labels: Vec<&str> = shown.iter().map(|&i| s.chips[i].label.as_str()).collect();
                let w = (ui.available_width() - pad - 130.0).max(100.0);
                let on = shown.iter().position(|&i| i == s.chip).unwrap_or(0);
                let picked = ui.allocate_ui(vec2(w, 36.0), |ui| chip_bar(ui, "search", &labels, on, p)).inner;
                if let Some(i) = picked.map(|k| shown[k]).filter(|i| *i != s.chip) {
                    new_chip = Some(i);
                }
            }
            ui.add_space(8.0);
            let n = f.panel_count();
            let label = if n > 0 { format!("{}  Filters ({n})", icon::FILTER) } else { format!("{}  Filters", icon::FILTER) };
            let resp = ui.add(egui::Button::new(egui::RichText::new(label).font(bold(14.0)).color(p.text)).fill(Color32::TRANSPARENT).min_size(vec2(0.0, 32.0)));
            // (a fixed id: the page around it is rebuilt as each filter changes)
            egui::Popup::menu(&resp).id(Id::new("search-filters")).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
                ui.set_min_width(760.0_f32.min(ui.ctx().content_rect().width() - 60.0));
                ui.horizontal_top(|ui| {
                    let mut g = f;
                    let col = |ui: &mut Ui, title: &str, items: &mut dyn FnMut(&mut Ui)| {
                        ui.vertical(|ui| {
                            ui.set_width(140.0);
                            ui.label(egui::RichText::new(title.to_uppercase()).font(bold(12.0)).color(p.text));
                            ui.add_space(4.0);
                            ui.separator();
                            items(ui);
                        });
                    };
                    // (in the order YouTube's dialog has them)
                    col(ui, "Type", &mut |ui| {
                        for (l, v) in SearchFilter::KINDS {
                            if v == 9 && hide_shorts && g.kind != 9 {
                                continue;
                            }
                            if ui.selectable_label(g.kind == v, l).clicked() {
                                g.kind = if g.kind == v { 0 } else { v };
                            }
                        }
                    });
                    col(ui, "Duration", &mut |ui| {
                        for (l, v) in SearchFilter::DURATION {
                            if ui.selectable_label(g.duration == v, l).clicked() {
                                g.duration = if g.duration == v { 0 } else { v };
                            }
                        }
                    });
                    col(ui, "Upload date", &mut |ui| {
                        for (l, v) in SearchFilter::UPLOAD {
                            if ui.selectable_label(g.upload == v, l).clicked() {
                                g.upload = if g.upload == v { 0 } else { v };
                            }
                        }
                    });
                    col(ui, "Features", &mut |ui| {
                        for (l, n) in SearchFilter::FEATURES {
                            let bit = 1u32 << n;
                            if n == 8 && hide_live && g.features & bit == 0 {
                                continue;
                            }
                            if ui.selectable_label(g.features & bit != 0, l).clicked() {
                                g.features ^= bit;
                            }
                        }
                    });
                    col(ui, "Prioritize", &mut |ui| {
                        for (l, v) in SearchFilter::SORT {
                            if ui.selectable_label(g.sort == v, l).clicked() {
                                g.sort = v;
                            }
                        }
                    });
                    if g != f {
                        new_filter = Some(g);
                    }
                });
                if !f.is_default() {
                    ui.separator();
                    if ui.button("Clear all filters").clicked() {
                        new_filter = Some(SearchFilter::default());
                    }
                }
            });
        });
        ui.add_space(8.0);
        egui::ScrollArea::vertical().id_salt(("search", &s.query, &fkey)).auto_shrink([false, false]).show_viewport(ui, |ui, vp| {
            self.scroll_keys(ui);
            ui.add_space(4.0);
            if s.loading && items.is_empty() {
                let max_w = (ui.available_width() - pad * 2.0).min(1100.0);
                let thumb_w = (max_w * 0.38).clamp(200.0, 360.0);
                ui.horizontal(|ui| {
                    ui.add_space(pad);
                    ui.vertical(|ui| {
                        ui.set_width(max_w);
                        skeleton_rows(ui, p, thumb_w, 6);
                    });
                });
                return;
            }
            if let Some(e) = s.error.clone() {
                if e == "No results." {
                    let more = if s.filter.is_default() && s.chip == 0 { "Check the spelling, or try other words." } else { "Try other words, or another filter." };
                    centered_note(ui, p, icon::SEARCH, "No results", more);
                    return;
                }
                if failed_note(ui, p, icon::SEARCH, "Couldn't search", &e) {
                    s.error = None;
                    s.loading = false;
                }
                return;
            }
            if items.is_empty() && s.seq != 0 && !has_more {
                let more = if s.filter.is_default() { "Check the spelling, or try other words." } else { "Try other words, or another filter." };
                centered_note(ui, p, icon::SEARCH, "No results", more);
                return;
            }
            let max_w = (ui.available_width() - pad * 2.0).min(1100.0);
            let thumb_w = (max_w * 0.38).clamp(200.0, 360.0);
            // Shorts together, as YouTube shows them: a shelf among the results, or (Shorts
            // picked) a grid of tall cards
            enum Row {
                One(Item),
                Shorts(Vec<Video>, bool),
            }
            let only_shorts = s.filter.kind == 9 || s.chips.get(s.chip).is_some_and(|c| c.label == "Shorts");
            let mut rows: Vec<Row> = vec![];
            let mut run: Vec<Video> = vec![];
            let flush = |rows: &mut Vec<Row>, run: &mut Vec<Video>| match run.len() {
                0 => {}
                1 => rows.push(Row::One(Item::Video(run.pop().unwrap()))),
                _ => rows.push(Row::Shorts(std::mem::take(run), !only_shorts)),
            };
            for item in &items {
                match item {
                    Item::Video(v) if v.short => run.push(v.clone()),
                    _ => {
                        flush(&mut rows, &mut run);
                        rows.push(Row::One(item.clone()));
                    }
                }
            }
            flush(&mut rows, &mut run);
            let n = rows.len();
            let a = appear(ui, Id::new(("search-in", &s.query, &fkey)), 0.25);
            if a < 1.0 {
                ui.multiply_opacity(a);
            }
            let _ = vp;
            near_end = lazy_rows(ui, Id::new(("search-rows", &s.query, &fkey)), n, 4, |ui, i| {
                ui.horizontal(|ui| {
                    ui.add_space(pad);
                    ui.vertical(|ui| {
                        ui.set_width(max_w);
                        match &rows[i] {
                            Row::One(Item::Video(v)) => self.video_row(ui, v, thumb_w, acts, None),
                            Row::One(Item::Channel(c)) => self.channel_row(ui, c, acts),
                            Row::One(Item::Playlist(pl)) => self.playlist_row(ui, pl, thumb_w, acts),
                            Row::Shorts(vids, shelf) => self.shorts_block(ui, vids, Id::new(("search-shelf", &s.query, i)), *shelf, acts),
                        }
                    });
                });
                ui.add_space(14.0);
            });
            if has_more {
                ui.add_space(10.0);
                ui.vertical_centered(|ui| ui.spinner());
                ui.add_space(30.0);
            }
        });
        if let Some(f) = new_filter {
            s.filter = f;
            s.page = Default::default();
            s.error = None;
            s.loading = false;
            s.more_seq = 0;
            s.chips.clear();
            s.chip = 0;
            s.all = None;
        } else if let Some(i) = new_chip {
            // another of YouTube's chips: its own list (All comes back from what was kept)
            s.error = None;
            s.more_seq = 0;
            if i == 0 {
                s.page = s.all.take().unwrap_or_default();
                s.chip = 0;
                s.loading = false;
                // (a chip still loading mustn't land on All)
                s.seq = self.next_seq();
            } else if let Some(token) = s.chips.get(i).and_then(|c| c.token.clone()) {
                let shown = std::mem::take(&mut s.page);
                if s.chip == 0 {
                    s.all = Some(shown);
                }
                s.chip = i;
                s.loading = true;
                let seq = self.next_seq();
                s.seq = seq;
                crate::app::spawn(&self.tx, &self.wake, move || crate::app::Msg::SearchChip(seq, crate::yt::more("search", &token)));
            }
        }
        if near_end && has_more && s.more_seq == 0 {
            self.page_more_request(PageRef::Search(s));
        }
    }

    fn page_more_request(&mut self, r: PageRef) {
        let seq = self.next_seq();
        let (endpoint, token) = match r {
            PageRef::Search(s) => {
                let Some(t) = s.page.cont.clone() else { return };
                s.more_seq = seq;
                ("search", t)
            }
            PageRef::Channel(c) => {
                let Some(t) = c.data.as_ref().and_then(|d| d.videos.cont.clone()) else { return };
                c.more_seq = seq;
                ("browse", t)
            }
            PageRef::Playlist(c) => {
                let Some(t) = c.data.as_ref().and_then(|d| d.page.cont.clone()) else { return };
                c.more_seq = seq;
                ("browse", t)
            }
        };
        crate::app::spawn(&self.tx, &self.wake, move || crate::app::Msg::More(seq, crate::yt::more(endpoint, &token)));
    }

    fn channel_page(&mut self, ui: &mut Ui, ch: &mut ChannelPage, acts: &mut Vec<Act>) {
        let p = self.pal;
        if ch.data.is_none() {
            if let Some(e) = ch.error.clone() {
                if failed_note(ui, p, icon::SUBS, "Couldn't open this channel", &e) {
                    ch.error = None;
                    ch.loading = false;
                }
            } else {
                ui.add_space(80.0);
                ui.vertical_centered(|ui| ui.spinner());
            }
            return;
        }
        let data = ch.data.as_ref().unwrap();
        let info = data.info.clone();
        let desc = data.description.clone();
        let banner = data.banner.clone();
        let links = data.links.clone();
        let about_tok = data.about.clone();
        let items: Vec<Item> = data.videos.items.iter().filter(|i| self.show_item(i)).cloned().collect();
        let videos: Vec<Video> = items.iter().filter_map(|i| if let Item::Video(v) = i { Some(v.clone()) } else { None }).collect();
        let playlists: Vec<PlaylistItem> = items.iter().filter_map(|i| if let Item::Playlist(v) = i { Some(v.clone()) } else { None }).collect();
        let posts = data.videos.posts.clone();
        let has_more = data.videos.cont.is_some();
        let sorts = data.sorts.clone();
        let mut new_sort = None;
        let mut new_tab = None;
        let tab = ch.tab;
        let loading = ch.loading;
        let no_videos = if tab == ChannelTab::Posts { posts.is_empty() } else { videos.is_empty() } && !has_more;
        let mut query = ch.query.clone();
        let mut new_search = None;
        let mut header = |app: &mut App, ui: &mut Ui, acts: &mut Vec<Act>| {
            let p = app.pal;
            ui.add_space(16.0);
            // as on YouTube: the banner, then the picture with the name, the numbers, the
            // description ("...more" opens all of it), the first link and Subscribe
            let w = ui.available_width();
            if !banner.is_empty() {
                let bh = (w / 6.2).clamp(70.0, 210.0);
                let (br, _) = ui.allocate_exact_size(vec2(w, bh), Sense::hover());
                match app.images.get(&banner, 1707) {
                    Some(t) => {
                        let sz = t.size_vec2();
                        let (ar, target) = (sz.x / sz.y.max(1.0), br.width() / br.height());
                        let uv = if ar > target {
                            let k = target / ar;
                            Rect::from_min_max(pos2((1.0 - k) / 2.0, 0.0), pos2((1.0 + k) / 2.0, 1.0))
                        } else {
                            let k = ar / target;
                            Rect::from_min_max(pos2(0.0, (1.0 - k) / 2.0), pos2(1.0, (1.0 + k) / 2.0))
                        };
                        let fade = app.images.fade(&banner);
                        egui::Image::new(&t).uv(uv).corner_radius(12).tint(Color32::from_white_alpha((fade * 255.0) as u8)).paint_at(ui, br);
                    }
                    None => {
                        ui.painter().rect_filled(br, 12.0, skeleton(ui, p));
                    }
                }
                ui.add_space(16.0);
            }
            let big = w >= 700.0;
            let av = if big { 160.0 } else { 96.0 };
            let has_desc = desc.lines().any(|l| !l.trim().is_empty());
            let h = (36.0_f32 + 28.0 + if has_desc { 24.0 } else { 0.0 } + if links.is_some() { 24.0 } else { 0.0 } + 52.0).max(av);
            let (r, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
            app.avatar(ui, Rect::from_min_size(r.min + vec2(0.0, ((h - av) / 2.0).min(4.0)), vec2(av, av)), &info.avatar, &info.name);
            let tx = r.left() + av + 20.0;
            let tw = (r.right() - tx - 10.0).max(60.0);
            let mut y = r.top();
            line_at(ui, pos2(tx, y), &info.name, bold(if big { 34.0 } else { 26.0 }), p.text, tw);
            y += if big { 50.0 } else { 40.0 };
            let sub = [info.handle.as_str(), info.subs.as_str()].iter().filter(|s| !s.is_empty()).cloned().collect::<Vec<_>>().join(" • ");
            let handle_w = ui.painter().layout_no_wrap(info.handle.clone(), bold(14.0), p.text).size().x;
            line_at(ui, pos2(tx, y), &info.handle, bold(14.0), p.text, tw);
            line_at(ui, pos2(tx + handle_w, y), sub.strip_prefix(info.handle.as_str()).unwrap_or(&sub), font(14.0), p.dim, (tw - handle_w).max(10.0));
            y += 26.0;
            let about_id = Id::new(("ch-about", &info.id));
            if has_desc {
                // the first line, then "...more"
                let first_line = desc.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
                let more_w = 44.0;
                let g = bidi::galley(ui.painter(), first_line, font(14.0), p.dim, (tw - more_w).max(40.0), 1);
                let gw = g.size().x;
                let dr = Rect::from_min_size(pos2(tx, y), vec2(gw + more_w, 20.0));
                let dresp = ui.interact(dr, about_id.with("open"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
                ui.painter().galley(pos2(bidi::draw_x(&g, tx, tx + gw), y), g, p.dim);
                ui.painter().text(pos2(tx + gw + 6.0, y), Align2::LEFT_TOP, "...more", bold(14.0), p.text);
                if dresp.clicked() {
                    ui.data_mut(|d| d.insert_temp(about_id, true));
                    app.load_about(&info.id, &about_tok);
                }
                y += 24.0;
            }
            if let Some((label, url, more)) = &links {
                let lw = ui.painter().layout_no_wrap(label.clone(), bold(14.0), p.link).size().x;
                ui.painter().text(pos2(tx, y + 9.0), Align2::LEFT_CENTER, icon::LINK, icon_font(13.0), p.dim);
                let lr = Rect::from_min_size(pos2(tx + 20.0, y), vec2(lw, 20.0));
                let lresp = ui.interact(lr, about_id.with("link"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(url);
                bidi::text(ui.painter(), lr.min, Align2::LEFT_TOP, label, bold(14.0), p.link);
                if lresp.clicked() {
                    acts.push(Act::Browser(url.clone()));
                }
                if !more.is_empty() {
                    let mr = Rect::from_min_size(pos2(lr.right() + 6.0, y), vec2(ui.painter().layout_no_wrap(more.clone(), bold(14.0), p.text).size().x, 20.0));
                    let mresp = ui.interact(mr, about_id.with("more-links"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
                    ui.painter().text(mr.min, Align2::LEFT_TOP, more, bold(14.0), p.text);
                    if mresp.clicked() {
                        ui.data_mut(|d| d.insert_temp(about_id, true));
                        app.load_about(&info.id, &about_tok);
                    }
                }
                y += 24.0;
            }
            let own = app.me.as_ref().is_some_and(|m| !m.handle.is_empty() && m.handle.eq_ignore_ascii_case(&info.handle));
            if own {
                // your own channel: YouTube's "Customize channel" and "Manage videos" (in YouTube Studio)
                let mut x = tx;
                for (label, page) in [("Customize channel", "editing/profile"), ("Manage videos", "videos")] {
                    let w = ui.painter().layout_no_wrap(label.into(), bold(14.0), p.text).size().x + 32.0;
                    if pill(ui, Rect::from_min_size(pos2(x, y + 8.0), vec2(w, 36.0)), label, false, p).clicked() {
                        acts.push(Act::Browser(format!("https://studio.youtube.com/channel/{}/{page}", info.id)));
                    }
                    x += w + 8.0;
                }
            } else {
                let subbed = app.lib.subscribed(&info.id);
                match subscribe_button(ui, pos2(tx, y + 8.0), 36.0, subbed, p).1 {
                    Some(true) => acts.push(Act::Subscribe(info.clone())),
                    Some(false) => acts.push(Act::Unsubscribe(info.id.clone())),
                    None => {}
                }
            }
            // "About": the whole description
            if ui.data(|d| d.get_temp::<bool>(about_id)).unwrap_or(false) {
                let modal = egui::Modal::new(about_id.with("modal")).show(ui.ctx(), |ui| {
                    ui.set_width(560.0_f32.min(ui.ctx().content_rect().width() - 80.0));
                    ui.horizontal(|ui| {
                        bidi::label(ui, egui::RichText::new(&info.name).font(bold(20.0)).color(p.text));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let (cr, _) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::hover());
                            if icon_button(ui, cr, icon::CLOSE, 12.0, p, "Close").clicked() {
                                ui.data_mut(|d| d.insert_temp(about_id, false));
                            }
                        });
                    });
                    ui.add_space(8.0);
                    // (as tall as what's in it, up to the window: an area measures its content
                    // before it has room, so the height comes from the last frame)
                    let room = (ui.ctx().content_rect().height() - 220.0).max(160.0);
                    let want: f32 = ui.data(|d| d.get_temp(about_id.with("h"))).unwrap_or(room);
                    let out = egui::ScrollArea::vertical().max_height(room).min_scrolled_height(want.min(room)).show(ui, |ui| {
                        ui.label(egui::RichText::new("Description").font(bold(16.0)).color(p.text));
                        ui.add_space(4.0);
                        app.rich_text(ui, &desc, acts, usize::MAX);
                        ui.add_space(14.0);
                        // every link with its title, as YouTube lists them (the header's first
                        // one until they're loaded)
                        let about = app.abouts.get(&info.id).cloned();
                        let full: Vec<(String, String, String)> = match &about {
                            Some(Some(Ok(a))) => a.links.clone(),
                            _ => links.iter().map(|(l, u, _)| (String::new(), l.clone(), u.clone())).collect(),
                        };
                        if !full.is_empty() {
                            ui.label(egui::RichText::new("Links").font(bold(16.0)).color(p.text));
                            ui.add_space(4.0);
                            for (title, label, url) in &full {
                                if !title.is_empty() {
                                    bidi::label(ui, egui::RichText::new(title).font(font(14.0)).color(p.text));
                                }
                                if ui.link(bidi::wt(ui, egui::RichText::new(label).font(font(14.0)).color(p.link))).on_hover_text(url).clicked() {
                                    acts.push(Act::Browser(url.clone()));
                                }
                                ui.add_space(6.0);
                            }
                            if matches!(about, Some(None)) {
                                ui.spinner();
                            }
                            ui.add_space(8.0);
                        }
                        ui.label(egui::RichText::new("Channel details").font(bold(16.0)).color(p.text));
                        ui.add_space(4.0);
                        let row = |ui: &mut Ui, glyph: &str, text: &str| {
                            ui.horizontal(|ui| {
                                ui.label(egui::RichText::new(glyph).font(icon_font(15.0)).color(p.text));
                                ui.add_space(8.0);
                                ui.label(egui::RichText::new(text).font(font(14.0)).color(p.text));
                            });
                        };
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new(icon::GLOBE).font(icon_font(15.0)).color(p.text));
                            ui.add_space(8.0);
                            let (shown, url) = if info.handle.is_empty() {
                                (format!("youtube.com/channel/{}", info.id), format!("https://www.youtube.com/channel/{}", info.id))
                            } else {
                                (format!("www.youtube.com/{}", info.handle), format!("https://www.youtube.com/{}", info.handle))
                            };
                            if ui.link(egui::RichText::new(shown).font(font(14.0)).color(p.link)).clicked() {
                                acts.push(Act::Browser(url));
                            }
                        });
                        for part in info.subs.split(" • ").filter(|s| !s.is_empty()) {
                            row(ui, if part.contains("subscriber") { icon::PEOPLE } else { icon::VIDEO }, part);
                        }
                        if let Some(Some(Ok(a))) = &about {
                            for (glyph, text) in [(icon::TREND, &a.views), (icon::INFO, &a.joined), (icon::GLOBE, &a.country)] {
                                if !text.is_empty() {
                                    row(ui, glyph, text);
                                }
                            }
                        }
                    });
                    let h = out.content_size.y;
                    ui.data_mut(|d| d.insert_temp(about_id.with("h"), h));
                });
                if modal.should_close() {
                    ui.data_mut(|d| d.insert_temp(about_id, false));
                }
            }
            ui.add_space(16.0);
            ui.horizontal(|ui| {
                let mut under = None;
                for t in ChannelTab::ALL {
                    if t == ChannelTab::Shorts && app.settings.hide_shorts {
                        continue;
                    }
                    let (rr, resp) = ui.allocate_exact_size(vec2(96.0, 40.0), Sense::click());
                    let h = hover_fade(ui, resp.id, resp.hovered() || t == tab);
                    ui.painter().text(rr.center(), Align2::CENTER_CENTER, t.label(), bold(15.0), lerp_color(p.dim, p.text, h));
                    if t == tab {
                        under = Some(rr);
                    }
                    if resp.clicked() && t != tab {
                        new_tab = Some(t);
                    }
                }
                // search within the channel
                ui.add_space(12.0);
                ui.label(egui::RichText::new(icon::SEARCH).font(icon_font(14.0)).color(if tab == ChannelTab::Search { p.text } else { p.dim }));
                let te = bidi::text_edit(ui, &mut query, font(14.0), false, "search-channel", |t| t.hint_text("Search this channel").desired_width(200.0));
                if te.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && !query.trim().is_empty() {
                    new_search = Some(query.trim().to_string());
                }
                // the underline glides to the chosen tab
                if let Some(rr) = under {
                    let ctx = ui.ctx().clone();
                    let x0 = ctx.animate_value_with_time(Id::new("ch-tab-x0"), rr.left(), 0.2);
                    let x1 = ctx.animate_value_with_time(Id::new("ch-tab-x1"), rr.right(), 0.2);
                    ui.painter().hline(x0..=x1, rr.bottom() - 1.0, Stroke::new(2.5, p.text));
                }
            });
            ui.painter().hline(ui.min_rect().x_range(), ui.cursor().top(), Stroke::new(1.0, p.line));
            ui.add_space(8.0);
            // Latest / Popular / Oldest
            if !sorts.is_empty() && tab != ChannelTab::Playlists {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    for (i, (label, _, on)) in sorts.iter().enumerate() {
                        if chip(ui, label, *on, p).clicked() && !on {
                            new_sort = Some(i);
                        }
                    }
                });
                ui.add_space(10.0);
            }
            if loading && matches!(tab, ChannelTab::Playlists | ChannelTab::Posts) {
                ui.add_space(30.0);
                ui.vertical_centered(|ui| ui.spinner());
            } else if !loading && no_videos && tab != ChannelTab::Playlists {
                ui.add_space(40.0);
                let note = match tab {
                    ChannelTab::Shorts => "This channel has no Shorts yet.".to_string(),
                    ChannelTab::Posts => "This channel hasn't posted yet.".to_string(),
                    ChannelTab::Live => "This channel has no live streams yet.".to_string(),
                    ChannelTab::Search => format!("No videos on this channel match \"{}\".", query.trim()),
                    _ => "This channel has no videos yet.".to_string(),
                };
                ui.label(egui::RichText::new(note).color(app.pal.dim));
            }
        };
        let near_end = if tab == ChannelTab::Posts {
            // a column of posts, as on YouTube
            let mut near = false;
            egui::ScrollArea::vertical().id_salt(("ch-posts", &info.id)).auto_shrink([false, false]).show_viewport(ui, |ui, vp| {
                self.scroll_keys(ui);
                ui.horizontal(|ui| {
                    ui.add_space(24.0);
                    ui.vertical(|ui| {
                        ui.set_width(ui.available_width() - 24.0);
                        header(self, ui, acts);
                        let w = ui.available_width().min(852.0);
                        for post in &posts {
                            self.post_card(ui, post, w, acts);
                            ui.add_space(16.0);
                        }
                        if has_more {
                            ui.add_space(10.0);
                            ui.allocate_ui(vec2(w, 30.0), |ui| ui.vertical_centered(|ui| ui.spinner()));
                            ui.add_space(30.0);
                        }
                    });
                });
                near = vp.bottom() + 800.0 > ui.min_rect().height();
            });
            near
        } else if tab == ChannelTab::Playlists {
            let mut near = false;
            egui::ScrollArea::vertical().id_salt(("ch-pl", &info.id)).auto_shrink([false, false]).show(ui, |ui| {
                self.scroll_keys(ui);
                ui.horizontal(|ui| {
                    ui.add_space(24.0);
                    ui.vertical(|ui| {
                        ui.set_width(ui.available_width() - 24.0);
                        header(self, ui, acts);
                        if playlists.is_empty() && !loading {
                            ui.label(egui::RichText::new("No playlists.").color(p.dim));
                        }
                        self.playlist_grid(ui, &playlists, acts);
                    });
                });
                near = true;
            });
            near
        } else {
            self.video_grid(ui, &format!("ch-{}-{:?}", info.id, tab), &videos, &[], acts, false, has_more, loading, &mut header)
        };
        ch.query = query;
        if let Some(q) = new_search {
            ch.tab = ChannelTab::Search;
            ch.more_seq = 0;
            ch.data = Some(crate::yt::Channel { info: info.clone(), description: desc.clone(), videos: Default::default(), sorts: vec![], banner: banner.clone(), links: links.clone(), about: about_tok.clone() });
            ch.loading = true;
            let seq = self.next_seq();
            ch.seq = seq;
            let id = info.id.clone();
            crate::app::spawn(&self.tx, &self.wake, move || crate::app::Msg::Channel(seq, crate::yt::channel_search(&id, &q)));
        } else if let Some(t) = new_tab {
            ch.tab = t;
            ch.data = None;
            ch.loading = false;
            ch.more_seq = 0;
            // keep the header while the new tab loads
            ch.data = Some(crate::yt::Channel { info: info.clone(), description: desc.clone(), videos: Default::default(), sorts: vec![], banner: banner.clone(), links: links.clone(), about: about_tok.clone() });
            ch.loading = true;
            let seq = self.next_seq();
            ch.seq = seq;
            let id = info.id.clone();
            crate::app::spawn(&self.tx, &self.wake, move || crate::app::Msg::Channel(seq, crate::yt::channel(&id, t)));
        } else if let Some(i) = new_sort {
            // the same tab in another order: keep the header, reload the videos
            let mut sorts = sorts;
            for (j, s) in sorts.iter_mut().enumerate() {
                s.2 = j == i;
            }
            let token = sorts[i].1.clone();
            ch.more_seq = 0;
            ch.data = Some(crate::yt::Channel { info: info.clone(), description: desc.clone(), videos: Default::default(), sorts: sorts.clone(), banner: banner.clone(), links: links.clone(), about: about_tok.clone() });
            ch.loading = true;
            let seq = self.next_seq();
            ch.seq = seq;
            let (info, desc, id, banner, links, about) = (info.clone(), desc.clone(), info.id.clone(), banner.clone(), links.clone(), about_tok.clone());
            crate::app::spawn(&self.tx, &self.wake, move || {
                let r = crate::yt::more("browse", &token).map(|mut videos| {
                    for i in &mut videos.items {
                        if let Item::Video(v) = i {
                            v.short |= tab == ChannelTab::Shorts;
                            if v.channel.is_empty() {
                                v.channel = info.name.clone();
                            }
                            if v.channel_id.is_empty() {
                                v.channel_id = id.clone();
                            }
                        }
                    }
                    crate::yt::Channel { info, description: desc, videos, sorts, banner, links, about }
                });
                crate::app::Msg::Channel(seq, r)
            });
        } else if near_end && has_more && ch.more_seq == 0 && !loading {
            self.page_more_request(PageRef::Channel(ch));
        }
    }

    fn playlist_page(&mut self, ui: &mut Ui, pl: &mut PlaylistPage, acts: &mut Vec<Act>) {
        let p = self.pal;
        let Some(data) = &pl.data else {
            if let Some(e) = pl.error.clone() {
                if failed_note(ui, p, icon::LIST, "Couldn't open this playlist", &e) {
                    pl.error = None;
                    pl.loading = false;
                }
            } else {
                // shaped like the playlist on its way: its card and its videos
                let full = ui.available_rect_before_wrap();
                let wide = full.width() >= 1000.0;
                if wide {
                    let panel = Rect::from_min_size(full.min + vec2(24.0, 20.0), vec2(380.0, (full.height() - 40.0).max(200.0)));
                    ui.painter().rect_filled(panel, 18.0, skeleton(ui, p));
                }
                let left = if wide { 458.0 } else { 54.0 };
                let mut c = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(full.min + vec2(left, 20.0), full.max - vec2(28.0, 0.0))));
                skeleton_rows(&mut c, p, 200.0, 6);
            }
            return;
        };
        let videos: Vec<Video> = data.page.items.iter().filter_map(|i| if let Item::Video(v) = i { Some(v.clone()) } else { None }).filter(|v| self.show_video(v, false)).collect();
        let (title, channel, desc, id) = (data.title.clone(), data.channel.clone(), data.description.clone(), pl.id.clone());
        let has_more = data.page.cont.is_some();
        // YouTube's own numbers ("Private • 232 videos • 1,211 views"), else what's loaded
        let numbers = if data.stats.is_empty() { format!("{}{}", plural(videos.len(), "video"), if has_more { "+" } else { "" }) } else { data.stats.join(" • ") };
        let count = format!("{channel}{}{numbers}", if channel.is_empty() { "" } else { " • " });
        let mut near_end = false;
        let full = ui.available_rect_before_wrap();
        if full.width() >= 1000.0 {
            // wide: the playlist's card on the left (its first video's picture, title,
            // description and buttons), the videos beside it, scrolling on their own
            let panel = Rect::from_min_size(full.min + vec2(24.0, 20.0), vec2(380.0, (full.height() - 40.0).max(200.0)));
            // as on YouTube: the card takes the colors of the first video's picture, fading
            // down, with light text (so the dark theme's colors, whichever theme is on)
            let tint = videos.first().filter(|v| v.on_youtube()).and_then(|v| self.images.glow(&format!("https://i.ytimg.com/vi/{}/mqdefault.jpg", v.id))).map(|g| g.tint);
            let saved_pal = self.pal;
            match tint {
                Some(t) => {
                    let shade = |c: Color32, k: f32| Color32::from_rgb((c.r() as f32 * k) as u8, (c.g() as f32 * k) as u8, (c.b() as f32 * k) as u8);
                    let (top, bottom) = (shade(t, 0.62), shade(t, 0.16));
                    ui.painter().rect_filled(panel, 18.0, bottom);
                    ui.painter().rect_filled(Rect::from_min_size(panel.min, vec2(panel.width(), 18.0)), CornerRadius { nw: 18, ne: 18, sw: 0, se: 0 }, top);
                    let mid = Rect::from_min_max(panel.min + vec2(0.0, 18.0), panel.max - vec2(0.0, 18.0));
                    let mut m = egui::Mesh::default();
                    m.colored_vertex(mid.left_top(), top);
                    m.colored_vertex(mid.right_top(), top);
                    m.colored_vertex(mid.left_bottom(), bottom);
                    m.colored_vertex(mid.right_bottom(), bottom);
                    m.add_triangle(0, 1, 2);
                    m.add_triangle(1, 3, 2);
                    ui.painter().add(egui::Shape::mesh(m));
                    self.pal = theme::pal(true);
                }
                None => {
                    ui.painter().rect_filled(panel, 18.0, p.surface);
                }
            }
            let p = self.pal;
            let mut c = ui.new_child(egui::UiBuilder::new().max_rect(panel.shrink(18.0)).id_salt("pl-card"));
            if let Some(first) = videos.first() {
                let w = c.available_width();
                let (th, _) = c.allocate_exact_size(vec2(w, w * 9.0 / 16.0), Sense::hover());
                self.thumb(&mut c, th, first, 12);
                c.add_space(14.0);
            }
            bidi::label(&mut c, egui::RichText::new(&title).font(bold(24.0)).color(p.text));
            c.add_space(4.0);
            c.label(egui::RichText::new(&count).color(p.dim));
            c.add_space(12.0);
            self.playlist_buttons(&mut c, &videos, &id, acts);
            if !desc.is_empty() {
                c.add_space(14.0);
                egui::ScrollArea::vertical().id_salt(("pl-desc", &id)).auto_shrink([false, true]).show(&mut c, |ui| {
                    bidi::label(ui, egui::RichText::new(&desc).font(font(13.5)).color(p.dim));
                });
            }
            self.pal = saved_pal;
            let list = Rect::from_min_max(pos2(panel.right() + 24.0, full.top()), pos2(full.right() - 12.0, full.bottom()));
            let mut c = ui.new_child(egui::UiBuilder::new().max_rect(list).id_salt("pl-list"));
            egui::ScrollArea::vertical().id_salt(("pl", &id)).auto_shrink([false, false]).show(&mut c, |ui| {
                self.scroll_keys(ui);
                ui.add_space(20.0);
                ui.set_width((list.width() - 16.0).min(1000.0));
                near_end = self.playlist_rows(ui, &videos, &id, has_more, acts);
            });
        } else {
            egui::ScrollArea::vertical().id_salt(("pl", &id)).auto_shrink([false, false]).show(ui, |ui| {
                self.scroll_keys(ui);
                ui.horizontal(|ui| {
                    ui.add_space(24.0);
                    ui.vertical(|ui| {
                        let w = (ui.available_width() - 24.0).min(1000.0);
                        ui.set_width(w);
                        ui.add_space(20.0);
                        bidi::label(ui, egui::RichText::new(&title).font(bold(26.0)).color(p.text));
                        ui.label(egui::RichText::new(&count).color(p.dim));
                        ui.add_space(8.0);
                        self.playlist_buttons(ui, &videos, &id, acts);
                        ui.add_space(16.0);
                        near_end = self.playlist_rows(ui, &videos, &id, has_more, acts);
                    });
                });
            });
        }
        if near_end && has_more && pl.more_seq == 0 {
            self.page_more_request(PageRef::Playlist(pl));
        }
    }

    /// Play all and Shuffle side by side, as on YouTube, and Open in browser as a round button.
    fn playlist_buttons(&mut self, ui: &mut Ui, videos: &[Video], id: &str, acts: &mut Vec<Act>) {
        let p = self.pal;
        let w = ui.available_width().min(420.0);
        let (row, _) = ui.allocate_exact_size(vec2(w, 38.0), Sense::hover());
        let icon_r = Rect::from_min_size(pos2(row.right() - 38.0, row.top()), vec2(38.0, 38.0));
        if let Some(first) = videos.first() {
            let bw = ((icon_r.left() - 8.0 - row.left()) - 8.0) / 2.0;
            if pill(ui, Rect::from_min_size(row.min, vec2(bw, 38.0)), &format!("{}  Play all", icon::PLAY), true, p).clicked() {
                acts.push(Act::Play(first.clone(), Some(0.0), Some(id.to_string())));
            }
            if pill(ui, Rect::from_min_size(row.min + vec2(bw + 8.0, 0.0), vec2(bw, 38.0)), &format!("{}  Shuffle", icon::SHUFFLE), false, p).clicked() {
                // (a random number: the clock's nanoseconds come in steps of 100 on Windows)
                use std::hash::{BuildHasher, Hasher};
                let n = std::collections::hash_map::RandomState::new().build_hasher().finish() as usize;
                acts.push(Act::Shuffle(videos[n % videos.len()].clone(), id.to_string()));
            }
        }
        if pill(ui, icon_r, icon::EXPAND, false, p).on_hover_text("Open in your browser").clicked() {
            acts.push(Act::Browser(format!("https://www.youtube.com/playlist?list={id}")));
        }
    }

    /// The numbered videos; true when the last few are showing (time to load more).
    fn playlist_rows(&mut self, ui: &mut Ui, videos: &[Video], id: &str, has_more: bool, acts: &mut Vec<Act>) -> bool {
        let p = self.pal;
        let n = videos.len();
        let near_end = lazy_rows(ui, Id::new(("pl-rows", id)), n, 5, |ui, i| {
            let v = &videos[i];
            ui.horizontal(|ui| {
                ui.add_sized(vec2(30.0, 20.0), egui::Label::new(egui::RichText::new((i + 1).to_string()).color(p.dim)));
                ui.vertical(|ui| {
                    let before = acts.len();
                    self.video_row(ui, v, 200.0, acts, None);
                    // rows here play inside the playlist
                    if acts.len() > before {
                        if let Some(Act::Play(_, _, l)) = acts.last_mut() {
                            if l.is_none() {
                                *l = Some(id.to_string());
                            }
                        }
                    }
                });
            });
            ui.add_space(8.0);
        });
        if has_more {
            ui.vertical_centered(|ui| ui.spinner());
        }
        ui.add_space(30.0);
        near_end
    }

    fn history_page(&mut self, ui: &mut Ui, q: &mut String, acts: &mut Vec<Act>) {
        if self.signed_in && !self.history_local {
            self.account_history_page(ui, q, acts);
            return;
        }
        let p = self.pal;
        let entries: Vec<(Video, i64)> = {
            let ql = q.to_lowercase();
            self.lib.history.iter().filter(|h| ql.is_empty() || h.video.title.to_lowercase().contains(&ql) || h.video.channel.to_lowercase().contains(&ql)).take(400).map(|h| (h.video.clone(), h.at)).collect()
        };
        let mut remove = None;
        let mut clear = false;
        list_page(ui, "history", |ui| {
            self.scroll_keys(ui);
            let mut to_account = false;
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Watch history").font(bold(26.0)).color(p.text));
                if self.signed_in {
                    ui.add_space(12.0);
                    to_account = chip(ui, "On YouTube", false, p).clicked();
                    chip(ui, "In this app", true, p);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button(format!("{}  Clear all", icon::DELETE)).clicked() {
                        clear = true;
                    }
                    bidi::text_edit(ui, q, font(14.0), false, "search-history", |t| t.hint_text("Search history").desired_width(220.0));
                });
            });
            if to_account {
                self.history_local = false;
            }
            ui.add_space(12.0);
            if entries.is_empty() {
                if q.is_empty() {
                    centered_note(ui, p, icon::HISTORY, "No history yet", "Videos you watch show up here.");
                } else {
                    centered_note(ui, p, icon::SEARCH, "No results", "No video you watched matches that.");
                }
            }
            let today = chrono::Local::now().date_naive();
            let days: Vec<String> = entries.iter().map(|(_, at)| chrono::DateTime::from_timestamp(*at, 0).map(|d| day_label(d.with_timezone(&chrono::Local).date_naive(), today)).unwrap_or_default()).collect();
            lazy_rows(ui, Id::new(("history-rows", q.as_str())), entries.len(), 0, |ui, i| {
                let v = &entries[i].0;
                if i == 0 || days[i] != days[i - 1] {
                    ui.add_space(10.0);
                    ui.label(egui::RichText::new(&days[i]).font(bold(17.0)).color(p.text));
                    ui.add_space(6.0);
                }
                let id = v.id.clone();
                self.video_row(ui, v, 220.0, acts, Some(&mut |app: &mut App, ui: &mut Ui, r: Rect| {
                    if icon_button(ui, Rect::from_min_size(pos2(r.right() - 36.0, r.top()), vec2(34.0, 34.0)), icon::CLOSE, 13.0, app.pal, "Remove from history").clicked() {
                        remove = Some(id.clone());
                    }
                }));
                ui.add_space(10.0);
            });
        });
        if let Some(id) = remove {
            let (gone, kept) = std::mem::take(&mut self.lib.history).into_iter().partition(|h| h.video.id == id);
            self.lib.history = kept;
            let pos = self.lib.positions.remove_entry(&id).into_iter().collect();
            self.lib_dirty = true;
            self.toast_undo("Removed from history", Undo::History(gone, pos));
        }
        if clear && !self.lib.history.is_empty() {
            let old = Undo::History(std::mem::take(&mut self.lib.history), std::mem::take(&mut self.lib.positions));
            self.lib_dirty = true;
            self.toast_undo("Watch history cleared", old);
        }
    }

    fn later_page(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let p = self.pal;
        let list = self.lib.watch_later.clone();
        let mut remove = vec![];
        list_page(ui, "later", |ui| {
            self.scroll_keys(ui);
            ui.label(egui::RichText::new("Watch later").font(bold(26.0)).color(p.text));
            if list.is_empty() {
                centered_note(ui, p, icon::CLOCK, "Nothing saved yet", "Point at a video and click the clock on its picture to save it for later.");
                return;
            }
            ui.label(egui::RichText::new(plural(list.len(), "video")).color(p.dim));
            ui.add_space(14.0);
            lazy_rows(ui, Id::new("later-rows"), list.len(), 0, |ui, i| {
                let v = &list[i];
                self.video_row(ui, v, 220.0, acts, Some(&mut |app: &mut App, ui: &mut Ui, r: Rect| {
                    if icon_button(ui, Rect::from_min_size(pos2(r.right() - 36.0, r.top()), vec2(34.0, 34.0)), icon::CLOSE, 13.0, app.pal, "Remove").clicked() {
                        remove.push(Act::ToggleWatchLater(v.clone()));
                    }
                }));
                ui.add_space(10.0);
            });
        });
        acts.append(&mut remove);
    }

    fn subs_page(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let p = self.pal;
        let subs = self.lib.subs.clone();
        list_page(ui, "subs", |ui| {
            self.scroll_keys(ui);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Subscriptions").font(bold(26.0)).color(p.text));
                ui.label(egui::RichText::new(plural(subs.len(), "channel")).color(p.dim));
                if subs.len() > 8 {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        bidi::text_edit(ui, &mut self.subs_filter, font(14.0), false, "find-channel", |t| t.hint_text("Find a channel").desired_width(220.0));
                    });
                }
            });
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new("Import from:").color(p.dim));
                for (label, key) in [("Firefox", "firefox"), ("Chrome", "chrome"), ("Edge", "edge"), ("Brave", "brave")] {
                    if ui.add_enabled(!self.importing, egui::Button::new(label)).clicked() {
                        acts.push(Act::ImportBrowser(key));
                    }
                }
                if ui.add_enabled(!self.importing, egui::Button::new(format!("{}  File…", icon::FOLDER))).on_hover_text("Google Takeout subscriptions.csv, NewPipe or FreeTube export").clicked() {
                    acts.push(Act::ImportFile);
                }
                if self.importing {
                    ui.spinner();
                }
            });
            ui.add_space(14.0);
            let find = if subs.len() > 8 { self.subs_filter.trim().to_lowercase() } else { String::new() };
            let found: Vec<&ChannelItem> = subs.iter().filter(|s| find.is_empty() || s.name.to_lowercase().contains(&find)).collect();
            if subs.is_empty() {
                centered_note(ui, p, icon::SUBS, "No subscriptions yet", "Subscribe to a channel, or import them above.");
            } else if found.is_empty() {
                centered_note(ui, p, icon::SEARCH, "No results", "You aren't subscribed to a channel with that name.");
            }
            for s in found {
                let w = ui.available_width();
                let (r, resp) = ui.allocate_exact_size(vec2(w, 64.0), Sense::click());
                if resp.hovered() {
                    ui.painter().rect_filled(r, 10.0, p.hover);
                }
                self.avatar(ui, Rect::from_center_size(pos2(r.left() + 36.0, r.center().y), vec2(48.0, 48.0)), &s.avatar, &s.name);
                line_at(ui, pos2(r.left() + 76.0, r.center().y - 10.0), &s.name, bold(15.0), p.text, r.width() - 230.0);
                let br = Rect::from_min_size(pos2(r.right() - 130.0, r.center().y - 17.0), vec2(120.0, 34.0));
                if pill(ui, br, "Unsubscribe", false, p).clicked() {
                    acts.push(Act::Unsubscribe(s.id.clone()));
                } else if resp.clicked() {
                    acts.push(Act::Channel(s.id.clone()));
                }
            }
        });
    }

    /// Your watch history on YouTube, from every device (signed in).
    fn account_history_page(&mut self, ui: &mut Ui, q: &mut String, acts: &mut Vec<Act>) {
        let p = self.pal;
        if self.feeds[FEED_HISTORY].needs_load() {
            self.load_account_feed(FEED_HISTORY, false);
        }
        let f = &self.feeds[FEED_HISTORY];
        let ql = q.to_lowercase();
        let videos: Vec<Video> = f
            .page
            .items
            .iter()
            .filter_map(|i| if let Item::Video(v) = i { Some(v) } else { None })
            .filter(|v| !v.short && (ql.is_empty() || v.title.to_lowercase().contains(&ql) || v.channel.to_lowercase().contains(&ql)))
            .cloned()
            .collect();
        let (loading, more_loading, error, has_more) = (f.loading, f.more_loading, f.error.clone(), f.page.cont.is_some());
        let mut local = false;
        let mut more = false;
        list_page(ui, "yt-history", |ui| {
            self.scroll_keys(ui);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Watch history").font(bold(26.0)).color(p.text));
                ui.add_space(12.0);
                chip(ui, "On YouTube", true, p);
                local = chip(ui, "In this app", false, p).clicked();
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button(format!("{}  Manage on YouTube", icon::EXPAND)).on_hover_text("Pause or delete your YouTube history").clicked() {
                        acts.push(Act::Browser("https://myactivity.google.com/product/youtube".into()));
                    }
                    if loading {
                        ui.spinner();
                    } else if ui.button(format!("{}  Refresh", icon::REFRESH)).clicked() {
                        acts.push(Act::RefreshAccount(FEED_HISTORY));
                    }
                    bidi::text_edit(ui, q, font(14.0), false, "search-account-history", |t| t.hint_text("Search").desired_width(160.0));
                });
            });
            ui.add_space(12.0);
            if let Some(e) = &error {
                ui.label(egui::RichText::new(e).color(p.accent));
            } else if videos.is_empty() && loading {
                skeleton_rows(ui, p, 220.0, 6);
            } else if videos.is_empty() && !q.is_empty() {
                centered_note(ui, p, icon::SEARCH, "No results", "No video you watched lately matches that.");
            } else if videos.is_empty() {
                centered_note(ui, p, icon::HISTORY, "No history yet", "Videos you watch show up here.");
            }
            // under YouTube's day headings ("Today", "Yesterday", "Dec 17")
            let mut last = None;
            for v in &videos {
                if !v.section.is_empty() && last != Some(&v.section) {
                    ui.add_space(if last.is_some() { 14.0 } else { 0.0 });
                    bidi::label(ui, egui::RichText::new(&v.section).font(bold(20.0)).color(p.text));
                    ui.add_space(10.0);
                    last = Some(&v.section);
                }
                self.video_row(ui, v, 220.0, acts, None);
                ui.add_space(10.0);
            }
            if has_more && !videos.is_empty() {
                ui.add_space(6.0);
                if more_loading {
                    ui.spinner();
                } else {
                    // load the next page as soon as this button scrolls into view
                    let r = ui.button("Show more");
                    more = r.clicked() || ui.is_rect_visible(r.rect);
                }
            }
        });
        if local {
            self.history_local = true;
        }
        if more {
            self.load_account_feed(FEED_HISTORY, true);
        }
    }

    /// Your playlists on YouTube (signed in).
    fn playlists_page(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let p = self.pal;
        if self.feeds[FEED_PLAYLISTS].needs_load() {
            self.load_account_feed(FEED_PLAYLISTS, false);
        }
        let f = &self.feeds[FEED_PLAYLISTS];
        let lists: Vec<PlaylistItem> = f.page.items.iter().filter_map(|i| if let Item::Playlist(pl) = i { Some(pl.clone()) } else { None }).collect();
        let (loading, error) = (f.loading, f.error.clone());
        wide_page(ui, "playlists", 2400.0, |ui| {
            self.scroll_keys(ui);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Playlists").font(bold(26.0)).color(p.text));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if loading {
                        ui.spinner();
                    } else if ui.button(format!("{}  Refresh", icon::REFRESH)).clicked() {
                        acts.push(Act::RefreshAccount(FEED_PLAYLISTS));
                    }
                });
            });
            ui.add_space(14.0);
            if let Some(e) = &error {
                ui.label(egui::RichText::new(e).color(p.accent));
            } else if lists.is_empty() && loading {
                skeleton_rows(ui, p, 220.0, 5);
            } else if lists.is_empty() {
                centered_note(ui, p, icon::LIST, "No playlists yet", "Playlists you make or save on YouTube show up here.");
            }
            self.playlist_grid(ui, &lists, acts);
        });
    }

    fn downloads_page(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let p = self.pal;
        let dir = self.settings.downloads();
        let mut clear = false;
        list_page(ui, "downloads", |ui| {
            self.scroll_keys(ui);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Downloads").font(bold(26.0)).color(p.text));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button(format!("{}  Open folder", icon::FOLDER)).clicked() {
                        let _ = open::that(&dir);
                    }
                    if self.downloads.iter().any(|d| d.done.is_some() || d.error.is_some()) && ui.button("Clear finished").clicked() {
                        clear = true;
                    }
                });
            });
            bidi::label(ui, egui::RichText::new(format!("Saved to {}", dir.display())).color(p.dim));
            ui.add_space(14.0);
            let files = folder_media(&dir);
            if self.downloads.is_empty() && files.is_empty() {
                centered_note(ui, p, icon::DOWNLOAD, "Nothing downloaded yet", "Use the Download button under a video, or right-click any video, to save it as MP4 or MP3.");
            }
            for d in &self.downloads {
                egui::Frame::new().fill(p.surface2).corner_radius(10).inner_margin(12).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_top(|ui| {
                        // the video's picture, as YouTube's downloads list has it
                        let (th, _) = ui.allocate_exact_size(vec2(107.0, 60.0), Sense::hover());
                        match if d.video.on_youtube() { self.images.get(&d.video.thumb_url(), 480) } else { None } {
                            Some(t) => {
                                egui::Image::new(&t).corner_radius(6).paint_at(ui, th);
                            }
                            None => {
                                ui.painter().rect_filled(th, 6.0, p.surface);
                                ui.painter().text(th.center(), Align2::CENTER_CENTER, if d.format == Format::Mp3 { icon::AUDIO } else { icon::PLAY }, icon_font(16.0), p.dim);
                            }
                        }
                        ui.add_space(6.0);
                        ui.vertical(|ui| {
                            ui.horizontal(|ui| {
                                ui.label(egui::RichText::new(if d.format == Format::Mp3 { "MP3" } else { "MP4" }).font(bold(12.0)).color(p.accent));
                                ui.scope(|ui| {
                                    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                                    bidi::label(ui, egui::RichText::new(&d.title).font(bold(14.0)).color(p.text));
                                });
                            });
                            if let Some(f) = &d.done {
                                ui.horizontal(|ui| {
                                    ui.label(egui::RichText::new(format!("{}  Saved", icon::CHECK)).color(theme::hex(0x2ba640)));
                                    if ui.link("Play").clicked() {
                                        acts.push(Act::Play(Video { title: d.title.clone(), ..Video::from_file(f) }, None, None));
                                    }
                                    if ui.link("Show in folder").clicked() {
                                        tools::show_in_folder(f);
                                    }
                                });
                            } else if let Some(e) = &d.error {
                                ui.add(egui::Label::new(egui::RichText::new(e).color(p.accent)).wrap());
                                if ui.link("Try again").clicked() {
                                    acts.push(Act::RetryDownload(d.id));
                                }
                            } else {
                                ui.add_space(4.0);
                                // a thin track that fills (egui's bar is a dot at 0%)
                                let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 4.0), Sense::hover());
                                ui.painter().rect_filled(bar, 2.0, p.line);
                                if d.progress > 0.0 {
                                    let w = (bar.width() * d.progress.min(1.0)).max(4.0);
                                    ui.painter().rect_filled(Rect::from_min_size(bar.min, vec2(w, bar.height())), 2.0, p.accent);
                                }
                                ui.horizontal(|ui| {
                                    let text = match (d.converting, d.progress > 0.0) {
                                        (true, _) => "Converting…".to_string(),
                                        (_, false) => "Starting…".to_string(),
                                        _ if d.speed.is_empty() => format!("{:.0}%", d.progress * 100.0),
                                        _ => format!("{:.0}% • {}", d.progress * 100.0, d.speed),
                                    };
                                    ui.label(egui::RichText::new(text).color(p.dim));
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        if ui.link("Cancel").clicked() {
                                            acts.push(Act::CancelDownload(d.id));
                                        }
                                    });
                                });
                            }
                        });
                    });
                });
                ui.add_space(8.0);
            }
            if !files.is_empty() {
                ui.add_space(10.0);
                ui.label(egui::RichText::new("In your folder").font(bold(17.0)).color(p.text));
                ui.add_space(6.0);
                for f in files.iter() {
                    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 62.0), Sense::click());
                    if !ui.is_rect_visible(r) {
                        continue;
                    }
                    if resp.hovered() {
                        ui.painter().rect_filled(r, 8.0, p.hover);
                    }
                    let audio = matches!(f.ext.as_str(), "mp3" | "m4a" | "opus" | "ogg" | "wav" | "flac");
                    // (our downloads know their video, so they get its picture and plain title)
                    let v = Video::from_file(&f.path);
                    let th = Rect::from_min_size(r.min + vec2(8.0, 6.0), vec2(89.0, 50.0));
                    let tex = if v.on_youtube() { self.images.get(&v.thumb_url(), 480) } else { None };
                    match tex {
                        Some(t) => egui::Image::new(&t).corner_radius(6).paint_at(ui, th),
                        None => {
                            ui.painter().rect_filled(th, 6.0, p.surface);
                            ui.painter().text(th.center(), Align2::CENTER_CENTER, if audio { icon::AUDIO } else { icon::PLAY }, icon_font(16.0), p.dim);
                        }
                    }
                    let (tx, tw) = (th.right() + 14.0, r.width() - 210.0);
                    let g = bidi::galley(ui.painter(), &v.title, bold(14.5), p.text, tw, 1);
                    ui.painter().galley(pos2(bidi::draw_x(&g, tx, tx + tw), r.top() + 11.0), g, p.text);
                    let meta = format!("{} • {} • {}", f.ext.to_uppercase(), human_size(f.size), f.when);
                    ui.painter().text(pos2(tx, r.top() + 34.0), Align2::LEFT_TOP, meta, font(12.5), p.dim);
                    let sr = Rect::from_center_size(pos2(r.right() - 24.0, r.center().y), vec2(36.0, 36.0));
                    let or = sr.translate(vec2(-40.0, 0.0));
                    if icon_button(ui, sr, icon::FOLDER, 15.0, p, "Show in folder").clicked() {
                        tools::show_in_folder(&f.path);
                    } else if icon_button(ui, or, icon::EXPAND, 15.0, p, "Open in your default player").clicked() {
                        let _ = open::that(&f.path);
                    } else if resp.clicked() {
                        acts.push(Act::Play(Video::from_file(&f.path), None, None));
                    }
                }
            }
        });
        if clear {
            self.downloads.retain(|d| d.done.is_none() && d.error.is_none());
        }
    }

    // ------------------------------------------------------------------ settings

    fn settings_page(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let p = self.pal;
        let before = serde_json::to_string(&self.settings).unwrap_or_default();
        let sections = ["Playback", "Speed controller", "SponsorBlock", "Dislikes & DeArrow", "Unhook", "Downloads & app", "Your YouTube account"];
        let (signed_in, signing_in, browser) = (self.signed_in, self.signing_in, crate::auth::browser());
        let identities = self.identities.clone();
        let r = ui.max_rect();
        let nav = Rect::from_min_size(r.min + vec2(16.0, 20.0), vec2(200.0, r.height() - 20.0));
        let body = Rect::from_min_max(pos2(nav.right() + 24.0, r.top()), r.max);
        {
            let mut c = ui.new_child(egui::UiBuilder::new().max_rect(nav));
            c.label(egui::RichText::new("Settings").font(bold(24.0)).color(p.text));
            c.add_space(12.0);
            for (i, s) in sections.iter().enumerate() {
                let on = self.settings_section == i;
                let (rr, resp) = c.allocate_exact_size(vec2(nav.width(), 38.0), Sense::click());
                if on || resp.hovered() {
                    c.painter().rect_filled(rr, 10.0, if on { p.surface } else { p.hover });
                }
                c.painter().text(pos2(rr.left() + 14.0, rr.center().y), Align2::LEFT_CENTER, *s, if on { bold(14.0) } else { font(14.0) }, p.text);
                if resp.clicked() {
                    self.settings_section = i;
                }
            }
        }
        let mut c = ui.new_child(egui::UiBuilder::new().max_rect(body));
        egui::ScrollArea::vertical().id_salt(("settings", self.settings_section)).auto_shrink([false, false]).show(&mut c, |ui| {
            ui.set_max_width(720.0f32.min(body.width() - 30.0));
            ui.add_space(24.0);
            ui.spacing_mut().item_spacing.y = 10.0;
            let s = &mut self.settings;
            let heading = |ui: &mut Ui, t: &str, sub: &str| {
                ui.label(egui::RichText::new(t).font(bold(20.0)).color(p.text));
                if !sub.is_empty() {
                    ui.label(egui::RichText::new(sub).color(p.dim));
                }
                ui.add_space(6.0);
            };
            match self.settings_section {
                0 => {
                    heading(ui, "Playback", "Like Enhancer for YouTube and Improve YouTube.");
                    ui.horizontal(|ui| {
                        ui.label("Highest quality");
                        egui::ComboBox::from_id_salt("q").selected_text(quality_label(s.quality)).show_ui(ui, |ui| {
                            for q in [0, 2160, 1440, 1080, 720, 480, 360, 240, 144] {
                                ui.selectable_value(&mut s.quality, q, quality_label(q));
                            }
                        });
                    });
                    ui.horizontal(|ui| {
                        ui.label("Video codec");
                        egui::ComboBox::from_id_salt("codec")
                            .selected_text(match s.codec {
                                Codec::Any => "Any (best quality)",
                                Codec::NoAv1 => "VP9 or H.264 (no AV1)",
                                Codec::H264 => "H.264 only (lightest)",
                            })
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut s.codec, Codec::Any, "Any (best quality)");
                                ui.selectable_value(&mut s.codec, Codec::NoAv1, "VP9 or H.264 (no AV1)");
                                ui.selectable_value(&mut s.codec, Codec::H264, "H.264 only (lightest)");
                            });
                    });
                    ui.checkbox(&mut s.audio_only, "Audio only (no video stream; saves bandwidth)");
                    ui.checkbox(&mut s.hwdec, "Hardware video decoding (GPU)");
                    ui.checkbox(&mut s.normalize_volume, "Even out loudness: turn loud videos down, like YouTube does");
                    ui.checkbox(&mut s.resume, "Resume videos where you left off");
                    ui.checkbox(&mut s.autoplay, "Autoplay the next related video");
                    ui.checkbox(&mut s.loop_video, "Loop videos");
                    ui.checkbox(&mut s.captions, "Show captions when available");
                    ui.checkbox(&mut s.wheel_volume, "Mouse wheel over the video changes volume");
                    ui.checkbox(&mut s.miniplayer, "Keep playing in a mini player when you browse");
                    ui.checkbox(&mut s.shrink_video, "Shrink the video while you read the comments");
                    ui.checkbox(&mut s.theater, "Theater mode (wide player, press T)");
                    ui.horizontal(|ui| {
                        ui.label("Volume");
                        ui.add(egui::Slider::new(&mut s.volume, 0.0..=100.0).fixed_decimals(0).suffix("%"));
                    });
                    ui.add_space(10.0);
                    ui.label(egui::RichText::new("Appearance").font(bold(16.0)).color(p.text));
                    ui.horizontal(|ui| {
                        for (t, label) in [(ThemePref::Dark, "Dark"), (ThemePref::Light, "Light"), (ThemePref::System, "Same as Windows")] {
                            if ui.selectable_label(s.theme == t, label).clicked() {
                                acts.push(Act::Theme(t));
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label("Zoom");
                        if ui.button("  -  ").clicked() {
                            s.zoom = crate::store::zoom_step(s.zoom, false);
                        }
                        ui.label(format!("{:.0}%", s.zoom * 100.0));
                        if ui.button("  +  ").clicked() {
                            s.zoom = crate::store::zoom_step(s.zoom, true);
                        }
                        if s.zoom != 1.0 && ui.button("Reset").clicked() {
                            s.zoom = 1.0;
                        }
                    });
                    ui.checkbox(&mut s.ambient, "Ambient mode: the video's colors glow around the player");
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("Drag the sidebar's items to reorder them.").color(p.dim));
                        if !s.nav_order.is_empty() && ui.button("Reset order").clicked() {
                            s.nav_order.clear();
                        }
                    });
                    ui.add_space(10.0);
                    ui.label(egui::RichText::new("Keyboard").font(bold(16.0)).color(p.text));
                    for (k, d) in SHORTCUTS {
                        shortcut_row(ui, p, k, d, 260.0);
                    }
                }
                1 => {
                    heading(ui, "Video Speed Controller", "Same keys as the extension. When it isn't 1×, the speed shows in the top-left corner of the video.");
                    ui.checkbox(&mut s.speed_overlay, "Show the speed on the video (V toggles)");
                    ui.checkbox(&mut s.remember_speed, "Remember the last speed");
                    ui.horizontal(|ui| {
                        ui.label("Default speed");
                        ui.add(egui::Slider::new(&mut s.default_speed, 0.25..=4.0).step_by(0.05).suffix("×"));
                    });
                    ui.horizontal(|ui| {
                        ui.label("S / D change speed by");
                        ui.add(egui::Slider::new(&mut s.speed_step, 0.05..=0.5).step_by(0.05));
                    });
                    ui.horizontal(|ui| {
                        ui.label("G toggles to");
                        ui.add(egui::Slider::new(&mut s.preferred_speed, 0.5..=4.0).step_by(0.05).suffix("×"));
                    });
                    ui.horizontal(|ui| {
                        ui.label("Z / X rewind / advance");
                        ui.add(egui::Slider::new(&mut s.seek_step, 1.0..=60.0).step_by(1.0).suffix(" s"));
                    });
                    ui.add_space(6.0);
                    for (k, d) in [("S", "slower"), ("D", "faster"), ("R", "reset to 1× (again: back)"), ("G", "preferred speed"), ("Z / X", "rewind / advance"), ("Shift+< / >", "−/+ 0.25×"), ("V", "show / hide speed")] {
                        ui.horizontal(|ui| {
                            ui.add_sized(vec2(120.0, 18.0), egui::Label::new(egui::RichText::new(k).font(bold(13.5)).color(p.text)));
                            ui.label(egui::RichText::new(d).color(p.dim));
                        });
                    }
                }
                2 => {
                    heading(ui, "SponsorBlock", "Skips sponsors and other annoying parts, using segments submitted by the community (sponsor.ajay.app). Segments are colored on the seek bar.");
                    ui.checkbox(&mut s.sponsorblock, "Use SponsorBlock");
                    ui.add_enabled_ui(s.sponsorblock, |ui| {
                        egui::Grid::new("sb").num_columns(2).spacing(vec2(16.0, 10.0)).show(ui, |ui| {
                            for c in Category::ALL {
                                let col = theme::hex(c.color());
                                ui.horizontal(|ui| {
                                    let (rr, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
                                    ui.painter().rect_filled(rr, 3.0, col);
                                    ui.label(c.label());
                                });
                                let cur = s.sb.get(&c).copied().unwrap_or(c.default_action());
                                let mut v = cur;
                                egui::ComboBox::from_id_salt(("sb", c.key()))
                                    .selected_text(match v {
                                        SegAction::Skip => "Skip automatically",
                                        SegAction::Show => "Show in seek bar",
                                        SegAction::Off => "Off",
                                    })
                                    .show_ui(ui, |ui| {
                                        if c != Category::Highlight {
                                            ui.selectable_value(&mut v, SegAction::Skip, "Skip automatically");
                                        }
                                        ui.selectable_value(&mut v, SegAction::Show, "Show in seek bar");
                                        ui.selectable_value(&mut v, SegAction::Off, "Off");
                                    });
                                if v != cur {
                                    s.sb.insert(c, v);
                                }
                                ui.end_row();
                            }
                        });
                    });
                }
                3 => {
                    heading(ui, "Return YouTube Dislike", "Shows dislike counts again, from returnyoutubedislike.com.");
                    ui.checkbox(&mut s.dislikes, "Show dislikes and the like/dislike ratio bar");
                    ui.add_space(16.0);
                    heading(ui, "DeArrow", "Replaces clickbait titles and thumbnails with community-submitted ones (dearrow.ajay.app). Hover a title on the watch page to see the original.");
                    ui.checkbox(&mut s.dearrow_titles, "Better titles");
                    ui.horizontal(|ui| {
                        use crate::store::TitleFormat;
                        ui.label("Capitalize titles");
                        let name = |f: TitleFormat| match f {
                            TitleFormat::TitleCase => "Title Case",
                            TitleFormat::SentenceCase => "Sentence case",
                            TitleFormat::Off => "As written",
                        };
                        egui::ComboBox::from_id_salt("titlefmt").selected_text(name(s.title_format)).show_ui(ui, |ui| {
                            for f in [TitleFormat::TitleCase, TitleFormat::SentenceCase, TitleFormat::Off] {
                                ui.selectable_value(&mut s.title_format, f, name(f));
                            }
                        });
                    });
                    ui.checkbox(&mut s.dearrow_thumbs, "Better thumbnails");
                    ui.add_enabled_ui(s.dearrow_thumbs, |ui| {
                        ui.checkbox(&mut s.dearrow_frames, "No thumbnail submitted: show a frame from the video");
                    });
                    ui.add_space(16.0);
                    heading(ui, "uBlock Origin", "Nothing to set: ads are never loaded. Videos stream straight from YouTube's video servers without the ad player, and promoted results are dropped from search.");
                }
                4 => {
                    heading(ui, "Unhook", "Hide the distracting parts of YouTube.");
                    ui.checkbox(&mut s.hide_home, "Hide the home feed");
                    ui.checkbox(&mut s.hide_related, "Hide related videos next to the player");
                    ui.checkbox(&mut s.hide_comments, "Hide comments");
                    ui.checkbox(&mut s.hide_description, "Collapse the description");
                    ui.checkbox(&mut s.hide_shorts, "Hide Shorts");
                    ui.checkbox(&mut s.hide_mixes, "Hide mixes");
                    ui.checkbox(&mut s.hide_live, "Hide live streams");
                    ui.checkbox(&mut s.hide_end_suggestions, "Never autoplay at the end of a video");
                    ui.checkbox(&mut s.hide_watched, "Hide watched videos in the subscription feed");
                }
                6 => {
                    heading(ui, "Your YouTube account", "Optional. Signed in, Home shows the recommendations youtube.com shows you, \"Up next\" is YouTube's pick for you, and what you watch here goes into your YouTube history so your recommendations keep getting better.");
                    if signed_in {
                        let shown = match browser.as_str() {
                            "chrome" => "Chrome",
                            "edge" => "Edge",
                            "brave" => "Brave",
                            "firefox" => "Firefox",
                            _ => "browser",
                        };
                        ui.label(egui::RichText::new(format!("{}  Signed in with your {shown} cookies", icon::CHECK)).font(bold(15.0)).color(p.text));
                        ui.checkbox(&mut s.yt_history, "Add videos I watch here to my YouTube watch history");
                        ui.horizontal(|ui| {
                            if ui.button("Sign out").clicked() {
                                acts.push(Act::SignOut);
                            }
                            if ui.button(format!("{}  Refresh sign-in", icon::REFRESH)).clicked() {
                                let b: &'static str = if browser == "chrome" { "chrome" } else if browser == "edge" { "edge" } else if browser == "brave" { "brave" } else { "firefox" };
                                acts.push(Act::SignIn(b));
                            }
                        });
                        if identities.len() > 1 {
                            ui.add_space(10.0);
                            ui.label(egui::RichText::new("Channel").font(bold(15.0)).color(p.text));
                            channel_choices(ui, &identities, acts);
                        }
                    } else {
                        sign_in_buttons(ui, p, signing_in, acts);
                    }
                    ui.add_space(10.0);
                    ui.label(egui::RichText::new("How it works: the browser's YouTube cookies are copied into this app's data folder and are only ever sent to youtube.com. Your password stays in the browser. Signing out deletes the cookies.").font(font(12.5)).color(p.dim));
                }
                _ => {
                    heading(ui, "Downloads", "");
                    ui.horizontal(|ui| {
                        ui.label("Save downloads to");
                        bidi::text_edit(ui, &mut s.download_dir, font(14.0), false, "download-dir", |t| t.hint_text(tools::downloads_dir().display().to_string()).desired_width(380.0));
                    });
                    let shots_hint = s.screenshots().display().to_string();
                    ui.horizontal(|ui| {
                        ui.label("Save screenshots to");
                        bidi::text_edit(ui, &mut s.screenshot_dir, font(14.0), false, "screenshot-dir", |t| t.hint_text(shots_hint).desired_width(380.0));
                    });
                    ui.add_space(16.0);
                    heading(ui, "Helper programs", "The player and downloader use these. Keep yt-dlp up to date if videos stop playing:  winget upgrade yt-dlp.yt-dlp");
                    let row = |ui: &mut Ui, name: &str, path: Option<String>| {
                        ui.horizontal(|ui| {
                            ui.add_sized(vec2(80.0, 18.0), egui::Label::new(egui::RichText::new(name).font(bold(13.5))));
                            match path {
                                Some(pth) => ui.label(egui::RichText::new(pth).color(p.dim)),
                                None => ui.label(egui::RichText::new("not found").color(p.accent)),
                            };
                        });
                    };
                    row(ui, "mpv", tools::mpv().map(|p| p.display().to_string()));
                    row(ui, "yt-dlp", tools::ytdlp().map(|p| p.display().to_string()));
                    row(ui, "ffmpeg", tools::ffmpeg_dir().map(|p| p.display().to_string()));
                    row(ui, "JS", tools::js_runtime().map(|s| s.to_string()));
                    ui.add_space(16.0);
                    heading(ui, "Your data", "");
                    ui.label(egui::RichText::new(format!("Settings, subscriptions, history and Watch later are in {}", crate::store::data_dir().display())).color(p.dim));
                    ui.horizontal(|ui| {
                        if ui.button(format!("{}  Open folder", icon::FOLDER)).clicked() {
                            let _ = open::that(crate::store::data_dir());
                        }
                        if ui.button("Clear image cache").clicked() {
                            let _ = std::fs::remove_dir_all(crate::store::cache_dir().join("img"));
                        }
                    });
                }
            }
            ui.add_space(40.0);
        });
        let after = serde_json::to_string(&self.settings).unwrap_or_default();
        if before != after {
            self.settings_dirty = true;
            self.settings_changed(&before);
        }
    }

    /// Applies settings that affect the running player or loaded lists.
    fn settings_changed(&mut self, before: &str) {
        let old: crate::store::Settings = serde_json::from_str(before).unwrap_or_default();
        let s = self.settings.clone();
        if let Some(p) = &self.player {
            if old.loop_video != s.loop_video {
                p.set("loop-file", serde_json::json!(if s.loop_video { "inf" } else { "no" }));
            }
            if old.volume != s.volume {
                p.set("volume", serde_json::json!(s.volume));
            }
            if old.speed_overlay != s.speed_overlay {
                let sp = p.snapshot(|st| st.speed);
                p.set("osd-msg1", serde_json::json!(crate::app::speed_label(s.speed_overlay, sp)));
            }
            if old.captions != s.captions {
                p.set_captions(s.captions);
            }
            if old.hwdec != s.hwdec {
                p.set("hwdec", serde_json::json!(if s.hwdec { "auto-safe" } else { "no" }));
            }
        }
        if old.sb != s.sb || old.sponsorblock != s.sponsorblock {
            if let Some(n) = &self.now {
                let acts: Vec<_> = n.segments.iter().map(|x| (x.clone(), s.sb_action(x.category))).filter(|(_, a)| *a != SegAction::Off).collect();
                if let Some(p) = &self.player {
                    p.set_segments(acts);
                }
            }
        }
        if old.ytdl_format() != s.ytdl_format() && self.now.is_some() {
            self.reload_current();
        }
        if old.always_on_top != s.always_on_top {
            self.set_on_top(s.always_on_top);
        }
    }
}

/// Your account's channels, the one you use marked; picking another switches to it.
fn channel_choices(ui: &mut Ui, channels: &[crate::yt::Me], acts: &mut Vec<Act>) {
    let current = crate::auth::page_id();
    for c in channels {
        let label = if c.handle.is_empty() { c.name.clone() } else { format!("{}  {}", bidi::isolate(&c.name), bidi::isolate(&c.handle)) };
        let on = c.page_id == current;
        if ui.radio(on, bidi::wt(ui, label)).clicked() && !on {
            acts.push(Act::SwitchChannel(c.page_id.clone()));
        }
    }
}

/// "Sign in with Firefox / Chrome / …" buttons.
pub fn sign_in_buttons(ui: &mut Ui, p: theme::Pal, busy: bool, acts: &mut Vec<Act>) {
    ui.horizontal_wrapped(|ui| {
        for (label, key) in [("Firefox", "firefox"), ("Chrome", "chrome"), ("Edge", "edge"), ("Brave", "brave")] {
            if ui.add_enabled(!busy, egui::Button::new(format!("Sign in with {label}")).min_size(vec2(0.0, 34.0))).clicked() {
                acts.push(Act::SignIn(key));
            }
        }
        if busy {
            ui.spinner();
        }
    });
    ui.label(egui::RichText::new(if busy { "If a sign-in window opened, sign in to YouTube there. It closes by itself when done." } else { "Firefox: be signed in to YouTube there already. Chrome, Edge and Brave open a window where you sign in once." }).font(font(12.5)).color(p.dim));
}

enum PageRef<'a> {
    Search(&'a mut SearchPage),
    Channel(&'a mut ChannelPage),
    Playlist(&'a mut PlaylistPage),
}

pub struct MediaFile {
    pub path: std::path::PathBuf,
    pub ext: String,
    pub size: u64,
    pub when: String,
}

/// Audio and video files in the download folder, newest first (re-read every few seconds).
fn folder_media(dir: &std::path::Path) -> std::sync::Arc<Vec<MediaFile>> {
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant, SystemTime};
    static CACHE: Mutex<Option<(Instant, std::path::PathBuf, Arc<Vec<MediaFile>>)>> = Mutex::new(None);
    let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, d, files)) = c.as_ref() {
        if d == dir && at.elapsed() < Duration::from_secs(4) {
            return files.clone();
        }
    }
    let media = |e: std::fs::DirEntry| {
        let path = e.path();
        let ext = path.extension()?.to_str()?.to_lowercase();
        if !matches!(ext.as_str(), "mp3" | "m4a" | "opus" | "ogg" | "wav" | "flac" | "mp4" | "webm" | "mkv" | "mov") {
            return None;
        }
        let md = e.metadata().ok()?;
        let modified = md.modified().ok()?;
        let when = chrono::DateTime::<chrono::Local>::from(modified).format("%b %-d, %Y").to_string();
        Some((modified, MediaFile { path, ext, size: md.len(), when }))
    };
    let mut files: Vec<(SystemTime, MediaFile)> = std::fs::read_dir(dir).into_iter().flatten().flatten().filter_map(media).collect();
    // (up to 0.1.14 the app saved here, even when Windows' Downloads folder was somewhere else)
    let old = std::env::var_os("USERPROFILE").map(|p| std::path::PathBuf::from(p).join("Downloads"));
    if let Some(old) = old.filter(|o| o != dir && dir == tools::downloads_dir()) {
        let ours = std::fs::read_dir(old).into_iter().flatten().flatten().filter(|e| Video::from_file(&e.path()).on_youtube());
        files.extend(ours.filter_map(media));
    }
    files.sort_by(|a, b| b.0.cmp(&a.0));
    let files: Arc<Vec<MediaFile>> = Arc::new(files.into_iter().take(300).map(|(_, f)| f).collect());
    *c = Some((Instant::now(), dir.to_path_buf(), files.clone()));
    files
}

/// A long list's rows, drawn only on screen or near it: the others just take the room they
/// took when last drawn (or what the others take, before then). `row` draws row `i`. True
/// when one of the last `tail + 1` rows was drawn (time to load more).
fn lazy_rows(ui: &mut Ui, key: Id, n: usize, tail: usize, mut row: impl FnMut(&mut Ui, usize)) -> bool {
    let near = ui.clip_rect().expand2(vec2(0.0, 400.0));
    let mut heights: Vec<f32> = ui.data(|d| d.get_temp(key)).unwrap_or_default();
    heights.resize(n, 0.0);
    let mut guess = heights.iter().copied().find(|h| *h > 0.0);
    let mut end = false;
    for i in 0..n {
        let top = ui.cursor().top();
        let h = if heights[i] > 0.0 { Some(heights[i]) } else { guess };
        if let Some(h) = h.filter(|h| top + h < near.top() || top > near.bottom()) {
            ui.add_space(h);
            continue;
        }
        // (an id of its own: the rows skipped before it don't change what egui calls it)
        ui.push_id(i, |ui| row(ui, i));
        heights[i] = ui.cursor().top() - top;
        guess = Some(heights[i]);
        end |= i + tail + 1 >= n;
    }
    ui.data_mut(|d| d.insert_temp(key, heights));
    end
}

fn human_size(b: u64) -> String {
    match b {
        b if b >= 1 << 30 => format!("{:.1} GB", b as f64 / (1u64 << 30) as f64),
        b if b >= 1 << 20 => format!("{:.0} MB", b as f64 / (1u64 << 20) as f64),
        b => format!("{} KB", (b / 1024).max(1)),
    }
}

/// YouTube's "Scheduled for 12/10/26, 3:30 PM" / "Premieres 12/10/26, 3:30 PM" as
/// "Starts today at 3:30 PM" (or tomorrow, a weekday, or a short date).
fn friendly_schedule(s: &str) -> Option<String> {
    friendly_schedule_on(s, chrono::Local::now().date_naive())
}

fn friendly_schedule_on(s: &str, today: chrono::NaiveDate) -> Option<String> {
    let s: String = s.chars().map(|c| if c.is_whitespace() { ' ' } else { c }).collect();
    let (verb, rest) = if let Some(r) = s.strip_prefix("Scheduled for ") {
        ("Starts", r)
    } else if let Some(r) = s.strip_prefix("Premieres ") {
        ("Premieres", r)
    } else {
        return None;
    };
    let rest = rest.trim().to_uppercase();
    let t = ["%m/%d/%y, %I:%M %p", "%m/%d/%y, %I:%M%p"].iter().find_map(|f| chrono::NaiveDateTime::parse_from_str(&rest, f).ok())?;
    let days = (t.date() - today).num_days();
    let day = match days {
        0 => "today".to_string(),
        1 => "tomorrow".to_string(),
        2..=6 => t.format("%A").to_string(),
        _ => t.format("%b %-d").to_string(),
    };
    Some(format!("{verb} {day} at {}", t.format("%-I:%M %p")))
}

#[cfg(test)]
mod schedule_tests {
    use super::friendly_schedule_on;
    #[test]
    fn days() {
        let d = |y, m, d| chrono::NaiveDate::from_ymd_opt(y, m, d).unwrap();
        let today = d(2026, 1, 1);
        assert_eq!(super::day_label(today, today), "Today");
        assert_eq!(super::day_label(d(2025, 12, 31), today), "Yesterday");
        assert_eq!(super::day_label(d(2025, 12, 30), today), "Tuesday, December 30, 2025");
        assert_eq!(super::day_label(d(2026, 3, 2), d(2026, 5, 1)), "Monday, March 2");
    }

    #[test]
    fn schedule_lines() {
        let today = chrono::NaiveDate::from_ymd_opt(2026, 12, 10).unwrap();
        assert_eq!(friendly_schedule_on("Scheduled for 12/10/26, 3:30\u{202f}PM", today).as_deref(), Some("Starts today at 3:30 PM"));
        assert_eq!(friendly_schedule_on("Scheduled for 12/11/26, 8:00 AM", today).as_deref(), Some("Starts tomorrow at 8:00 AM"));
        assert_eq!(friendly_schedule_on("Premieres 12/14/26, 10:05 PM", today).as_deref(), Some("Premieres Monday at 10:05 PM"));
        assert_eq!(friendly_schedule_on("Scheduled for 1/2/27, 9:00 AM", today).as_deref(), Some("Starts Jan 2 at 9:00 AM"));
        assert_eq!(friendly_schedule_on("Streamed 2 days ago", today), None);
    }
}

/// The scrolling list of a drop-down panel, below what's in the panel already: with it the
/// panel takes up to 70% of the window's height, and 800 points at most.
fn panel_list(ui: &Ui) -> egui::ScrollArea {
    let panel = (ui.ctx().content_rect().height() * 0.7).min(800.0);
    let used = ui.cursor().top() - ui.min_rect().top() + ui.spacing().menu_margin.sum().y;
    let room = (panel - used).max(64.0);
    // (as tall as it needs to be: a panel only has room for what it showed the last frame, so a
    // list that comes after a spinner would stay as short as that)
    egui::ScrollArea::vertical().max_height(room).min_scrolled_height(room)
}

fn videos_empty_hint(app: &App) -> bool {
    app.feed.videos.is_empty() && app.feed_progress.is_some()
}

fn page_salt(p: &Page) -> String {
    match p {
        Page::Search(s) => format!("s{}", s.query),
        Page::Channel(c) => format!("c{}", c.id),
        Page::Playlist(c) => format!("p{}", c.id),
        _ => String::new(),
    }
}

/// One line of user text (channel names…) at `pos`, left-aligned, in the right order even
/// when it's Hebrew or Arabic. Returns the drawn rect.
pub fn line_at(ui: &Ui, pos: egui::Pos2, text: &str, font: egui::FontId, color: Color32, max_w: f32) -> Rect {
    let g = bidi::galley(ui.painter(), text, font, color, max_w, 1);
    let size = g.size();
    let x = if g.job.halign == egui::Align::RIGHT { pos.x + size.x } else { pos.x };
    ui.painter().galley(pos2(x, pos.y), g, color);
    Rect::from_min_size(pos, size)
}

pub fn quality_label(q: u32) -> String {
    match q {
        0 => "Best available".into(),
        2160 => "2160p (4K)".into(),
        1440 => "1440p".into(),
        q => format!("{q}p"),
    }
}

fn list_page(ui: &mut Ui, salt: &str, f: impl FnOnce(&mut Ui)) {
    wide_page(ui, salt, 1000.0, f)
}

/// A page's column, up to `max_w` wide (a grid can take the whole window).
fn wide_page(ui: &mut Ui, salt: &str, max_w: f32, f: impl FnOnce(&mut Ui)) {
    egui::ScrollArea::vertical().id_salt(salt).auto_shrink([false, false]).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.add_space(28.0);
            ui.vertical(|ui| {
                ui.set_width((ui.available_width() - 28.0).min(max_w));
                ui.add_space(20.0);
                f(ui);
                ui.add_space(30.0);
            });
        });
    });
}

/// Every shortcut: " / " and " or " separate the keys.
const SHORTCUTS: &[(&str, &str)] = &[
    ("Space / K", "play / pause"),
    ("J / L", "back / forward 10 s"),
    ("← / →", "back / forward 5 s"),
    ("↑ / ↓", "volume (Shorts: previous / next)"),
    ("M", "mute"),
    ("F / double-click", "full screen"),
    ("T", "theater mode"),
    ("I", "mini player"),
    ("P", "pop-out player"),
    ("C", "captions"),
    ("0 – 9", "jump to 0 – 90 %"),
    (", / .", "previous / next frame (paused)"),
    ("Shift+N", "next video"),
    ("Shift+P", "previous video"),
    ("S / D", "slower / faster"),
    ("R", "normal speed, and back"),
    ("G", "your preferred speed"),
    ("/ or Ctrl+L or Ctrl+K", "search"),
    ("Alt+← / Backspace", "back (or the mouse's back button)"),
    ("Middle-click", "scroll by moving the mouse"),
    ("Page Up / Page Down", "scroll the page"),
    ("Ctrl+Plus / Ctrl+Minus", "zoom (or Ctrl+wheel)"),
    ("Ctrl+0", "normal zoom"),
    ("Ctrl+,", "settings"),
    ("? or F1", "these shortcuts"),
];

/// Keys as keycaps in a column of their own (at least `col_w` wide), and what they do.
fn shortcut_row(ui: &mut Ui, p: theme::Pal, keys: &str, what: &str, col_w: f32) {
    ui.horizontal(|ui| {
        let caps: Vec<_> = keys.split(" / ").flat_map(|x| x.split(" or ")).map(|k| ui.painter().layout_no_wrap(k.to_string(), bold(12.5), p.text)).collect();
        let slash = ui.painter().layout_no_wrap("/".into(), font(12.5), p.dim);
        let w: f32 = caps.iter().map(|g| g.size().x + 14.0).sum::<f32>() + (caps.len() as f32 - 1.0) * (slash.size().x + 8.0);
        let (col, _) = ui.allocate_exact_size(vec2(w.max(col_w), 26.0), Sense::hover());
        let mut x = col.left();
        for (i, g) in caps.into_iter().enumerate() {
            if i > 0 {
                ui.painter().galley(pos2(x + 4.0, col.center().y - slash.size().y / 2.0), slash.clone(), p.dim);
                x += slash.size().x + 8.0;
            }
            let kr = Rect::from_min_size(pos2(x, col.center().y - 11.0), vec2(g.size().x + 14.0, 22.0));
            ui.painter().rect(kr, 5.0, p.surface, Stroke::new(1.0, p.line), StrokeKind::Inside);
            ui.painter().galley(pos2(kr.left() + 7.0, kr.center().y - g.size().y / 2.0), g, p.text);
            x = kr.right();
        }
        ui.label(egui::RichText::new(what).color(p.dim));
    });
}

/// The whole title in a tooltip, when it was cut short.
fn full_title(ui: &Ui, r: Rect, g: &egui::Galley, title: &str, id: Id) {
    if ui.rect_contains_pointer(r) && bidi::is_cut(g, title) {
        ui.interact(r, id.with("title"), Sense::hover()).tip(title);
    }
}

fn plural(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

/// "Today", "Yesterday", "Monday, March 2" (with the year, when it's another one).
fn day_label(d: chrono::NaiveDate, today: chrono::NaiveDate) -> String {
    use chrono::Datelike;
    match (today - d).num_days() {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        _ if d.year() == today.year() => d.format("%A, %B %-d").to_string(),
        _ => d.format("%A, %B %-d, %Y").to_string(),
    }
}

/// Something didn't load: what and why, with a button to try again (true when clicked).
fn failed_note(ui: &mut Ui, p: theme::Pal, ic: &str, title: &str, why: &str) -> bool {
    centered_note(ui, p, ic, title, why);
    ui.add_space(14.0);
    ui.vertical_centered(|ui| ui.add(egui::Button::new(format!("{}  Try again", icon::REFRESH)).min_size(vec2(120.0, 36.0))).clicked()).inner
}

pub fn centered_note(ui: &mut Ui, p: theme::Pal, ic: &str, title: &str, body: &str) {
    ui.add_space(100.0);
    ui.vertical_centered(|ui| {
        ui.label(egui::RichText::new(ic).font(icon_font(40.0)).color(p.dim));
        ui.add_space(10.0);
        bidi::label(ui, egui::RichText::new(title).font(bold(20.0)).color(p.text));
        ui.add_space(4.0);
        ui.set_max_width(520.0);
        bidi::label(ui, egui::RichText::new(body).color(p.dim));
    });
}

pub fn icon_button(ui: &mut Ui, r: Rect, ic: &str, size: f32, p: theme::Pal, tip: &str) -> egui::Response {
    let resp = ui.interact(r, Id::new(("ib", ic, r.min.x as i32, r.min.y as i32)), Sense::click());
    let h = hover_fade(ui, resp.id, resp.hovered());
    if h > 0.0 {
        let press = if resp.is_pointer_button_down_on() { 0.9 } else { 1.0 };
        ui.painter().circle_filled(r.center(), r.width().min(r.height()) / 2.0 * press, p.hover.gamma_multiply(h));
    }
    ui.painter().text(r.center(), Align2::CENTER_CENTER, ic, icon_font(size), p.text);
    if tip.is_empty() { resp } else { resp.tip(tip) }
}

/// YouTube's Subscribe button. Once subscribed, "Subscribed" opens a menu with Unsubscribe (so
/// a stray click doesn't unsubscribe). Some(true): subscribe, Some(false): unsubscribe.
pub fn subscribe_button(ui: &mut Ui, at: egui::Pos2, h: f32, subbed: bool, p: theme::Pal) -> (Rect, Option<bool>) {
    let r = Rect::from_min_size(at, vec2(subscribe_w(subbed), h));
    if !subbed {
        return (r, pill(ui, r, "Subscribe", true, p).clicked().then_some(true));
    }
    let resp = pill(ui, r, &format!("{}  Subscribed  {}", icon::BELL, icon::DOWN), false, p);
    let mut out = None;
    egui::Popup::menu(&resp).show(|ui| {
        ui.set_min_width(180.0);
        if ui.button(format!("{}   Unsubscribe", icon::CLOSE)).clicked() {
            out = Some(false);
        }
    });
    (r, out)
}

pub fn subscribe_w(subbed: bool) -> f32 {
    if subbed { 150.0 } else { 104.0 }
}

pub fn pill(ui: &mut Ui, r: Rect, label: &str, strong: bool, p: theme::Pal) -> egui::Response {
    let resp = ui.interact(r, Id::new(("pill", label, r.min.x as i32, r.min.y as i32)), Sense::click());
    let (bg, fg) = if strong { (p.chip_on, p.chip_on_text) } else { (p.surface, p.text) };
    let h = hover_fade(ui, resp.id, resp.hovered());
    let bg = bg.gamma_multiply(1.0 - 0.15 * h);
    ui.painter().rect_filled(r, r.height() / 2.0, bg);
    ui.painter().text(r.center(), Align2::CENTER_CENTER, label, bold(14.0), fg);
    resp
}

pub fn chip(ui: &mut Ui, label: &str, on: bool, p: theme::Pal) -> egui::Response {
    let g = ui.painter().layout_no_wrap(label.to_string(), bold(14.0), p.text);
    let (r, resp) = ui.allocate_exact_size(vec2(g.size().x + 24.0, 32.0), Sense::click());
    let h = hover_fade(ui, resp.id, resp.hovered());
    let sel = ui.ctx().animate_bool_with_time_and_easing(resp.id.with("on"), on, 0.16, egui::emath::easing::cubic_out);
    let bg = lerp_color(lerp_color(p.surface, p.line, h), p.chip_on, sel);
    let fg = lerp_color(p.text, p.chip_on_text, sel);
    ui.painter().rect_filled(r, 8.0, bg);
    ui.painter().text(r.center(), Align2::CENTER_CENTER, label, bold(14.0), fg);
    resp
}

/// A row of chips that scrolls sideways, with arrow buttons at the ends while there's more
/// that way (YouTube's chip bar). Returns the chip clicked.
pub fn chip_bar(ui: &mut Ui, salt: &str, labels: &[&str], on: usize, p: theme::Pal) -> Option<usize> {
    let id = Id::new(("chip-bar", salt));
    let (anim_key, edge_key) = (id.with("anim"), id.with("edges"));
    // an arrow's scroll, eased: (from, to, started)
    let anim: Option<(f32, f32, f64)> = ui.data(|d| d.get_temp(anim_key));
    // which arrows showed last frame: the chips stop short of them
    let (was_left, was_right): (bool, bool) = ui.data(|d| d.get_temp(edge_key)).unwrap_or_default();
    let now = ui.input(|i| i.time);
    let mut area = egui::ScrollArea::horizontal().id_salt(id).scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden).max_width(ui.available_width());
    if let Some((from, to, start)) = anim {
        let t = ((now - start) / 0.3).clamp(0.0, 1.0) as f32;
        area = area.horizontal_scroll_offset(from + (to - from) * egui::emath::easing::cubic_out(t));
        if t < 1.0 {
            ui.ctx().request_repaint();
        } else {
            ui.data_mut(|d| d.remove_temp::<(f32, f32, f64)>(anim_key));
        }
    }
    let mut clicked = None;
    let full = ui.available_rect_before_wrap();
    let out = ui.scope(|ui| {
        let mut clip = ui.clip_rect();
        if was_left {
            clip.min.x = clip.min.x.max(full.left() + 44.0);
        }
        if was_right {
            clip.max.x = clip.max.x.min(full.right() - 44.0);
        }
        ui.set_clip_rect(clip);
        area.show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                for (i, l) in labels.iter().enumerate() {
                    if chip(ui, l, i == on, p).clicked() {
                        clicked = Some(i);
                    }
                }
            });
        })
    }).inner;
    let x = out.state.offset().x;
    let max = (out.content_size.x - out.inner_rect.width()).max(0.0);
    let r = out.inner_rect;
    let step = (r.width() * 0.7).max(120.0);
    let edges = (x > 1.0, x < max - 1.0);
    if edges != (was_left, was_right) {
        ui.data_mut(|d| d.insert_temp(edge_key, edges));
        ui.ctx().request_repaint();
    }
    for (left, show) in [(true, edges.0), (false, edges.1)] {
        if !show {
            continue;
        }
        let cx = if left { r.left() + 18.0 } else { r.right() - 18.0 };
        let b = Rect::from_center_size(pos2(cx, r.center().y), vec2(36.0, 36.0));
        let (ic, tip) = if left { (icon::LEFT, "Back") } else { (icon::RIGHT, "More") };
        if icon_button(ui, b, ic, 14.0, p, tip).clicked() {
            let to = if left { (x - step).max(0.0) } else { (x + step).min(max) };
            ui.data_mut(|d| d.insert_temp(anim_key, (x, to, now)));
            ui.ctx().request_repaint();
        }
    }
    clicked
}

/// 0..1, easing from 0 to 1 over `secs` from when `id` started being drawn: call it each
/// frame something is shown; if it wasn't shown the frame before, it fades in again.
pub fn appear(ui: &Ui, id: Id, secs: f32) -> f32 {
    let now = ui.input(|i| i.time);
    let pass = ui.ctx().cumulative_pass_nr();
    let key = id.with("appear");
    let since = ui.data_mut(|d| {
        let e = d.get_temp_mut_or_insert_with(key, || (now, pass));
        if e.1 + 1 < pass {
            e.0 = now;
        }
        e.1 = pass;
        e.0
    });
    let t = ((now - since) as f32 / secs).clamp(0.0, 1.0);
    if t < 1.0 {
        ui.ctx().request_repaint();
    }
    1.0 - (1.0 - t).powi(3)
}

/// 0..1, easing toward 1 while `hovered` (hover highlights fade instead of blinking).
pub fn hover_fade(ui: &Ui, id: Id, hovered: bool) -> f32 {
    ui.ctx().animate_bool_with_time_and_easing(id.with("hover-fade"), hovered, 0.12, egui::emath::easing::cubic_out)
}

pub fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_premultiplied(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()), l(a.a(), b.a()))
}

/// The color of a placeholder whose content is on its way: a slow, soft pulse.
pub fn skeleton(ui: &Ui, p: theme::Pal) -> Color32 {
    let t = ui.input(|i| i.time) as f32;
    ui.ctx().request_repaint();
    lerp_color(p.surface, p.line, 0.5 + 0.5 * (t * 2.6).sin())
}

/// Placeholder rows shaped like the results on their way.
pub fn skeleton_rows(ui: &mut Ui, p: theme::Pal, thumb_w: f32, n: usize) {
    let c = skeleton(ui, p);
    for _ in 0..n {
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), thumb_w * 9.0 / 16.0 + 2.0), Sense::hover());
        let th = Rect::from_min_size(r.min, vec2(thumb_w, thumb_w * 9.0 / 16.0));
        ui.painter().rect_filled(th, 12.0, c);
        let tx = th.right() + 16.0;
        let tw = (r.right() - tx).max(40.0);
        ui.painter().rect_filled(Rect::from_min_size(pos2(tx, r.top() + 4.0), vec2(tw * 0.8, 16.0)), 6.0, c);
        ui.painter().rect_filled(Rect::from_min_size(pos2(tx, r.top() + 30.0), vec2(tw * 0.45, 12.0)), 6.0, c);
        ui.painter().rect_filled(Rect::from_min_size(pos2(tx, r.top() + 58.0), vec2(tw * 0.3, 12.0)), 6.0, c);
        ui.add_space(14.0);
    }
}

/// A placeholder card shaped like `video_card`.
fn skeleton_card(ui: &Ui, r: Rect, c: Color32) {
    let th = Rect::from_min_size(r.min, vec2(r.width(), r.width() * 9.0 / 16.0));
    ui.painter().rect_filled(th, 12.0, c);
    ui.painter().circle_filled(pos2(r.left() + 18.0, th.bottom() + 30.0), 18.0, c);
    ui.painter().rect_filled(Rect::from_min_size(pos2(r.left() + 48.0, th.bottom() + 14.0), vec2((r.width() - 60.0) * 0.9, 15.0)), 6.0, c);
    ui.painter().rect_filled(Rect::from_min_size(pos2(r.left() + 48.0, th.bottom() + 40.0), vec2((r.width() - 60.0) * 0.55, 12.0)), 6.0, c);
}

pub fn spinner(ui: &Ui, c: egui::Pos2, p: theme::Pal) {
    let t = ui.input(|i| i.time) as f32;
    let n = 8;
    for i in 0..n {
        let a = t * 6.0 + i as f32 * std::f32::consts::TAU / n as f32;
        let alpha = ((i as f32 + 1.0) / n as f32 * 255.0) as u8;
        ui.painter().circle_filled(c + vec2(a.cos(), a.sin()) * 9.0, 2.2, Color32::from_rgba_unmultiplied(p.dim.r(), p.dim.g(), p.dim.b(), alpha));
    }
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(80));
}

#[cfg(test)]
mod panel_tests {
    use super::*;

    /// The height of a drop-down panel whose list of `rows` came after a spinner, in a window
    /// `window_h` tall.
    fn panel_height(window_h: f32, rows: usize) -> f32 {
        let ctx = egui::Context::default();
        let mut h = 0.0;
        for frame in 0..40 {
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1360.0, window_h))), time: Some(frame as f64 * 0.1), ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| {
                let bell = ui.put(Rect::from_min_size(pos2(1100.0, 10.0), vec2(38.0, 38.0)), egui::Button::new("bell"));
                let shown = egui::Popup::menu(&bell).open(true).show(|ui| {
                    ui.set_width(420.0);
                    ui.label("Notifications");
                    ui.separator();
                    if frame < 10 {
                        ui.spinner();
                        return;
                    }
                    panel_list(ui).show(ui, |ui| {
                        for _ in 0..rows {
                            ui.allocate_exact_size(vec2(400.0, 60.0), Sense::click());
                        }
                    });
                });
                h = shown.map_or(0.0, |s| s.response.rect.height());
            });
            out.textures_delta.clear();
        }
        h
    }

    #[test]
    fn a_long_list_takes_most_of_the_window() {
        for (window, want) in [(500.0, 350.0), (900.0, 630.0), (1100.0, 770.0), (2000.0, 800.0)] {
            let h = panel_height(window, 50);
            assert!((h - want).abs() <= 3.0, "{h} in a window of {window}, not {want}");
        }
        // a short one only what it needs
        let h = panel_height(1100.0, 2);
        assert!((120.0..240.0).contains(&h), "{h}");
    }
}
