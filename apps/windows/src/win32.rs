//! Native controls own editing, focus, keyboard navigation and accessibility.
//! The UI only renders confirmed control snapshots; proxy state lives in the daemon.
mod actions;
mod connections;
mod diagnostics;
mod forms;
mod history;
mod layout;
mod network_editor;
mod pages;
mod preferences;
mod profiles;
mod rule_editor;
mod snapshot;
mod theme;
mod worker;
use crate::dashboard::{Traffic, quantity};
use pages::Page;
use passgo_control::{Command, FlowView, Snapshot, Strategy};
use preferences::Preferences;
use std::{
    ffi::OsString,
    os::windows::ffi::OsStringExt,
    ptr::{null, null_mut},
};
use theme::Theme;
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::{
        LibraryLoader::*,
        SystemServices::{SS_CENTER, SS_LEFT, SS_NOPREFIX},
    },
    UI::{
        Controls::{Dialogs::*, *},
        HiDpi::*,
        Input::KeyboardAndMouse::EnableWindow,
        Shell::*,
        WindowsAndMessaging::*,
    },
};
use worker::{Reply, Work};

const UPDATE: u32 = WM_APP + 1;
const TRAY: u32 = WM_APP + 2;
const CONNECT: usize = 101;
const APPLY: usize = 102;
const BROWSE: usize = 103;
const SELECT: usize = 105;
const EXIT: usize = 106;
const NODE: usize = 107;
const PROFILE: usize = 108;
const DIAGNOSTICS: usize = 109;
const EDIT: usize = 110;
const UPDATE_RULES: usize = 111;
const APPLY_FAMILY: usize = 112;
const APPLY_LIMIT: usize = 113;
const ADAPTIVE: usize = 114;
const CLOSE_FLOW: usize = 115;
const LIMIT: usize = 210;
const FAMILY: usize = 209;
const PATH: usize = 201;
const NODES: usize = 202;
const GROUPS: usize = 212;
const NODE_STRATEGY: usize = 203;
const PROTOCOL: usize = 204;
const STRATEGY: usize = 205;
const PROFILES: usize = 206;
const FILTER: usize = 207;
const FLOWS: usize = 208;
const TITLE: usize = 301;
const DETAIL: usize = 302;
const COUNT: usize = 304;
const EMPTY: usize = 305;
const RULE_NOTE: usize = 306;
const PAGE_TITLE: usize = 307;
const STATE_SUMMARY: usize = 308;
const UP_RATE: usize = 309;
const DOWN_RATE: usize = 310;
const UP_TOTAL: usize = 311;
const DOWN_TOTAL: usize = 312;
const NODE_CURRENT: usize = 313;
const PROTOCOL_CURRENT: usize = 314;
const PROBE_RESULT: usize = 315;
const BRAND: usize = 400;
const BUILD_VERSION: usize = 401;
const BUILD_LABEL: &str = match option_env!("PASSGO_LABEL") {
    Some(label) => label,
    None => concat!(env!("CARGO_PKG_VERSION"), "-dev"),
};
const CONFIG_LABEL: usize = 403;
const CONFIG_HINT: usize = 404;
const NODE_GROUP: usize = 405;
const PROTOCOL_GROUP: usize = 407;
const TEMPLATE_LABEL: usize = 408;
const LIMIT_LABEL: usize = 410;
const NETWORK_LABEL: usize = 411;
const CORE_LABEL: usize = 412;
const FAMILY_LABEL: usize = 413;
const MODE_LABEL: usize = 414;
const UP_LABEL: usize = 415;
const DOWN_LABEL: usize = 416;
const TREND_LABEL: usize = 417;
const MODE_RULE: usize = 116;
const MODE_GLOBAL: usize = 117;
const MODE_DIRECT: usize = 118;
const TEST_NODE: usize = 119;
const DASH_FLOWS: usize = 120;
const TOGGLE_NAV: usize = 121;
const TOGGLE_THEME: usize = 122;
const TOOLS_FLOWS: usize = 123;
const DOWNLOAD: usize = 124;
const SCAN: usize = 125;
const SUBSCRIPTION: usize = 211;
const SUBSCRIPTION_LABEL: usize = 418;
const ADVANCED: usize = 126;
const RULE_EDITOR: usize = 129;
const SYSTEM_PROXY: usize = 130;
const RELEASE_MEMORY: usize = 128;
const CLEAR_DNS_CACHE: usize = 135;
const RESET_DRAFT: usize = 131;
const REPORT: usize = 132;
const BACK: usize = 133;
const FLOW_DETAIL: usize = 134;
const FLOW_FIRST: usize = 1001;
const FLOW_NEXT: usize = 1002;
const UPDATE_SUBSCRIPTION: usize = 127;
const SUBSCRIPTION_STATUS: usize = 419;
const PREFERENCES_LABEL: usize = 420;

