#![cfg_attr(windows, windows_subsystem = "windows")]
extern crate gpui_kit as gpui;
use gpui_kit::*;
mod app;
mod controller;
mod dashboard;
mod editor;
mod palette;
mod process;
mod profile;
mod profile_session;
mod ui;
fn main() {
    let mut endpoint = process::default_endpoint();
    let mut path = std::path::PathBuf::new();
    let mut args = std::env::args_os().skip(1);
    while let Some(argument) = args.next() {
        match argument.to_str() {
            Some("--endpoint") => {
                if let Some(value) = args.next() {
                    endpoint = value.to_string_lossy().into_owned();
                }
            }
            Some("--config") => {
                if let Some(value) = args.next() {
                    path = value.into();
                }
            }
            _ => {}
        }
    }
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            ui::theme(false, cx);
            gpui_kit::open_window(
                WindowOptions {
                    titlebar: Some(TitlebarOptions {
                        title: Some("PassGo".into()),
                        ..Default::default()
                    }),
                    window_min_size: Some(size(px(800.), px(560.))),
                    window_bounds: Some(WindowBounds::centered(
                        None,
                        size(px(1080.), px(700.)),
                        cx,
                    )),
                    ..Default::default()
                },
                cx,
                move |window, cx| {
                    ui::theme(
                        matches!(
                            window.appearance(),
                            WindowAppearance::Dark | WindowAppearance::VibrantDark
                        ),
                        cx,
                    );
                    cx.new(|cx| app::Desktop::new(endpoint, path, window, cx))
                },
            )
            .detach_and_log_err(cx);
        });
}
