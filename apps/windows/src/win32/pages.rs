//! Page geometry in logical pixels. Layout, drawing, and navigation share one description.
use super::*;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
#[repr(usize)]
pub(super) enum Page {
    #[default]
    Dashboard = 501,
    Proxies,
    Profiles,
    Connections,
    Tools,
    Report,
}
impl Page {
    pub const ALL: [Self; 5] = [
        Self::Dashboard,
        Self::Proxies,
        Self::Profiles,
        Self::Connections,
        Self::Tools,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Dashboard => "仪表盘",
            Self::Proxies => "代理",
            Self::Profiles => "配置",
            Self::Connections => "连接",
            Self::Tools => "工具",
            Self::Report => "诊断详情",
        }
    }
    pub fn glyph(self) -> u16 {
        match self {
            Self::Dashboard => 0xe80f,
            Self::Proxies => 0xe774,
            Self::Profiles => 0xe8b7,
            Self::Connections => 0xe968,
            Self::Tools | Self::Report => 0xe713,
        }
    }
    pub fn tab(self, connections_tab: bool) -> Self {
        if self == Self::Report || (self == Self::Connections && !connections_tab) {
            Self::Tools
        } else {
            self
        }
    }
}
#[derive(Clone, Copy, Default)]
struct Area {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}
impl Area {
    fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }
    fn pixels(self, dpi: i32) -> RECT {
        RECT {
            left: self.x * dpi / 96,
            top: self.y * dpi / 96,
            right: (self.x + self.w) * dpi / 96,
            bottom: (self.y + self.h) * dpi / 96,
        }
    }
}
struct Layout {
    items: Vec<(usize, Area)>,
    cards: Vec<Area>,
    rail: Area,
    chart: Option<Area>,
}
impl Layout {
    fn viewport(page: Page, tabs: bool, width: i32, height: i32, offset: i32) -> Self {
        let mut layout = Self::new(page, tabs, width, height.max(540));
        for (_, area) in &mut layout.items {
            area.y -= offset;
        }
        for area in &mut layout.cards {
            area.y -= offset;
        }
        if let Some(area) = &mut layout.chart {
            area.y -= offset;
        }
        layout.rail.h = height;
        layout
    }

