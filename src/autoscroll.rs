//! Middle-button scrolling, as in browsers: click and the page follows the mouse until the next
//! click, or hold the button and drag. egui has nothing like it, so this sits between the
//! window's events and egui: while it scrolls, egui's pointer stays where the button went down
//! (so that's the area that scrolls), and the distance to the real one sets the speed.

use egui::{Color32, CursorIcon, Event, Id, Key, Modifiers, PointerButton, Pos2, Stroke, pos2, vec2};

/// This close to where it started (points), it stands still.
const DEAD: f32 = 15.0;
/// Points per second, at most.
const MAX_SPEED: f32 = 12_000.0;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    /// the button is down; `dragged` once the mouse left the dead zone
    Held { dragged: bool },
    /// clicked: goes on until the next click
    Sticky,
}

struct Active {
    mode: Mode,
    anchor: Pos2,
    /// where the mouse really is; None outside the window
    pos: Option<Pos2>,
    /// what's under the mouse has its own use for a middle click
    taken: bool,
}

#[derive(Default)]
pub struct AutoScroll {
    active: Option<Active>,
    /// the button whose press ended the scrolling: its release isn't for egui either
    swallow: Option<PointerButton>,
    /// a middle click passed on to egui: its release, for the next frame
    release: Option<Pos2>,
}

fn taken_id() -> Id {
    Id::new("middle-click-taken")
}

/// Called by a widget under the mouse that does something on a middle click: a plain click is
/// then its own, and only holding the button and dragging scrolls.
pub fn take_click(ui: &egui::Ui) {
    ui.data_mut(|d| d.insert_temp(taken_id(), true));
}

/// Down is positive, like the mouse's position (Chrome's curve).
fn speed(dy: f32) -> f32 {
    if dy.abs() <= DEAD { 0.0 } else { (0.008 * dy.abs().powf(2.2)).min(MAX_SPEED).copysign(dy) }
}

fn middle(pos: Pos2, pressed: bool) -> Event {
    Event::PointerButton { pos, button: PointerButton::Middle, pressed, modifiers: Modifiers::NONE }
}

impl AutoScroll {
    /// Takes out the events that are for the scrolling. True when egui needs another frame.
    pub fn filter(&mut self, ctx: &egui::Context, events: &mut Vec<Event>) -> bool {
        let taken = ctx.data_mut(|d| d.remove_temp::<bool>(taken_id())).unwrap_or(false);
        self.filter_events(events, taken)
    }

    fn filter_events(&mut self, events: &mut Vec<Event>, taken: bool) -> bool {
        let mut out = Vec::with_capacity(events.len() + 1);
        if let Some(p) = self.release.take() {
            out.push(middle(p, false));
        }
        for e in events.drain(..) {
            self.event(e, taken, &mut out);
        }
        *events = out;
        self.release.is_some()
    }

    fn event(&mut self, e: Event, taken: bool, out: &mut Vec<Event>) {
        if let Event::PointerButton { button, pressed, .. } = &e
            && self.swallow == Some(*button)
        {
            self.swallow = None;
            if !*pressed {
                return;
            }
        }
        let Some(a) = &mut self.active else {
            match e {
                Event::PointerButton { pos, button: PointerButton::Middle, pressed: true, .. } => {
                    self.active = Some(Active { mode: Mode::Held { dragged: false }, anchor: pos, pos: Some(pos), taken });
                    out.push(Event::PointerMoved(pos));
                }
                e => out.push(e),
            }
            return;
        };
        match e {
            Event::PointerMoved(p) => {
                a.pos = Some(p);
                if let Mode::Held { dragged } = &mut a.mode {
                    *dragged |= (p.y - a.anchor.y).abs() > DEAD;
                }
            }
            // (with the button held, Windows goes on telling where the mouse is)
            Event::PointerGone => {
                if a.mode == Mode::Sticky {
                    a.pos = None;
                }
            }
            Event::PointerButton { button: PointerButton::Middle, pressed: false, .. } => match a.mode {
                Mode::Held { dragged: true } => self.stop(out),
                // (asked again: a quick mouse gets there and clicks before a frame has shown it)
                Mode::Held { dragged: false } if a.taken || taken => {
                    let at = a.anchor;
                    self.active = None;
                    out.push(middle(at, true));
                    self.release = Some(at);
                }
                _ => a.mode = Mode::Sticky,
            },
            Event::PointerButton { button, pressed: true, .. } => {
                self.swallow = Some(button);
                self.stop(out);
            }
            // (let go of a button that was already down when it started)
            Event::PointerButton { .. } => out.push(e),
            Event::Key { key, pressed: true, .. } => {
                self.stop(out);
                if key != Key::Escape {
                    out.push(e);
                }
            }
            Event::MouseWheel { .. } | Event::WindowFocused(false) => {
                self.stop(out);
                out.push(e);
            }
            e => out.push(e),
        }
    }

    /// Done: egui's pointer catches up with the mouse.
    fn stop(&mut self, out: &mut Vec<Event>) {
        if let Some(a) = self.active.take() {
            out.push(a.pos.map_or(Event::PointerGone, Event::PointerMoved));
        }
    }

    fn speed(&self) -> f32 {
        self.active.as_ref().and_then(|a| Some(speed(a.pos?.y - a.anchor.y))).unwrap_or(0.0)
    }

