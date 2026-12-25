//! Colors, fonts (Windows system fonts) and egui style.

use egui::{self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke, TextStyle, Theme};
use std::path::PathBuf;
use std::sync::Arc;

/// Segoe Fluent Icons / Segoe MDL2 Assets code points (ship with Windows).
pub mod icon {
    pub const SEARCH: &str = "\u{E721}";
    pub const HOME: &str = "\u{E80F}";
    pub const SUBS: &str = "\u{E8F1}";
    pub const HISTORY: &str = "\u{E81C}";
    pub const CLOCK: &str = "\u{E823}";
    pub const DOWNLOAD: &str = "\u{E896}";
    pub const SETTINGS: &str = "\u{E713}";
    pub const PLAY: &str = "\u{E768}";
    pub const PAUSE: &str = "\u{E769}";
    pub const NEXT: &str = "\u{E893}";
    pub const VOLUME: &str = "\u{E767}";
    pub const MUTE: &str = "\u{E74F}";
    pub const FULLSCREEN: &str = "\u{E740}";
    pub const EXIT_FULLSCREEN: &str = "\u{E73F}";
    pub const CC: &str = "\u{E7F0}";
    pub const LOOP: &str = "\u{E8EE}";
    pub const CAMERA: &str = "\u{E722}";
    pub const LIKE: &str = "\u{E8E1}";
    pub const DISLIKE: &str = "\u{E8E0}";
    pub const SHARE: &str = "\u{E72D}";
    pub const BACK: &str = "\u{E72B}";
    pub const CLOSE: &str = "\u{E711}";
    pub const THEATER: &str = "\u{E7F4}";
    pub const MINI: &str = "\u{E944}";
    pub const POPOUT: &str = "\u{E8A7}";
    pub const EXPAND: &str = "\u{E8A7}";
    pub const CHECK: &str = "\u{E73E}";
    pub const REFRESH: &str = "\u{E72C}";
    pub const SKIP: &str = "\u{E893}";
    pub const UNDO: &str = "\u{E7A7}";
    pub const FOLDER: &str = "\u{E838}";
    pub const PIN: &str = "\u{E718}";
    pub const UNPIN: &str = "\u{E77A}";
    pub const AUDIO: &str = "\u{E8D6}";
    pub const DELETE: &str = "\u{E74D}";
    pub const HIDE: &str = "\u{ED1A}";
    pub const LIST: &str = "\u{E8FD}";
    pub const STAR: &str = "\u{E734}";
    pub const DOWN: &str = "\u{E70D}";
    pub const UP: &str = "\u{E70E}";
    pub const SHORTS: &str = "\u{E945}";
    pub const COPY: &str = "\u{E8C8}";
    pub const LINK: &str = "\u{E71B}";
    pub const GLOBE: &str = "\u{E774}";
    pub const PEOPLE: &str = "\u{E716}";
    pub const VIDEO: &str = "\u{E714}";
    pub const TREND: &str = "\u{EAFC}";
    pub const INFO: &str = "\u{E946}";
    pub const FORWARD: &str = "\u{E72A}";
    pub const MORE: &str = "\u{E712}";
    pub const MINIMIZE: &str = "\u{E921}";
    pub const MAXIMIZE: &str = "\u{E922}";
    pub const RESTORE: &str = "\u{E923}";
    pub const SHUFFLE: &str = "\u{E8B1}";
    pub const MOON: &str = "\u{E708}";
    pub const BELL: &str = "\u{EA8F}";
    pub const ADD: &str = "\u{E710}";
    pub const TRANSCRIPT: &str = "\u{E8A4}";
    pub const LIKE_ON: &str = "\u{F3BF}";
    pub const DISLIKE_ON: &str = "\u{F3C0}";
    pub const SORT: &str = "\u{EA37}";
    pub const AMBIENT: &str = "\u{E706}";
    pub const COMMENTS: &str = "\u{E90A}";
    pub const FILTER: &str = "\u{E9E9}";
    pub const SAVE: &str = "\u{E728}";
    pub const SPEED: &str = "\u{EC4A}";
    pub const QUALITY: &str = "\u{E9E9}";
    pub const LEFT: &str = "\u{E76B}";
    pub const RIGHT: &str = "\u{E76C}";
    pub const REPLY: &str = "\u{E97A}";
}

#[derive(Clone, Copy)]
pub struct Pal {
    pub dark: bool,
    pub bg: Color32,
    /// cards, chips, the description box
    pub surface: Color32,
    pub surface2: Color32,
    pub line: Color32,
    pub text: Color32,
    pub dim: Color32,
    pub accent: Color32,
    pub hover: Color32,
    pub field: Color32,
    pub link: Color32,
    pub chip_on: Color32,
    pub chip_on_text: Color32,
}

