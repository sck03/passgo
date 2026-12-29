//! Logical geometry; GPUI owns the system DPI conversion.
use gpui_kit::{App, Bounds, Pixels, Size, Window, WindowBounds, point, px, size};

pub fn initial(area: Bounds<Pixels>) -> (WindowBounds, Size<Pixels>) {
    let available = content_size(area.size);
    let target = size(
        px(1080.).min(available.width),
        px(700.).min(available.height),
    );
    let origin = area.origin + point((area.size.width - target.width) / 2., px(24.));
    let minimum = size(
        px(480.).min(available.width),
        px(320.).min(available.height),
    );
    (WindowBounds::Windowed(Bounds::new(origin, target)), minimum)
}

fn content_size(area: Size<Pixels>) -> Size<Pixels> {
    // Reserve native borders/titlebar as well as a small placement margin.
    size(
        (area.width - px(32.)).max(px(160.)),
        (area.height - px(80.)).max(px(160.)),
    )
}

pub fn fit(window: &mut Window, cx: &App) {
    if window.is_maximized() || window.is_fullscreen() {
        return;
    }
    if let Some(display) = window.display(cx) {
        let available = content_size(display.visible_bounds().size);
        let current = window.viewport_size();
        let target = size(
            current.width.min(available.width),
            current.height.min(available.height),
        );
        if target != current {
            window.resize(target);
        }
    }
}

/// Logical space after the native caption. The content and all seven page
/// selectors must stay reachable even when the user zooms a short window.
pub struct Shell {
    pub width: f32,
    pub height: f32,
    pub strip: bool,
    pub compact: bool,
    pub rail: f32,
}

impl Shell {
    pub fn measure(viewport: Size<Pixels>, zoom: f32, caption: bool, collapsed: bool) -> Self {
        let width = viewport.width.as_f32() / zoom;
        let height = (viewport.height.as_f32() - if caption { 36. } else { 0. }).max(0.) / zoom;
        let strip = width < 640. || height < 360.;
        let compact = width < 1000. || collapsed;
        let rail = if strip {
            0.
        } else if compact {
            64.
        } else {
            184.
        };
        Self {
            width,
            height,
            strip,
            compact,
            rail,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn short_windows_use_one_scrollable_row_at_high_zoom() {
        for width in [480., 496., 920., 1280.] {
            let shell = Shell::measure(size(px(width), px(335.)), 1.4, true, false);
            assert!(shell.strip);
            assert_eq!(shell.rail, 0.);
            assert!(shell.height > 210.);
        }
        let normal = size(px(1080.), px(700.));
        assert_eq!(Shell::measure(normal, 1., true, false).rail, 184.);
        assert_eq!(Shell::measure(normal, 1., true, true).rail, 64.);
        assert_eq!(Shell::measure(normal, 1.4, true, false).rail, 64.);
    }

    #[test]
    fn high_dpi_work_area_leaves_room_for_native_chrome() {
        for (width, height) in [(1280., 680.), (910., 480.), (640., 480.), (1920., 1040.)] {
            let area = Bounds::new(point(px(0.), px(0.)), size(px(width), px(height)));
            let (WindowBounds::Windowed(bounds), minimum) = initial(area) else {
                panic!("windowed")
            };
            assert!(bounds.origin.y + bounds.size.height + px(48.) <= area.size.height);
            assert!(bounds.origin.x >= area.origin.x);
            assert!(bounds.origin.x + bounds.size.width <= area.size.width);
            assert!(minimum.width <= bounds.size.width && minimum.height <= bounds.size.height);
        }
    }
}
