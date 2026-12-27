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
            background: 0x1b1c1b,
            surface: 0x242523,
            rail: 0x20211e,
            ink: 0xf0eee8,
            muted: 0xb5b7ae,
            border: 0x393b36,
            accent: 0x94b2d7,
            on_accent: 0x182636,
            nav: 0x313e4e,
            positive: 0x88ccab,
            attention: 0xdbb479,
            upload: 0xd6a078,
            chart_fill: 0x2b3746,
        }
    } else {
        Palette {
            background: 0xf6f4f0,
            surface: 0xfcfbf8,
            rail: 0xf0ede6,
            ink: 0x252624,
            muted: 0x626661,
            border: 0xdedcd6,
            accent: 0x396497,
            on_accent: 0xf8fafc,
            nav: 0xe2e9f1,
            positive: 0x23714c,
            attention: 0x936027,
            upload: 0xa35d38,
            chart_fill: 0xe0e8f1,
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
            assert_ne!(p.border, p.surface);
        }
    }
}
