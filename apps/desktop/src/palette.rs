//! Renderer-independent presentation colors. Network state stays in confirmed snapshots.
pub struct Palette {
    pub background: u32,
    pub surface: u32,
    pub rail: u32,
    pub ink: u32,
    pub muted: u32,
    pub border: u32,
    pub accent: u32,
    pub on_accent: u32,
    pub nav: u32,
    pub positive: u32,
    pub attention: u32,
    pub upload: u32,
    pub chart_fill: u32,
}
pub fn colors(dark: bool) -> Palette {
    if dark {
        Palette {
            background: 0x111820,
            surface: 0x1a2431,
            rail: 0x151e2a,
            ink: 0xf1f5fa,
            muted: 0xc1cede,
            border: 0x697e94,
            accent: 0xa6ceff,
            on_accent: 0x182636,
            nav: 0x243e60,
            positive: 0x88ccab,
            attention: 0xdbb479,
            upload: 0xd6a078,
            chart_fill: 0x213852,
        }
    } else {
        Palette {
            background: 0xf3f5f9,
            surface: 0xffffff,
            rail: 0xe9eef5,
            ink: 0x142338,
            muted: 0x455568,
            border: 0x7b899b,
            accent: 0x15549b,
            on_accent: 0xf8fafc,
            nav: 0xd3e5ff,
            positive: 0x23714c,
            attention: 0x936027,
            upload: 0xa35d38,
            chart_fill: 0xe2eeff,
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn luminance(color: u32) -> f64 {
        let channel = |shift: u32| {
            let value = ((color >> shift) & 255u32) as f64 / 255.;
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        channel(16) * 0.2126 + channel(8) * 0.7152 + channel(0) * 0.0722
    }
    fn contrast(a: u32, b: u32) -> f64 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }
    #[test]
    fn text_actions_and_semantic_states_remain_readable_on_both_palettes() {
        for dark in [false, true] {
            let p = colors(dark);
            for background in [p.background, p.surface, p.rail, p.nav, p.chart_fill] {
                for text in [p.ink, p.muted] {
                    assert!(
                        contrast(text, background) >= 4.5,
                        "dark={dark} text={text:x} background={background:x}"
                    );
                }
            }
            for text in [p.positive, p.attention] {
                assert!(contrast(text, p.surface) >= 4.5);
            }
            assert!(contrast(p.accent, p.nav) >= 4.5);
            assert!(contrast(p.on_accent, p.accent) >= 4.5);
            assert!(contrast(p.upload, p.surface) >= 3.0);
            assert!(contrast(p.border, p.surface) >= 3.0);
            assert!(contrast(p.accent, p.rail) >= 3.0);
        }
    }
}