pub const fn hex(v: u32) -> Color32 {
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

pub fn pal(dark: bool) -> Pal {
    if dark {
        Pal {
            dark,
            bg: hex(0x0f0f0f),
            surface: hex(0x272727),
            surface2: hex(0x212121),
            line: hex(0x303030),
            text: hex(0xf1f1f1),
            dim: hex(0xaaaaaa),
            accent: hex(0xff0033),
            hover: hex(0x272727),
            field: hex(0x121212),
            link: hex(0x3ea6ff),
            chip_on: hex(0xf1f1f1),
            chip_on_text: hex(0x0f0f0f),
        }
    } else {
        Pal {
            dark,
            bg: hex(0xffffff),
            surface: hex(0xf2f2f2),
            surface2: hex(0xf9f9f9),
            line: hex(0xe5e5e5),
            text: hex(0x0f0f0f),
            dim: hex(0x606060),
            accent: hex(0xff0033),
            hover: hex(0xf2f2f2),
            field: hex(0xffffff),
            link: hex(0x065fd4),
            chip_on: hex(0x0f0f0f),
            chip_on_text: hex(0xffffff),
        }
    }
}

/// Avatar background for a channel without a picture.
pub fn avatar_color(key: &str) -> Color32 {
    const C: [u32; 10] = [0x6b7c85, 0xe53935, 0x1e88e5, 0x8e24aa, 0xf4511e, 0x3949ab, 0x00897b, 0xd81b60, 0x7cb342, 0xfb8c00];
    let h = key.bytes().fold(5381u32, |h, b| h.wrapping_mul(33) ^ b as u32);
    hex(C[h as usize % C.len()])
}

pub fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}

pub fn font(size: f32) -> FontId {
    FontId::proportional(size)
}

pub fn icon_font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("icons".into()))
}

fn fonts_dir() -> PathBuf {
    let win = std::env::var_os("WINDIR").map(PathBuf::from).unwrap_or_else(|| "C:\\Windows".into());
    win.join("Fonts")
}

/// The first of these font files that exists, memory-mapped rather than read: the fonts are
/// about 35 MB (emoji and CJK ones are big), but only the few glyphs drawn are ever touched,
/// and mapped file pages are shared with Windows instead of counting as this app's memory.
fn read_first(names: &[&str]) -> Option<&'static [u8]> {
    let dir = fonts_dir();
    names.iter().find_map(|n| map_file(&dir.join(n)))
}

fn map_file(path: &std::path::Path) -> Option<&'static [u8]> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_READ, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, GetFileSizeEx, OPEN_EXISTING};
    use windows_sys::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_READ, MapViewOfFile, PAGE_READONLY};
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    unsafe {
        let f = CreateFileW(wide.as_ptr(), GENERIC_READ, FILE_SHARE_READ, std::ptr::null(), OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, std::ptr::null_mut());
        if f == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut size = 0i64;
        let m = if GetFileSizeEx(f, &mut size) != 0 && size > 0 { CreateFileMappingW(f, std::ptr::null(), PAGE_READONLY, 0, 0, std::ptr::null()) } else { std::ptr::null_mut() };
        CloseHandle(f);
        if m.is_null() {
            return None;
        }
        let view = MapViewOfFile(m, FILE_MAP_READ, 0, 0, 0);
        CloseHandle(m); // the view keeps the mapping alive (for the app's lifetime)
        (!view.Value.is_null()).then(|| std::slice::from_raw_parts(view.Value as *const u8, size as usize))
    }
}

