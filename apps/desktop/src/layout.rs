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

#[cfg(test)]
mod tests {
    use super::*;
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
