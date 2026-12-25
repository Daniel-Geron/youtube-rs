#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![allow(deprecated)]

mod app;
mod auth;
mod autoscroll;
mod backend;
mod bezel;
mod bidi;
mod chromium;
mod ext;
mod feed;
mod frame;
#[allow(dead_code)]
mod icon;
mod images;
mod jsc;
mod look;
mod media;
mod player;
mod popout;
mod raster;
mod store;
mod streams;
mod sys;
mod theme;
mod titlefmt;
mod tools;
mod views;
mod watch;
mod watchdog;
mod yt;

fn main() {
    if std::env::var_os("UI_TEST_POS").is_none() && !sys::claim_main_instance() {
        return; // already open; it was brought to the front
    }
    watchdog::install();
    let (rgba, width, height) = (icon::smooth(64), 64, 64);
    let viewport = egui::ViewportBuilder::default()
        .with_title(sys::TITLE)
        .with_app_id("youtube-rs")
        .with_inner_size([1360.0, 860.0])
        .with_min_inner_size([760.0, 500.0])
        .with_icon(egui::IconData { rgba, width, height });
    if let Err(e) = backend::run(viewport, app::App::new) {
        eprintln!("{e}");
    }
}