    /// Before the UI: this frame's share of the scrolling, as if from the wheel.
    pub fn scroll(&self, ctx: &egui::Context) {
        let v = self.speed();
        // (egui may run the UI twice for one frame)
        if v != 0.0 && ctx.current_pass_index() == 0 {
            ctx.input_mut(|i| i.smooth_scroll_delta = vec2(0.0, -v * i.stable_dt.min(0.1)));
            ctx.request_repaint();
        }
    }

    /// After the UI: the mark where it started, and the mouse cursor.
    pub fn show(&self, ctx: &egui::Context) {
        let Some(a) = &self.active else { return };
        if a.mode == (Mode::Held { dragged: false }) {
            return;
        }
        let v = self.speed();
        ctx.set_cursor_icon(if v < 0.0 {
            CursorIcon::ResizeNorth
        } else if v > 0.0 {
            CursorIcon::ResizeSouth
        } else {
            CursorIcon::AllScroll
        });
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, Id::new("autoscroll")));
        let c = a.anchor;
        painter.circle(c, 14.0, Color32::from_black_alpha(190), Stroke::new(1.0, Color32::from_white_alpha(110)));
        painter.circle_filled(c, 1.8, Color32::WHITE);
        for s in [-1.0, 1.0] {
            // the way it goes stands out
            let on = v == 0.0 || v.signum() == s;
            let color = Color32::from_white_alpha(if on { 255 } else { 90 });
            let mut tri = vec![pos2(c.x - 4.0, c.y + s * 5.5), pos2(c.x + 4.0, c.y + s * 5.5), pos2(c.x, c.y + s * 10.0)];
            if s < 0.0 {
                tri.reverse(); // clockwise, or its edges come out wrong
            }
            painter.add(egui::Shape::convex_polygon(tri, color, Stroke::NONE));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn button(button: PointerButton, pressed: bool) -> Event {
        Event::PointerButton { pos: pos2(50.0, 100.0), button, pressed, modifiers: Modifiers::NONE }
    }

    fn feed(s: &mut AutoScroll, taken: bool, mut ev: Vec<Event>) -> Vec<Event> {
        s.filter_events(&mut ev, taken);
        ev
    }

    const AT: Pos2 = pos2(50.0, 100.0);
    const FAR: Pos2 = pos2(50.0, 300.0);

    #[test]
    fn a_click_scrolls_until_the_next_click() {
        let mut s = AutoScroll::default();
        feed(&mut s, false, vec![middle(AT, true), middle(AT, false)]);
        assert_eq!(s.speed(), 0.0);
        // egui's pointer stays put
        assert_eq!(feed(&mut s, false, vec![Event::PointerMoved(FAR)]), vec![]);
        assert!(s.speed() > 0.0);
        feed(&mut s, false, vec![Event::PointerMoved(pos2(50.0, 10.0))]);
        assert!(s.speed() < 0.0);
        // outside the window it waits
        feed(&mut s, false, vec![Event::PointerGone]);
        assert_eq!(s.speed(), 0.0);
        feed(&mut s, false, vec![Event::PointerMoved(FAR)]);
        // the click that ends it does nothing else, the next one does
        let click = vec![button(PointerButton::Primary, true), button(PointerButton::Primary, false)];
        assert_eq!(feed(&mut s, false, click.clone()), vec![Event::PointerMoved(FAR)]);
        assert!(s.active.is_none());
        assert_eq!(feed(&mut s, false, click.clone()), click);
    }

    #[test]
    fn a_middle_click_ends_it_too() {
        let mut s = AutoScroll::default();
        for on in [true, false, true] {
            feed(&mut s, false, vec![middle(AT, true), middle(AT, false)]);
            assert_eq!(s.active.is_some(), on);
        }
    }

    #[test]
    fn holding_scrolls_until_let_go() {
        for taken in [false, true] {
            let mut s = AutoScroll::default();
            feed(&mut s, taken, vec![middle(AT, true), Event::PointerMoved(FAR)]);
            assert!(s.speed() > 0.0);
            // no middle click for what's under it
            assert_eq!(feed(&mut s, taken, vec![middle(FAR, false)]), vec![Event::PointerMoved(FAR)]);
            assert!(s.active.is_none() && s.release.is_none());
        }
    }

    #[test]
    fn a_click_on_a_card_stays_its_own() {
        // (known when the button goes down, or only after)
        for before in [true, false] {
            let mut s = AutoScroll::default();
            feed(&mut s, before, vec![middle(AT, true)]);
            assert_eq!(feed(&mut s, true, vec![middle(AT, false)]), vec![middle(AT, true)]);
            assert_eq!(feed(&mut s, true, vec![]), vec![middle(AT, false)]);
            assert!(s.active.is_none());
        }
    }

    #[test]
    fn keys_and_the_wheel_end_it() {
        let key = |key| Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
        for (e, passed) in [(key(Key::Escape), false), (key(Key::K), true), (Event::WindowFocused(false), true)] {
            let mut s = AutoScroll::default();
            feed(&mut s, false, vec![middle(AT, true), middle(AT, false)]);
            let out = feed(&mut s, false, vec![e.clone()]);
            assert!(s.active.is_none());
            assert_eq!(out.contains(&e), passed);
        }
    }
}
