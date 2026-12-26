//! Native window messages; confirmed state and actions live in their own modules.
use super::*;

pub(super) unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
) -> LRESULT {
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
                                    passive: false,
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
                    if l as HWND == app.h(TITLE) {
                        match app.snapshot.as_ref().map(|s| s.running) {
                            Some(true) => app.theme.positive,
                            Some(false) => app.theme.ink,
                            None => app.theme.attention,
                        }
                    } else if c.is_some_and(|c| c.muted) {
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