/// Uses the fonts Windows already has (Segoe UI, Segoe Fluent Icons, Segoe UI Emoji) instead
/// of bundling any.
pub fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::empty();
    let regular = read_first(&["segoeui.ttf", "arial.ttf", "tahoma.ttf"]);
    let semibold = read_first(&["seguisb.ttf", "segoeuib.ttf", "arialbd.ttf"]);
    let icons = read_first(&["SegoeIcons.ttf", "segmdl2.ttf"]);
    let emoji = read_first(&["seguiemj.ttf"]);
    let symbols = read_first(&["seguisym.ttf"]);
    let extra = read_first(&["Nirmala.ttc", "nirmala.ttf"]);
    let cjk = read_first(&["YuGothM.ttc", "msyh.ttc", "malgun.ttf"]);
    // Korean (Hangul isn't in the Japanese font) and Thai; memory-mapped, so free until used
    let korean = read_first(&["malgun.ttf"]);
    let thai = read_first(&["LeelawUI.ttf", "leelawui.ttf"]);

    let mut prop = vec![];
    let mut boldf = vec![];
    if let Some(b) = regular {
        fonts.font_data.insert("ui".into(), Arc::new(FontData::from_static(b)));
        prop.push("ui".to_string());
    }
    if let Some(b) = semibold {
        fonts.font_data.insert("ui-bold".into(), Arc::new(FontData::from_static(b)));
        boldf.push("ui-bold".to_string());
    } else {
        boldf.extend(prop.clone());
    }
    let mut iconf = vec![];
    for (name, data) in [("icons", icons), ("emoji", emoji), ("symbols", symbols), ("extra", extra), ("cjk", cjk), ("korean", korean), ("thai", thai)] {
        if let Some(b) = data {
            fonts.font_data.insert(name.into(), Arc::new(FontData::from_static(b)));
            if name == "icons" {
                iconf.push(name.to_string());
            }
            prop.push(name.into());
            boldf.push(name.into());
        }
    }
    iconf.extend(prop.iter().filter(|n| n.as_str() != "icons").cloned());
    fonts.families.insert(FontFamily::Proportional, prop.clone());
    fonts.families.insert(FontFamily::Monospace, prop);
    fonts.families.insert(FontFamily::Name("bold".into()), boldf);
    fonts.families.insert(FontFamily::Name("icons".into()), iconf);
    ctx.set_fonts(fonts);
}

pub fn setup_style(ctx: &egui::Context) {
    for theme in [Theme::Light, Theme::Dark] {
        let p = pal(theme == Theme::Dark);
        ctx.style_mut_of(theme, |s| {
            s.text_styles = [
                (TextStyle::Small, font(12.0)),
                (TextStyle::Body, font(14.0)),
                (TextStyle::Button, font(14.0)),
                (TextStyle::Heading, bold(20.0)),
                (TextStyle::Monospace, font(13.0)),
            ]
            .into();
            s.spacing.item_spacing = egui::vec2(8.0, 6.0);
            s.spacing.button_padding = egui::vec2(12.0, 6.0);
            s.spacing.interact_size.y = 30.0;
            s.spacing.scroll = egui::style::ScrollStyle::floating();
            s.spacing.scroll.bar_width = 8.0;
            let v = &mut s.visuals;
            v.panel_fill = p.bg;
            v.window_fill = if p.dark { hex(0x282828) } else { hex(0xffffff) };
            v.extreme_bg_color = p.field;
            v.faint_bg_color = p.hover;
            v.hyperlink_color = p.link;
            v.selection.bg_fill = if p.dark { hex(0x264f78) } else { hex(0xbcd7f5) };
            v.selection.stroke = Stroke::new(1.0, p.link);
            v.text_cursor.stroke = Stroke::new(2.0, p.text);
            v.window_corner_radius = CornerRadius::same(12);
            v.menu_corner_radius = CornerRadius::same(10);
            v.window_stroke = Stroke::new(1.0, p.line);
            v.popup_shadow = egui::epaint::Shadow { offset: [0, 2], blur: 10, spread: 0, color: Color32::from_black_alpha(80) };
            v.window_shadow = egui::epaint::Shadow { offset: [0, 4], blur: 20, spread: 0, color: Color32::from_black_alpha(100) };
            v.override_text_color = None;
            for w in [&mut v.widgets.noninteractive, &mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
                w.corner_radius = CornerRadius::same(18);
            }
            v.widgets.noninteractive.fg_stroke.color = p.text;
            v.widgets.noninteractive.bg_stroke.color = p.line;
            v.widgets.inactive.fg_stroke.color = p.text;
            v.widgets.inactive.weak_bg_fill = p.surface;
            v.widgets.inactive.bg_fill = p.surface;
            v.widgets.inactive.bg_stroke = Stroke::NONE;
            let hov = if p.dark { hex(0x3f3f3f) } else { hex(0xe5e5e5) };
            v.widgets.hovered.weak_bg_fill = hov;
            v.widgets.hovered.bg_fill = hov;
            v.widgets.hovered.bg_stroke = Stroke::NONE;
            v.widgets.hovered.fg_stroke.color = p.text;
            v.widgets.active.weak_bg_fill = hov;
            v.widgets.active.bg_fill = hov;
            v.widgets.active.fg_stroke.color = p.text;
            v.widgets.open.weak_bg_fill = hov;
            v.widgets.open.fg_stroke.color = p.text;
            v.slider_trailing_fill = true;
            v.selection.bg_fill = if p.dark { hex(0x3a3a3a) } else { hex(0xd0d0d0) };
        });
    }
}