struct Control {
    id: usize,
    window: HWND,
    font: usize,
    surface: bool,
    muted: bool,
    caption: Option<String>,
}
struct App {
    page: Page,
    scroll: i32,
    prefs: Preferences,
    traffic: Traffic,
    tx: tokio::sync::mpsc::Sender<Work>,
    rx: worker::outbox::Receiver,
    snapshot: Option<Snapshot>,
    controls: Vec<Control>,
    rows: Vec<FlowView>,
    sort: connections::Sort,
    report_origin: Page,
    report_diagnostics: bool,
    chart: Option<RECT>,
    theme: Theme,
    tray: NOTIFYICONDATAW,
    small_icon: HICON,
    pending: bool,
    measuring: bool,
    forms: forms::Forms,
    visible: bool,
    visibility: std::sync::Arc<std::sync::atomic::AtomicBool>,
    smoke: bool,
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

pub fn run() {
    let mut endpoint = r"\\.\pipe\passgo-control".to_string();
    let mut config = String::new();
    let mut smoke = false;
    let mut ephemeral = false;
    let mut background_test = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--endpoint" => endpoint = args.next().unwrap_or_default(),
            "--config" => config = args.next().unwrap_or_default(),
            "--smoke-test" => smoke = true,
            "--temporary-ui" => ephemeral = true,
            "--test-window" => {
                ephemeral = true;
                background_test = true;
            }
            _ => {}
        }
    }
    let (tx, commands) = tokio::sync::mpsc::channel(8);
    let (results, rx) = worker::outbox::channel();
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        InitCommonControlsEx(&INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_LISTVIEW_CLASSES | ICC_STANDARD_CLASSES,
        });
        let instance = GetModuleHandleW(null());
        let icon = LoadImageW(instance, 1usize as _, IMAGE_ICON, 48, 48, 0) as HICON;
        let small_icon = LoadImageW(instance, 1usize as _, IMAGE_ICON, 20, 20, 0) as HICON;
        let class = wide("PassGoDesktop");
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hIcon: icon,
            lpszClassName: class.as_ptr(),
            ..std::mem::zeroed()
        };
        if RegisterClassW(&wc) == 0 {
            return;
        }
        let prefs = Preferences::load(ephemeral || smoke);
        let mut app = Box::new(App {
            page: Page::Dashboard,
            scroll: 0,
            traffic: Traffic::default(),
            theme: Theme::new(96, prefs.dark()),
            prefs,
            tx,
            rx,
            snapshot: None,
            controls: vec![],
            rows: vec![],
            sort: Default::default(),
            report_origin: Page::Tools,
            report_diagnostics: false,
            chart: None,
            tray: std::mem::zeroed(),
            small_icon,
            pending: false,
            measuring: false,
            forms: forms::Forms::default(),
            visible: true,
            visibility: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
            smoke,
        });
        let dpi = GetDpiForSystem() as i32;
        let mut work: RECT = std::mem::zeroed();
        SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut work as *mut _ as _, 0);
        let width = (1020 * dpi / 96).min(work.right - work.left);
        let height = (720 * dpi / 96).min(work.bottom - work.top);
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            wide(&format!("PassGo · 代理控制台 · v{BUILD_LABEL}")).as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN | WS_VSCROLL,
            work.left + (work.right - work.left - width) / 2,
            work.top + (work.bottom - work.top - height) / 2,
            width,
            height,
            null_mut(),
            null_mut(),
            instance,
            (&mut *app as *mut App).cast(),
        );
        if hwnd.is_null() {
            return;
        }
        if !config.is_empty() {
            app.remember_profile(&config);
        }
        SendMessageW(hwnd, WM_SETICON, ICON_SMALL as usize, small_icon as isize);
        worker::start(
            endpoint,
            hwnd as usize,
            commands,
            results,
            app.visibility.clone(),
        );
        let buffered = BufferedPaintInit() >= 0;
        ShowWindow(
            hwnd,
            if smoke || background_test {
                SW_HIDE
            } else {
                SW_SHOW
            },
        );
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            if IsDialogMessageW(hwnd, &msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            } else if msg.message == WM_KEYDOWN {
                app.reveal_focus(hwnd);
            }
        }
        if buffered {
            BufferedPaintUnInit();
        }
        DestroyIcon(icon);
        DestroyIcon(small_icon);
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_NCCREATE {
            SetWindowLongPtrW(
                hwnd,
                GWLP_USERDATA,
                (*(l as *const CREATESTRUCTW)).lpCreateParams as isize,
            );
        }
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
        if ptr.is_null() {
            return DefWindowProcW(hwnd, msg, w, l);
        }
        let app = &mut *ptr;
        match msg {
            WM_CREATE => {
                app.create(hwnd);
                if app.smoke {
                    SetTimer(hwnd, 1, 300, None);
                }
                0
            }
            WM_TIMER if app.smoke => {
                DestroyWindow(hwnd);
                0
            }
            UPDATE => {
                while let Ok(result) = app.rx.try_recv() {
                    match result {
                        worker::Event::Overflow => {
                            app.pending = false;
                            app.measuring = false;
                            app.update(
                                hwnd,
                                Reply {
                                    operation: false,
                                    measurement: false,
                                    result: Err("界面回执积压，操作结果须只读核对".into()),
                                },
                            );
                            let _ = app.tx.try_send(Work::Control(Command::Snapshot));
                        }
                        worker::Event::Core(reply) => app.update(hwnd, *reply),
                        worker::Event::Download(result) => {
                            app.pending = false;
                            match result {
                                Ok(path) => {
                                    app.remember_profile(&path.to_string_lossy());
                                    app.set(DETAIL, "已下载到所选文件，可编辑或应用配置");
                                }
                                Err(message) => app.set(DETAIL, &message),
                            }
                            app.enable();
                        }
                        worker::Event::Scan(url) => {
                            app.pending = false;
                            if let Some(url) = url {
                                app.set(SUBSCRIPTION, &url);
                                app.set(DETAIL, "已读出订阅地址，可下载配置");
                            } else {
                                app.set(
                                    DETAIL,
                                    "未能读出唯一的 HTTPS 订阅二维码，请选择清晰的 PNG 图片",
                                );
                            }
                            app.enable();
                        }
                    }
                }
                0
            }
            WM_COMMAND => {
                app.command(hwnd, w & 0xffff, (w >> 16) as u32);
                0
            }
            WM_VSCROLL if l == 0 => {
                app.scroll_command(hwnd, w as u32 & 0xffff);
                0
            }
            WM_MOUSEWHEEL => {
                app.scroll = app
                    .scroll
                    .saturating_sub(((w >> 16) as i16 as i32) / 120 * 40);
                app.layout(hwnd);
                0
            }
            WM_SIZE => {
                app.visibility(
                    hwnd,
                    w as u32 != SIZE_MINIMIZED && IsWindowVisible(hwnd) != 0,
                );
                app.layout(hwnd);
                0
            }
            WM_SHOWWINDOW => {
                app.visibility(hwnd, w != 0);
                0
            }
            WM_GETMINMAXINFO => {
                let info = &mut *(l as *mut MINMAXINFO);
                let dpi = GetDpiForWindow(hwnd) as i32;
                let work = layout::work_area(hwnd);
                info.ptMinTrackSize.x = (640 * dpi / 96).min(work.right - work.left);
                info.ptMinTrackSize.y = (544 * dpi / 96).min(work.bottom - work.top);
                0
            }
            WM_DPICHANGED => {
                let r = &*(l as *const RECT);
                app.fonts(hwnd, (w & 0xffff) as u32);
                let work = layout::work_area(hwnd);
                let width = (r.right - r.left).min(work.right - work.left);
                let height = (r.bottom - r.top).min(work.bottom - work.top);
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    r.left.clamp(work.left, work.right - width),
                    r.top.clamp(work.top, work.bottom - height),
                    width,
                    height,
                    SWP_NOZORDER,
                );
                app.layout(hwnd);
                0
            }
            WM_SETTINGCHANGE | WM_THEMECHANGED => {
                app.fonts(hwnd, GetDpiForWindow(hwnd));
                InvalidateRect(hwnd, null(), 1);
                0
            }
            WM_PAINT => {
                app.paint(hwnd);
                0
            }
            WM_ERASEBKGND => 1,
            WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
                SetTextColor(w as HDC, app.theme.ink);
                SetBkColor(w as HDC, app.theme.surface);
                app.theme.brushes[1] as isize
            }
            WM_CTLCOLORSTATIC => {
                let c = app.controls.iter().find(|c| c.window == l as HWND);
                let dc = w as HDC;
                SetBkMode(dc, TRANSPARENT as i32);
                SetTextColor(
                    dc,
                    if c.is_some_and(|c| c.muted) {
                        app.theme.muted
                    } else {
                        app.theme.ink
                    },
                );
                app.theme.brushes[usize::from(c.is_some_and(|c| c.surface))] as isize
            }
            WM_DRAWITEM => {
                let draw = &*(l as *const DRAWITEMSTRUCT);
                app.theme.button(
                    draw,
                    app.highlight(draw.CtlID as usize),
                    GetDpiForWindow(hwnd) as i32,
                );
                1
            }
            WM_NOTIFY => {
                let header = &*(l as *const NMHDR);
                if header.hwndFrom == app.h(FLOWS) {
                    match header.code {
                        LVN_GETDISPINFOW => app.cell(l as *mut NMLVDISPINFOW),
                        LVN_COLUMNCLICK => {
                            app.sort.toggle((*(l as *const NMLISTVIEW)).iSubItem);
                            app.filter(false);
                        }
                        LVN_ITEMACTIVATE => {
                            PostMessageW(hwnd, WM_COMMAND, FLOW_DETAIL, 0);
                        }
                        _ => {}
                    }
                }
                0
            }
            WM_CLOSE => {
                ShowWindow(hwnd, SW_HIDE);
                0
            }
            TRAY => {
                match l as u32 {
                    WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                        ShowWindow(hwnd, SW_RESTORE);
                        SetForegroundWindow(hwnd);
                    }
                    WM_RBUTTONUP => {
                        let command = app.menu(hwnd);
                        if command != 0 {
                            if command != EXIT && command != CONNECT {
                                ShowWindow(hwnd, SW_RESTORE);
                                SetForegroundWindow(hwnd);
                            }
                            PostMessageW(hwnd, WM_COMMAND, command, 0);
                        }
                    }
                    _ => {}
                }
                0
            }
            WM_DESTROY => {
                KillTimer(hwnd, 1);
                Shell_NotifyIconW(NIM_DELETE, &app.tray);
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, w, l),
        }
    }
}