    fn put(&mut self, id: usize, x: i32, y: i32, w: i32, h: i32) {
        self.items.push((id, Area::new(x, y, w, h)));
    }
    fn card(&mut self, x: i32, y: i32, w: i32, h: i32) {
        self.cards.push(Area::new(x, y, w, h));
    }
    fn new(page: Page, connections_tab: bool, w: i32, h: i32) -> Self {
        let rail = if w < 800 { 112 } else { 156 };
        let pad = if w < 800 { 14 } else { 24 };
        let x = rail + pad;
        let width = w - x - pad;
        let right = x + width;
        let inset = 16;
        let inner = width - 2 * inset;
        let left = x + inset;
        let mut l = Self {
            items: Vec::with_capacity(32),
            cards: Vec::with_capacity(5),
            rail: Area::new(0, 0, rail, h),
            chart: None,
        };
        let brand_x = if w < 800 { 14 } else { 24 };
        l.put(BRAND, brand_x, 22, rail - brand_x, 34);
        l.put(BUILD_VERSION, brand_x, h - 41, rail - brand_x - 4, 24);
        for (i, p) in Page::ALL
            .into_iter()
            .filter(|p| connections_tab || *p != Page::Connections)
            .enumerate()
        {
            l.put(p as usize, 8, 76 + i as i32 * 48, rail - 16, 40);
        }
        let editable = matches!(page, Page::Proxies | Page::Profiles | Page::Tools);
        l.put(
            PAGE_TITLE,
            x,
            20,
            width
                - if editable || page == Page::Dashboard {
                    164
                } else {
                    0
                },
            36,
        );
        if editable {
            l.put(RESET_DRAFT, right - 156, 20, 156, 34);
        }
        // Shared feedback is visible even when an operation is completed on a different page.
        l.put(DETAIL, x, h - 44, width, 40);
        match page {
            Page::Dashboard => {
                l.put(DASH_FLOWS, right - 152, 20, 152, 36);
                l.card(x, 76, width, 160);
                l.put(TITLE, left, 87, inner - 152, 32);
                l.put(CONNECT, right - inset - 140, 86, 140, 36);
                l.put(STATE_SUMMARY, left, 126, inner, 20);
                l.put(MODE_LABEL, left, 182, 76, 22);
                let bw = (inner - 90 - 12) / 3;
                for (i, id) in [MODE_RULE, MODE_GLOBAL, MODE_DIRECT]
                    .into_iter()
                    .enumerate()
                {
                    l.put(id, left + 90 + i as i32 * (bw + 6), 174, bw, 36);
                }
                let half = (width - 12) / 2;
                for (i, ids) in [
                    [UP_LABEL, UP_RATE, UP_TOTAL],
                    [DOWN_LABEL, DOWN_RATE, DOWN_TOTAL],
                ]
                .into_iter()
                .enumerate()
                {
                    let col = x + i as i32 * (half + 12);
                    l.card(col, 250, half, 104);
                    l.put(ids[0], col + inset, 262, half - 2 * inset, 20);
                    l.put(ids[1], col + inset, 285, half - 2 * inset, 34);
                    l.put(ids[2], col + inset, 324, half - 2 * inset, 20);
                }
                l.card(x, 368, width, h - 424);
                l.put(TREND_LABEL, left, 380, inner, 22);
                l.chart = Some(Area::new(left, 412, inner, h - 484));
            }
            Page::Proxies => {
                l.card(x, 76, width, 130);
                l.put(NODE_GROUP, left, 88, inner - 220, 25);
                l.put(GROUPS, right - inset - 208, 88, 208, 230);
                l.put(NODE_CURRENT, left, 119, inner, 22);
                l.card(x, 220, width, 130);
                l.put(PROTOCOL_GROUP, left, 232, inner, 25);
                l.put(PROTOCOL_CURRENT, left, 263, inner, 22);
                for (y, member, strategy, apply) in [
                    (154, NODES, NODE_STRATEGY, NODE),
                    (298, PROTOCOL, STRATEGY, SELECT),
                ] {
                    let sw = 116;
                    l.put(member, left, y + 3, inner - sw - 114, 180);
                    l.put(strategy, right - inset - 102 - sw, y + 3, sw, 180);
                    l.put(apply, right - inset - 92, y, 92, 34);
                }
                l.card(x, 364, width, 68);
                l.put(TEST_NODE, left, 381, 122, 34);
                l.put(PROBE_RESULT, left + 134, 378, inner - 134, 48);
            }
            Page::Profiles => {
                let config_y = 150;
                let subscription_y = 202;
                let url_y = subscription_y + 52;
                let refresh_y = url_y + 46;
                let template_y = refresh_y + 60;
                l.card(x, 76, width, 114);
                l.put(CONFIG_LABEL, left, 86, inner, 24);
                l.put(CONFIG_HINT, left, 113, inner, 20);
                l.put(PATH, left, config_y, inner - 250, 184);
                l.put(BROWSE, right - inset - 240, config_y - 4, 66, 34);
                l.put(EDIT, right - inset - 167, config_y - 4, 62, 34);
                l.put(APPLY, right - inset - 96, config_y - 4, 96, 34);
                l.card(x, subscription_y, width, refresh_y - subscription_y + 48);
                l.put(SUBSCRIPTION_LABEL, left, subscription_y + 12, inner, 24);
                l.put(SUBSCRIPTION, left, url_y, inner - 210, 28);
                l.put(SCAN, right - inset - 200, url_y - 4, 92, 34);
                l.put(DOWNLOAD, right - inset - 100, url_y - 4, 100, 34);
                l.put(UPDATE_SUBSCRIPTION, left, refresh_y, 132, 34);
                l.put(
                    SUBSCRIPTION_STATUS,
                    left + 144,
                    refresh_y + 4,
                    inner - 144,
                    24,
                );
                let template_row = template_y + 73;
                l.card(x, template_y, width, 118);
                l.put(TEMPLATE_LABEL, left, template_y + 10, inner - 118, 22);
                l.put(RULE_NOTE, left, template_y + 35, inner - 118, 21);
                l.put(RULE_EDITOR, right - inset - 106, template_y + 10, 106, 32);
                l.put(PROFILES, left, template_row, inner - 118, 160);
                l.put(PROFILE, right - inset - 106, template_row - 4, 106, 34);
            }
            Page::Connections => {
                l.put(COUNT, x, 80, 82, 28);
                l.put(FILTER, x + 84, 77, width - 296, 28);
                l.put(FLOW_DETAIL, right - 202, 73, 70, 36);
                l.put(CLOSE_FLOW, right - 124, 73, 124, 36);
                let table = Area::new(x, 126, width, h - 186);
                l.card(table.x, table.y, table.w, table.h);
                l.put(FLOWS, x + 1, 127, width - 2, table.h - 2);
                l.put(EMPTY, left, table.y + table.h / 2 - 16, inner, 52);
                l.put(FLOW_FIRST, x, h - 54, 80, 32);
                l.put(FLOW_NEXT, x + 88, h - 54, 80, 32);
            }
            Page::Report => {
                l.put(BACK, x, 76, 100, 34);
                l.put(REPORT, x, 124, width, h - 180);
            }
            Page::Tools => {
                l.card(x, 76, width, 150);
                l.put(NETWORK_LABEL, left, 89, inner - 164, 34);
                l.put(ADVANCED, right - inset - 156, 84, 156, 32);
                l.put(FAMILY_LABEL, left, 133, 90, 22);
                l.put(FAMILY, left + 100, 127, inner - 218, 180);
                l.put(APPLY_FAMILY, right - inset - 106, 122, 106, 34);
                l.put(LIMIT_LABEL, left, 180, 90, 22);
                l.put(LIMIT, left + 100, 175, inner - 218, 28);
                l.put(APPLY_LIMIT, right - inset - 106, 171, 106, 34);
                l.card(x, 240, width, 152);
                l.put(CORE_LABEL, left, 251, inner, 22);
                let bw = (inner - 8) / 2;
                for (i, id) in [ADAPTIVE, UPDATE_RULES, DIAGNOSTICS, SYSTEM_PROXY]
                    .into_iter()
                    .enumerate()
                {
                    l.put(
                        id,
                        left + (i % 2) as i32 * (bw + 8),
                        275 + (i / 2) as i32 * 36,
                        bw,
                        32,
                    );
                }
                l.put(RELEASE_MEMORY, left, 347, bw, 32);
                l.put(CLEAR_DNS_CACHE, left + bw + 8, 347, bw, 32);
                l.card(x, 404, width, 116);
                l.put(PREFERENCES_LABEL, left, 414, inner, 22);
                let cell = (inner - 12) / 2;
                l.put(TOGGLE_NAV, left, 440, cell, 32);
                l.put(TOGGLE_THEME, left + cell + 12, 440, cell, 32);
                l.put(TOOLS_FLOWS, left, 478, cell, 32);
                l.put(EXIT, left + cell + 12, 478, cell, 32);
            }
        }
        l
    }
}

