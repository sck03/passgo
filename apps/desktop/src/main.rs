#![cfg_attr(windows, windows_subsystem = "windows")]
extern crate gpui_kit as gpui;
use gpui_kit::*;
mod app;
mod controller;
mod dashboard;
mod editor;
mod layout;
mod logs;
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
            let area = cx
                .primary_display()
                .map(|display| display.visible_bounds())
                .unwrap_or_else(|| Bounds::new(point(px(0.), px(0.)), size(px(1120.), px(800.))));
            let (bounds, minimum) = layout::initial(area);
            gpui_kit::open_window(
                WindowOptions {
                    titlebar: Some(TitlebarOptions {
                        title: Some("PassGo".into()),
                        appears_transparent: cfg!(windows),
                        ..Default::default()
                    }),
                    window_min_size: Some(minimum),
                    window_bounds: Some(bounds),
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