impl App {
    fn h(&self, id: usize) -> HWND {
        self.controls
            .iter()
            .find(|c| c.id == id)
            .map_or(null_mut(), |c| c.window)
    }
    unsafe fn add(&mut self, parent: HWND, id: usize, class: &str, text: &str, style: u32) {
        assert!(
            !self.controls.iter().any(|control| control.id == id),
            "duplicate native control ID"
        );
        unsafe {
            let window = CreateWindowExW(
                if class == "EDIT" { WS_EX_CLIENTEDGE } else { 0 },
                wide(class).as_ptr(),
                wide(text).as_ptr(),
                WS_CHILD | WS_VISIBLE | style,
                0,
                0,
                1,
                1,
                parent,
                id as HMENU,
                GetModuleHandleW(null()),
                null(),
            );
            self.controls.push(Control {
                id,
                window,
                font: 0,
                surface: true,
                muted: false,
                caption: matches!(class, "STATIC" | "BUTTON").then(|| text.to_owned()),
            });
            SetWindowTheme(window, wide("Explorer").as_ptr(), null());
        }
    }
    unsafe fn label(
        &mut self,
        h: HWND,
        id: usize,
        text: &str,
        font: usize,
        surface: bool,
        muted: bool,
    ) {
        unsafe {
            self.add(h, id, "STATIC", text, SS_LEFT | SS_NOPREFIX);
        }
        if let Some(c) = self.controls.last_mut() {
            c.font = font;
            c.surface = surface;
            c.muted = muted;
        }
    }
    unsafe fn button(&mut self, h: HWND, id: usize, text: &str) {
        unsafe {
            self.add(h, id, "BUTTON", text, WS_TABSTOP | BS_OWNERDRAW as u32);
        }
    }
    unsafe fn combo(&mut self, h: HWND, id: usize, values: &[&str]) {
        unsafe {
            self.add(
                h,
                id,
                "COMBOBOX",
                "",
                WS_TABSTOP | CBS_DROPDOWNLIST as u32 | WS_VSCROLL,
            );
            for value in values {
                SendMessageW(self.h(id), CB_ADDSTRING, 0, wide(value).as_ptr() as isize);
            }
        }
    }
    unsafe fn create(&mut self, h: HWND) {
        unsafe {
            self.label(h, BRAND, "PassGo", 4, true, false);
            let version = BUILD_LABEL.split(' ').next().unwrap_or(BUILD_LABEL);
            self.label(h, BUILD_VERSION, &format!("v{version}"), 1, true, true);
            for page in Page::ALL {
                self.button(h, page as usize, page.label());
            }
            self.label(h, PAGE_TITLE, self.page.label(), 3, false, false);
            self.label(h, DETAIL, "正在连接后台核心…", 0, false, true);
            for (id, title, font, muted) in [
                (TITLE, "正在连接后台核心", 3, false),
                (STATE_SUMMARY, "等待状态快照", 0, true),
                (MODE_LABEL, "出站模式", 2, false),
                (UP_LABEL, "应用上传", 2, true),
                (DOWN_LABEL, "应用下载", 2, true),
                (UP_RATE, "—", 3, false),
                (DOWN_RATE, "—", 3, false),
                (UP_TOTAL, "累计 —", 1, true),
                (DOWN_TOTAL, "累计 —", 1, true),
                (TREND_LABEL, "近期速率　实线上传 · 虚线下载", 1, true),
                (NODE_GROUP, "节点策略组", 2, false),
                (NODE_CURRENT, "等待配置", 0, true),
                (PROTOCOL_GROUP, "协议策略组", 2, false),
                (PROTOCOL_CURRENT, "等待配置", 0, true),
                (PROBE_RESULT, "选择节点和协议后可测试响应延迟", 1, true),
                (CONFIG_LABEL, "本地配置", 2, false),
                (
                    CONFIG_HINT,
                    "节点与路由仅影响新连接，限额即时生效，监听变化需重启。",
                    0,
                    true,
                ),
                (TEMPLATE_LABEL, "规则模板", 2, false),
                (RULE_NOTE, "等待规则状态", 1, true),
                (NETWORK_LABEL, "网络与带宽", 2, false),
                (FAMILY_LABEL, "到节点地址族", 0, true),
                (LIMIT_LABEL, "上行 Mbit/s", 0, true),
                (CORE_LABEL, "内核与诊断", 2, false),
                (PREFERENCES_LABEL, "界面与快捷操作", 2, false),
            ] {
                self.label(h, id, title, font, true, muted);
            }
            for (id, title) in [
                (MODE_RULE, "规则"),
                (MODE_GLOBAL, "全局"),
                (MODE_DIRECT, "直连"),
                (DASH_FLOWS, "活动连接 · —"),
                (TEST_NODE, "测试所选节点"),
                (CONNECT, "连接核心"),
                (TOOLS_FLOWS, "查看活动连接"),
            ] {
                self.button(h, id, title);
            }
            self.button(
                h,
                TOGGLE_NAV,
                if self.prefs.connections_tab {
                    "将连接收入工具"
                } else {
                    "将连接加入侧栏"
                },
            );
            self.button(h, TOGGLE_THEME, self.prefs.theme_label());
            self.combo(h, FAMILY, &["自动", "仅 IPv4", "仅 IPv6"]);
            self.button(h, APPLY_FAMILY, "应用地址族");
            self.button(h, ADVANCED, "节点与网络配置");
            self.add(
                h,
                PATH,
                "COMBOBOX",
                "",
                WS_TABSTOP | WS_VSCROLL | CBS_DROPDOWN as u32 | CBS_AUTOHSCROLL as u32,
            );
            SendMessageW(
                self.h(PATH),
                CB_SETCUEBANNER,
                0,
                wide("选择客户端配置文件…").as_ptr() as isize,
            );
            self.button(h, BROWSE, "浏览…");
            self.button(h, EDIT, "编辑");
            self.button(h, RULE_EDITOR, "嵌套规则");
            self.button(h, APPLY, "应用配置");
            self.label(
                h,
                SUBSCRIPTION_LABEL,
                "订阅配置 · 首次下载与节点刷新",
                2,
                true,
                false,
            );
            self.add(
                h,
                SUBSCRIPTION,
                "EDIT",
                "",
                WS_TABSTOP | ES_AUTOHSCROLL as u32,
            );
            SendMessageW(self.h(SUBSCRIPTION), EM_SETLIMITTEXT, 4096, 0);
            SendMessageW(
                self.h(SUBSCRIPTION),
                EM_SETCUEBANNER,
                0,
                wide("输入订阅 URL 或从二维码读取…").as_ptr() as isize,
            );
            self.button(h, DOWNLOAD, "下载新版");
            self.button(h, SCAN, "读二维码");
            self.button(h, UPDATE_SUBSCRIPTION, "刷新订阅节点");
            self.label(h, SUBSCRIPTION_STATUS, "未配置自动订阅", 1, false, true);
            self.combo(h, GROUPS, &["默认节点策略"]);
            self.combo(h, NODES, &[]);
            let strategies = Strategy::ALL.map(Strategy::label);
            self.combo(h, NODE_STRATEGY, &strategies);
            self.button(h, NODE, "应用节点");
            self.combo(
                h,
                PROTOCOL,
                &["Anchor · 锚桥", "Quota · 时契", "Folio · 补页"],
            );
            self.combo(h, STRATEGY, &strategies);
            self.button(h, SELECT, "应用协议");
            self.combo(
                h,
                PROFILES,
                &[
                    "均衡 · 局域网直连，其余代理",
                    "全部代理 · 自定义规则优先",
                    "绕过中国大陆 · 需要 CN 规则集",
                ],
            );
            self.button(h, PROFILE, "应用模板");
            self.add(h, LIMIT, "EDIT", "", WS_TABSTOP | ES_AUTOHSCROLL as u32);
            SendMessageW(self.h(LIMIT), EM_SETLIMITTEXT, 16, 0);
            self.button(h, APPLY_LIMIT, "应用上限");
            self.button(h, ADAPTIVE, "开启大流退让");
            self.button(h, SYSTEM_PROXY, "启用系统代理");
            self.button(h, RELEASE_MEMORY, "释放空闲内存");
            self.button(h, CLEAR_DNS_CACHE, "清理 DNS 缓存");
            self.button(h, RESET_DRAFT, "重置本页草稿");
            self.label(h, COUNT, "0 条", 1, false, true);
            self.button(h, CLOSE_FLOW, "关闭所选连接");
            self.button(h, FLOW_DETAIL, "详情");
            self.button(h, FLOW_FIRST, "首页");
            self.button(h, FLOW_NEXT, "下一页");
            self.button(h, BACK, "返回");
            self.add(
                h,
                REPORT,
                "EDIT",
                "",
                WS_TABSTOP | WS_VSCROLL | (ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32,
            );
            self.add(h, FILTER, "EDIT", "", WS_TABSTOP | ES_AUTOHSCROLL as u32);
            SendMessageW(
                self.h(FILTER),
                EM_SETCUEBANNER,
                0,
                wide("筛选编号、直连/代理、协议或地址族…").as_ptr() as isize,
            );
            self.add(
                h,
                FLOWS,
                "SysListView32",
                "",
                WS_TABSTOP | LVS_REPORT | LVS_OWNERDATA | LVS_SHOWSELALWAYS | LVS_SINGLESEL,
            );
            for (i, title) in [
                "连接",
                "节点",
                "协议",
                "承载",
                "交付模式",
                "到节点",
                "到目标",
                "上传",
                "下载",
            ]
            .iter()
            .enumerate()
            {
                let mut title = wide(title);
                let col = LVCOLUMNW {
                    mask: LVCF_TEXT | LVCF_WIDTH | LVCF_SUBITEM,
                    pszText: title.as_mut_ptr(),
                    cx: 100,
                    iSubItem: i as i32,
                    ..std::mem::zeroed()
                };
                SendMessageW(
                    self.h(FLOWS),
                    LVM_INSERTCOLUMNW,
                    i,
                    &col as *const _ as isize,
                );
            }
            SendMessageW(
                self.h(FLOWS),
                LVM_SETEXTENDEDLISTVIEWSTYLE,
                0,
                (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER | LVS_EX_LABELTIP) as isize,
            );
            self.label(
                h,
                EMPTY,
                "暂无活动连接\r\n连接后，可在这里查看每条业务的实际协议与承载",
                0,
                true,
                true,
            );
            SetWindowLongPtrW(
                self.h(EMPTY),
                GWL_STYLE,
                (WS_CHILD | WS_VISIBLE | SS_CENTER | SS_NOPREFIX) as isize,
            );
            self.button(h, DIAGNOSTICS, "诊断");
            self.button(h, UPDATE_RULES, "更新规则");
            self.button(h, EXIT, "退出界面");
            self.tray = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: h,
                uID: 1,
                uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
                uCallbackMessage: TRAY,
                hIcon: self.small_icon,
                ..std::mem::zeroed()
            };
            let tip = wide("PassGo · 后台核心独立运行");
            self.tray.szTip[..tip.len()].copy_from_slice(&tip);
            if !self.smoke {
                Shell_NotifyIconW(NIM_ADD, &self.tray);
            }
            self.fonts(h, GetDpiForWindow(h));
            self.layout(h);
            self.enable();
        }
    }
    fn visibility(&mut self, h: HWND, visible: bool) {
        if self.visible != visible {
            if self.traffic.reset()
                && let Some(rect) = &self.chart
            {
                unsafe { InvalidateRect(h, rect, 0) };
            }
            self.visible = visible;
            self.visibility
                .store(visible, std::sync::atomic::Ordering::Release);
            let _ = self.tx.try_send(Work::Wake);
        }
    }
    unsafe fn fonts(&mut self, h: HWND, dpi: u32) {
        unsafe {
            let next = Theme::new(dpi, self.prefs.dark());
            use windows_sys::Win32::Graphics::Dwm::{
                DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
            };
            let dark = i32::from(next.dark);
            DwmSetWindowAttribute(
                h,
                DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
                (&dark as *const i32).cast(),
                4,
            );
            for c in &self.controls {
                SendMessageW(c.window, WM_SETFONT, next.fonts[c.font] as usize, 1);
            }
            for msg in [LVM_SETBKCOLOR, LVM_SETTEXTBKCOLOR] {
                SendMessageW(self.h(FLOWS), msg, 0, next.surface as isize);
            }
            SendMessageW(self.h(FLOWS), LVM_SETTEXTCOLOR, 0, next.ink as isize);
            self.theme = next;
        }
    }
    unsafe fn size(h: HWND) -> (i32, i32, i32) {
        unsafe {
            let dpi = GetDpiForWindow(h).max(96) as i32;
            let mut r: RECT = std::mem::zeroed();
            GetClientRect(h, &mut r);
            (r.right * 96 / dpi, r.bottom * 96 / dpi, dpi)
        }
    }
    unsafe fn set(&mut self, id: usize, value: &str) {
        let Some(control) = self.controls.iter_mut().find(|c| c.id == id) else {
            return;
        };
        let window = control.window;
        if let Some(caption) = &mut control.caption {
            if caption == value {
                return;
            }
            caption.clear();
            caption.push_str(value);
        } else if unsafe { text(window) } == value {
            return;
        }
        unsafe { SetWindowTextW(window, wide(value).as_ptr()) };
    }
    fn mode_button(&self) -> Option<usize> {
        match self.snapshot.as_ref()?.outbound_mode.as_str() {
            "rule" => Some(MODE_RULE),
            "global" => Some(MODE_GLOBAL),
            "direct" => Some(MODE_DIRECT),
            _ => None,
        }
    }
    fn highlight(&self, id: usize) -> bool {
        id == CONNECT
            || id == self.page.tab(self.prefs.connections_tab) as usize
            || Some(id) == self.mode_button()
    }
    /// Inputs that affect the enabled state of native controls.
    fn availability(&self) -> [bool; 6] {
        let snapshot = self.snapshot.as_ref();
        [
            !self.pending,
            snapshot.is_some(),
            snapshot.is_some_and(|s| s.running),
            snapshot.is_some_and(|s| s.running && !s.rule_update_running),
            self.mode_button().is_some(),
            snapshot.is_some_and(|s| {
                s.running && s.subscription_configured && !s.subscription_update_running
            }),
        ]
    }
    unsafe fn enable(&self) {
        unsafe {
            let [ready, connected, running, rules, modes, subscription] = self.availability();
            for id in [SCAN, DOWNLOAD] {
                EnableWindow(self.h(id), ready as i32);
            }
            for id in [
                CONNECT,
                APPLY,
                NODE,
                SELECT,
                PROFILE,
                APPLY_FAMILY,
                APPLY_LIMIT,
                ADAPTIVE,
                CLOSE_FLOW,
                RESET_DRAFT,
                RELEASE_MEMORY,
                CLEAR_DNS_CACHE,
            ] {
                EnableWindow(self.h(id), (ready && (id == CONNECT || connected)) as i32);
            }
            EnableWindow(self.h(UPDATE_RULES), (ready && rules) as i32);
            EnableWindow(self.h(FLOW_FIRST), connected as i32);
            EnableWindow(
                self.h(FLOW_NEXT),
                (connected
                    && self
                        .snapshot
                        .as_ref()
                        .is_some_and(|s| s.flows_next.is_some())) as i32,
            );
            EnableWindow(self.h(UPDATE_SUBSCRIPTION), (ready && subscription) as i32);
            for id in [MODE_RULE, MODE_GLOBAL, MODE_DIRECT] {
                EnableWindow(self.h(id), (ready && modes) as i32);
            }
            EnableWindow(
                self.h(TEST_NODE),
                (ready
                    && running
                    && !self.measuring
                    && self.snapshot.as_ref().is_some_and(|s| s.url_test.is_some()))
                    as i32,
            );
            EnableWindow(
                self.h(SYSTEM_PROXY),
                (ready
                    && self.snapshot.as_ref().is_some_and(|s| {
                        s.system_proxy != Some(false)
                            || s.running && !s.egress_managed && !s.tun_configured
                    })) as i32,
            );
            self.enable_forms();
        }
    }
    unsafe fn menu(&self, h: HWND) -> usize {
        unsafe {
            let menu = CreatePopupMenu();
            for page in [Page::Dashboard, Page::Proxies, Page::Connections] {
                AppendMenuW(menu, MF_STRING, page as usize, wide(page.label()).as_ptr());
            }
            AppendMenuW(menu, MF_STRING, DIAGNOSTICS, wide("诊断").as_ptr());
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
            AppendMenuW(
                menu,
                MF_STRING,
                CONNECT,
                wide(if self.snapshot.as_ref().is_some_and(|s| s.running) {
                    "断开代理"
                } else {
                    "连接代理"
                })
                .as_ptr(),
            );
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
            AppendMenuW(
                menu,
                MF_STRING,
                EXIT,
                wide("退出界面（保持后台运行）").as_ptr(),
            );
            let mut point: POINT = std::mem::zeroed();
            GetCursorPos(&mut point);
            SetForegroundWindow(h);
            let command = TrackPopupMenu(
                menu,
                TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
                point.x,
                point.y,
                0,
                h,
                null(),
            );
            DestroyMenu(menu);
            command as usize
        }
    }
}
unsafe fn text(h: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(h).clamp(0, 32767) as usize;
        let mut b = vec![0; len + 1];
        let n = GetWindowTextW(h, b.as_mut_ptr(), b.len() as i32);
        OsString::from_wide(&b[..n.max(0) as usize])
            .to_string_lossy()
            .into_owned()
    }
}
unsafe fn selection(h: HWND) -> usize {
    unsafe { SendMessageW(h, CB_GETCURSEL, 0, 0).max(0) as usize }
}