impl App {
    pub(super) unsafe fn navigate(&mut self, h: HWND, page: Page) {
        unsafe {
            if self.page == page {
                return;
            }
            let returning = self.page == Page::Report && self.report_origin == Page::Connections;
            let previous = self.page.tab(self.prefs.connections_tab);
            self.page = page;
            self.scroll = 0;
            self.set(PAGE_TITLE, page.label());
            self.layout(h);
            if page == Page::Connections {
                self.filter(!returning);
            }
            let active = page.tab(self.prefs.connections_tab);
            let focus = match page {
                Page::Report => REPORT,
                Page::Connections if returning => FLOWS,
                _ => active as usize,
            };
            windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus(self.h(focus));
            // WS_CLIPCHILDREN excludes both buttons from the parent paint.
            for tab in [previous, active] {
                InvalidateRect(self.h(tab as usize), null(), 0);
            }
        }
    }
    pub(super) unsafe fn scroll_command(&mut self, h: HWND, command: u32) {
        unsafe {
            let (_, height, _) = Self::size(h);
            let mut info: SCROLLINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<SCROLLINFO>() as u32;
            info.fMask = SIF_TRACKPOS;
            GetScrollInfo(h, SB_VERT, &mut info);
            self.scroll = match command as i32 {
                SB_LINEUP => self.scroll - 40,
                SB_LINEDOWN => self.scroll + 40,
                SB_PAGEUP => self.scroll - (height - 80).max(40),
                SB_PAGEDOWN => self.scroll + (height - 80).max(40),
                SB_TOP => 0,
                SB_BOTTOM => 540,
                SB_THUMBTRACK | SB_THUMBPOSITION => info.nTrackPos,
                _ => self.scroll,
            };
            self.layout(h);
        }
    }
    pub(super) unsafe fn reveal_focus(&mut self, h: HWND) {
        unsafe {
            let focus = windows_sys::Win32::UI::Input::KeyboardAndMouse::GetFocus();
            if !self.controls.iter().any(|c| c.window == focus) {
                return;
            }
            let mut rect: RECT = std::mem::zeroed();
            GetWindowRect(focus, &mut rect);
            let mut point = POINT { x: 0, y: rect.top };
            ScreenToClient(h, &mut point);
            let (_, height, dpi) = Self::size(h);
            let top = point.y * 96 / dpi;
            let bottom = top + (rect.bottom - rect.top) * 96 / dpi;
            let delta = if top < 0 {
                top - 4
            } else if bottom > height {
                bottom - height + 4
            } else {
                0
            };
            if delta != 0 {
                self.scroll += delta;
                self.layout(h);
            }
        }
    }
    pub(super) unsafe fn layout(&mut self, h: HWND) {
        unsafe {
            let (w, height, dpi) = Self::size(h);
            self.scroll = self.scroll.clamp(0, (540 - height).max(0));
            let info = SCROLLINFO {
                cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
                fMask: SIF_RANGE | SIF_PAGE | SIF_POS | SIF_DISABLENOSCROLL,
                nMin: 0,
                nMax: height.max(540) - 1,
                nPage: height.max(1) as u32,
                nPos: self.scroll,
                ..std::mem::zeroed()
            };
            SetScrollInfo(h, SB_VERT, &info, 1);
            let layout = Layout::viewport(
                self.page,
                self.prefs.connections_tab,
                w,
                height,
                self.scroll,
            );
            self.chart = layout.chart.map(|area| area.pixels(dpi));
            for c in &self.controls {
                if !layout
                    .items
                    .iter()
                    .any(|(id, _)| *id == c.id && (*id != EMPTY || self.rows.is_empty()))
                    && GetWindowLongPtrW(c.window, GWL_STYLE) as u32 & WS_VISIBLE != 0
                {
                    ShowWindow(c.window, SW_HIDE);
                }
            }
            // The dialog manager uses sibling order for Tab and native field labels.
            let mut previous = HWND_TOP;
            for (id, area) in &layout.items {
                if *id == EMPTY && !self.rows.is_empty() {
                    continue;
                }
                let r = area.pixels(dpi);
                let child = self.h(*id);
                SetWindowPos(
                    child,
                    previous,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
                previous = child;
            }
            if self.page == Page::Connections {
                let list = self.h(FLOWS);
                let mut r: RECT = std::mem::zeroed();
                GetClientRect(list, &mut r);
                let fixed = [54, 0, 68, 58, 114, 74, 74, 94, 94];
                for (i, width) in fixed.iter().enumerate() {
                    let px = if i == 1 {
                        (r.right - fixed.iter().sum::<i32>() * dpi / 96 - 4).max(96 * dpi / 96)
                    } else {
                        width * dpi / 96
                    };
                    SendMessageW(list, LVM_SETCOLUMNWIDTH, i, px as isize);
                }
                if self.rows.is_empty() {
                    SetWindowPos(
                        self.h(EMPTY),
                        HWND_TOP,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE,
                    );
                }
            }
            RedrawWindow(h, null(), null_mut(), RDW_INVALIDATE | RDW_ALLCHILDREN);
        }
    }
    pub(super) unsafe fn paint(&self, h: HWND) {
        unsafe {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let dc = BeginPaint(h, &mut ps);
            theme::buffered(dc, &ps.rcPaint, |dc| {
                let (w, height, dpi) = Self::size(h);
                let chart_only = self.chart.is_some_and(|r| EqualRect(&r, &ps.rcPaint) != 0);
                if chart_only {
                    FillRect(dc, &ps.rcPaint, self.theme.brushes[1]);
                } else {
                    let l = Layout::viewport(
                        self.page,
                        self.prefs.connections_tab,
                        w,
                        height,
                        self.scroll,
                    );
                    FillRect(dc, &ps.rcPaint, self.theme.brushes[0]);
                    FillRect(dc, &l.rail.pixels(dpi), self.theme.brushes[1]);
                    for area in l.cards {
                        self.theme.card(dc, area.pixels(dpi), 14 * dpi / 96);
                    }
                }
                if let Some(rect) = self.chart
                    && self.traffic.has_traffic()
                {
                    self.theme.chart(dc, rect, &self.traffic.samples, dpi);
                }
            });
            EndPaint(h, &ps);
        }
    }
}
