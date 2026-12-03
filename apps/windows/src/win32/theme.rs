use super::wide;
use std::ptr::null_mut;
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    UI::{Accessibility::*, Controls::*, WindowsAndMessaging::*},
};

pub fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    r as u32 | (g as u32) << 8 | (b as u32) << 16
}
/// Compose a complete dirty rectangle before presenting it to the window.
pub(super) unsafe fn buffered(target: HDC, rect: &RECT, render: impl FnOnce(HDC)) {
    if rect.left >= rect.right || rect.top >= rect.bottom {
        return;
    }
    unsafe {
        let mut dc = null_mut();
        let buffer = BeginBufferedPaint(
            target,
            rect,
            BPBF_COMPATIBLEBITMAP,
            std::ptr::null(),
            &mut dc,
        );
        if buffer == 0 {
            render(target);
        } else {
            render(dc);
            EndBufferedPaint(buffer, 1);
        }
    }
}
pub struct Theme {
    pub dark: bool,
    pub background: COLORREF,
    pub surface: COLORREF,
    pub ink: COLORREF,
    pub muted: COLORREF,
    pub border: COLORREF,
    pub accent: COLORREF,
    pub on_accent: COLORREF,
    pub brushes: [HBRUSH; 2],
    pub fonts: [HFONT; 5],
}
impl Theme {
    pub unsafe fn new(dpi: u32, dark: bool) -> Self {
        unsafe {
            let mut hc = HIGHCONTRASTW {
                cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32,
                ..std::mem::zeroed()
            };
            SystemParametersInfoW(SPI_GETHIGHCONTRAST, hc.cbSize, &mut hc as *mut _ as _, 0);
            let contrast = hc.dwFlags & HCF_HIGHCONTRASTON != 0;
            let mut theme = Self {
                dark: dark && !contrast,
                background: rgb(245, 247, 251),
                surface: rgb(255, 255, 255),
                ink: rgb(24, 40, 65),
                muted: rgb(100, 116, 139),
                border: rgb(225, 231, 239),
                accent: rgb(42, 90, 218),
                on_accent: rgb(255, 255, 255),
                brushes: [null_mut(); 2],
                fonts: [null_mut(); 5],
            };
            if theme.dark {
                theme.background = rgb(22, 26, 34);
                theme.surface = rgb(34, 40, 51);
                theme.ink = rgb(235, 240, 249);
                theme.muted = rgb(183, 195, 212);
                theme.border = rgb(70, 81, 99);
                theme.accent = rgb(155, 184, 255);
                theme.on_accent = rgb(18, 37, 72);
            }
            if contrast {
                theme.background = GetSysColor(COLOR_WINDOW);
                theme.surface = GetSysColor(COLOR_WINDOW);
                theme.ink = GetSysColor(COLOR_WINDOWTEXT);
                theme.muted = GetSysColor(COLOR_WINDOWTEXT);
                theme.border = GetSysColor(COLOR_WINDOWTEXT);
                theme.accent = GetSysColor(COLOR_HIGHLIGHT);
                theme.on_accent = GetSysColor(COLOR_HIGHLIGHTTEXT);
            }
            theme.brushes = [
                CreateSolidBrush(theme.background),
                CreateSolidBrush(theme.surface),
            ];
            for (i, (size, weight)) in [(14, 400), (12, 400), (15, 600), (24, 600), (24, 700)]
                .into_iter()
                .enumerate()
            {
                theme.fonts[i] = CreateFontW(
                    -(size * dpi as i32 / 96),
                    0,
                    0,
                    0,
                    weight,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET as u32,
                    OUT_DEFAULT_PRECIS as u32,
                    CLIP_DEFAULT_PRECIS as u32,
                    CLEARTYPE_QUALITY as u32,
                    DEFAULT_PITCH as u32,
                    wide("Segoe UI").as_ptr(),
                );
            }
            theme
        }
    }
    pub unsafe fn chart(
        &self,
        dc: HDC,
        r: RECT,
        samples: &std::collections::VecDeque<[f64; 2]>,
        dpi: i32,
    ) {
        unsafe {
            if samples.len() < 2 || r.bottom <= r.top {
                return;
            }
            let peak = samples.iter().flatten().copied().fold(1.0, f64::max);
            for (lane, color) in [self.accent, self.muted].into_iter().enumerate() {
                let pen = CreatePen(
                    if lane == 1 { PS_DOT } else { PS_SOLID },
                    if lane == 1 { 1 } else { (2 * dpi / 96).max(1) },
                    color,
                );
                let old = SelectObject(dc, pen);
                for (index, sample) in samples.iter().enumerate() {
                    let x = r.right
                        - 1
                        - (samples.len() - 1 - index) as i32 * (r.right - r.left - 1) / 31;
                    let y =
                        r.bottom - 1 - (sample[lane] / peak * (r.bottom - r.top - 2) as f64) as i32;
                    if index == 0 {
                        MoveToEx(dc, x, y, std::ptr::null_mut());
                    } else {
                        LineTo(dc, x, y);
                    }
                }
                SelectObject(dc, old);
                DeleteObject(pen);
            }
        }
    }
    pub unsafe fn card(&self, dc: HDC, rect: RECT, radius: i32) {
        unsafe {
            shape(dc, rect, self.surface, self.border, radius);
        }
    }
    pub unsafe fn button(&self, draw: &DRAWITEMSTRUCT, primary: bool, dpi: i32) {
        unsafe {
            buffered(draw.hDC, &draw.rcItem, |dc| {
                let disabled = draw.itemState & ODS_DISABLED != 0;
                let pressed = draw.itemState & ODS_SELECTED != 0;
                let bg = if primary && !disabled {
                    if pressed { self.ink } else { self.accent }
                } else if disabled {
                    self.background
                } else {
                    self.surface
                };
                let fg = if disabled {
                    self.muted
                } else if primary && pressed {
                    self.surface
                } else if primary {
                    self.on_accent
                } else {
                    self.ink
                };
                FillRect(dc, &draw.rcItem, self.brushes[1]);
                shape(
                    dc,
                    draw.rcItem,
                    bg,
                    if primary && !disabled {
                        bg
                    } else {
                        self.border
                    },
                    8 * dpi / 96,
                );
                SetBkMode(dc, TRANSPARENT as i32);
                SetTextColor(dc, fg);
                let old = SelectObject(dc, self.fonts[0]);
                let mut text = wide(&super::text(draw.hwndItem));
                let mut rect = draw.rcItem;
                if pressed {
                    rect.top += 1;
                }
                DrawTextW(
                    dc,
                    text.as_mut_ptr(),
                    -1,
                    &mut rect,
                    DT_SINGLELINE | DT_CENTER | DT_VCENTER,
                );
                if draw.itemState & ODS_FOCUS != 0 && draw.itemState & ODS_NOFOCUSRECT == 0 {
                    InflateRect(&mut rect, -4, -4);
                    DrawFocusRect(dc, &rect);
                }
                SelectObject(dc, old);
            });
        }
    }
}
pub unsafe fn shape(dc: HDC, rect: RECT, color: COLORREF, border: COLORREF, radius: i32) {
    unsafe {
        let brush = CreateSolidBrush(color);
        let pen = CreatePen(PS_SOLID, 1, border);
        let old_brush = SelectObject(dc, brush);
        let old_pen = SelectObject(dc, pen);
        RoundRect(
            dc,
            rect.left,
            rect.top,
            rect.right,
            rect.bottom,
            radius,
            radius,
        );
        SelectObject(dc, old_pen);
        SelectObject(dc, old_brush);
        DeleteObject(pen);
        DeleteObject(brush);
    }
}
impl Drop for Theme {
    fn drop(&mut self) {
        unsafe {
            for handle in self.brushes.into_iter().chain(self.fonts) {
                if !handle.is_null() {
                    DeleteObject(handle);
                }
            }
        }
    }
}
