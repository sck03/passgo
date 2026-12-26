//! Native offline editor. Core owns the schema and validation; this window only
//! renders fields and stages a new profile through the CLI's versioned API.
use super::*;
use passgo_control::profile::{Action, Request, Response, View};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    os::windows::process::CommandExt,
    path::PathBuf,
    process::{Command as Process, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{SetActiveWindow, SetFocus};

const GROUP: usize = 3000;
const SAVE: usize = 3001;
const CANCEL: usize = 3002;
const STATUS: usize = 3003;
const FIELD: usize = 3100;
const LABEL: usize = 6000;
const PREV: usize = 3004;
const NEXT: usize = 3005;
const PAGE: usize = 3006;
const HISTORY: usize = 3007;
const BACKUP: usize = 3008;
const VERIFY: usize = 3009;
const CLEAR_CACHE: usize = 3010;
pub(super) const HISTORY_DONE: u32 = WM_APP + 37;

struct Editor {
    path: PathBuf,
    view: Option<View>,
    controls: Vec<HWND>,
    group: usize,
    groups: Vec<String>,
    page: usize,
    font: HFONT,
    rx: mpsc::Receiver<Result<Response, String>>,
    tx: mpsc::Sender<Result<Response, String>>,
    pending: bool,
    output: Option<PathBuf>,
    saved: Option<PathBuf>,
    verify_path: Option<PathBuf>,
    staged: Option<Action>,
}

pub(super) fn exchange(path: PathBuf, action: Action) -> Result<Response, String> {
    let next_path = match &action {
        Action::Save {
            output: Some(output),
            ..
        } => PathBuf::from(output),
        _ => path.clone(),
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    passgo_control::profile::transfer::exchange(action, |action| {
        if Instant::now() >= deadline {
            return Err("配置读取超时".into());
        }
        let target = if matches!(action, Action::InspectPage { .. }) {
            next_path.clone()
        } else {
            path.clone()
        };
        exchange_one(target, action)
    })
}
pub(super) fn backup(path: PathBuf) -> Result<Response, String> {
    let deadline = Instant::now() + Duration::from_secs(60);
    passgo_control::profile::transfer::export(&mut |action| {
        if Instant::now() >= deadline {
            return Err("配置读取超时".into());
        }
        exchange_one(path.clone(), action)
    })
}
fn exchange_one(path: PathBuf, action: Action) -> Result<Response, String> {
    if let Action::Draft {
        kind,
        document,
        selection,
        edit,
    } = action
    {
        return passgo_control::profile::rules::present(kind, document, selection, edit)
            .map(|rule| Response {
                rule: Some(rule),
                ..Response::empty()
            })
            .map_err(str::to_owned);
    }
    let run = || -> Option<Response> {
        let exe = std::env::current_exe().ok()?.with_file_name("passgo.exe");
        let mut child = Process::new(exe)
            .arg("edit-profile")
            .arg("--config")
            .arg(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(0x08000000)
            .spawn()
            .ok()?;
        let input = serde_json::to_vec(&Request { version: 1, action }).ok()?;
        let mut stdin = child.stdin.take()?;
        let writer = std::thread::spawn(move || stdin.write_all(&input));
        let stdout = child.stdout.take()?;
        let reader = std::thread::spawn(move || {
            let mut bytes = Vec::new();
            stdout.take(65537).read_to_end(&mut bytes).ok()?;
            (bytes.len() <= 65536).then_some(bytes)
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(25))
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
            }
        };
        let written = writer.join().ok()?.is_ok();
        let bytes = reader.join().ok()??;
        if !written || !status?.success() {
            return None;
        }
        serde_json::from_slice(&bytes).ok()
    };
    run().ok_or_else(|| "配置操作未确认，请检查文件及同目录核心程序；不要重复覆盖文件".into())
}

impl Editor {
    unsafe fn fonts(&mut self, h: HWND) {
        unsafe {
            let next = CreateFontW(
                -(14 * GetDpiForWindow(h) as i32 / 96),
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                OUT_DEFAULT_PRECIS as u32,
                CLIP_DEFAULT_PRECIS as u32,
                DEFAULT_QUALITY as u32,
                DEFAULT_PITCH as u32,
                wide("Segoe UI").as_ptr(),
            );
            for control in &self.controls {
                SendMessageW(*control, WM_SETFONT, next as usize, 1);
            }
            if !self.font.is_null() {
                DeleteObject(self.font as _);
            }
            self.font = next;
        }
    }
    fn request(&mut self, action: Action) {
        self.pending = true;
        if let Action::Save {
            output: Some(output),
            ..
        } = &action
        {
            self.verify_path = Some(PathBuf::from(output));
        }
        let path = if matches!(action, Action::Verify { .. }) {
            self.verify_path.as_ref().unwrap_or(&self.path).clone()
        } else {
            self.path.clone()
        };
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(exchange(path, action));
        });
    }
    unsafe fn add(&mut self, h: HWND, id: usize, class: &str, text: &str, style: u32) -> HWND {
        unsafe {
            let c = CreateWindowExW(
                if class == "EDIT" { WS_EX_CLIENTEDGE } else { 0 },
                wide(class).as_ptr(),
                wide(text).as_ptr(),
                WS_CHILD | WS_VISIBLE | style,
                0,
                0,
                1,
                1,
                h,
                id as _,
                GetModuleHandleW(std::ptr::null()),
                std::ptr::null(),
            );
            SendMessageW(c, WM_SETFONT, self.font as usize, 1);
            self.controls.push(c);
            c
        }
    }
    unsafe fn layout(&mut self, h: HWND) {
        unsafe {
            let dpi = GetDpiForWindow(h) as i32;
            let s = |v: i32| v * dpi / 96;
            let mut rect: RECT = std::mem::zeroed();
            GetClientRect(h, &mut rect);
            let width = rect.right * 96 / dpi;
            let height = rect.bottom * 96 / dpi;
            let place = |id: usize, x, y, w, hh| {
                MoveWindow(GetDlgItem(h, id as i32), s(x), s(y), s(w), s(hh), 1);
            };
            place(GROUP, 20, 12, width - 280, 150);
            place(BACKUP, width - 250, 12, 110, 28);
            place(HISTORY, width - 130, 12, 110, 28);
            place(STATUS, 20, 50, width - 40, 54);
            let multiline = self.view.as_ref().is_some_and(|v| {
                v.fields
                    .iter()
                    .any(|f| self.groups.get(self.group) == Some(&f.group) && f.input == "lines")
            });
            let row_height = if multiline { 92 } else { 46 };
            let capacity = ((height - 238) / row_height).max(1) as usize;
            let count = self.view.as_ref().map_or(0, |v| {
                v.fields
                    .iter()
                    .filter(|f| f.group == self.groups[self.group])
                    .count()
            });
            let pages = count.div_ceil(capacity).max(1);
            self.page = self.page.min(pages - 1);
            let mut index = 0;
            let mut row = 0;
            if let Some(view) = &self.view {
                for (i, field) in view.fields.iter().enumerate() {
                    let in_group = field.group == self.groups[self.group];
                    let shown = in_group && index / capacity == self.page;
                    if in_group {
                        index += 1;
                    }
                    ShowWindow(
                        GetDlgItem(h, (FIELD + i) as i32),
                        if shown { SW_SHOW } else { SW_HIDE },
                    );
                    ShowWindow(
                        GetDlgItem(h, (LABEL + i) as i32),
                        if shown && !field.boolean {
                            SW_SHOW
                        } else {
                            SW_HIDE
                        },
                    );
                    if shown {
                        let y = 108 + row * 46;
                        place(LABEL + i, 20, y, width - 40, 19);
                        place(
                            FIELD + i,
                            20,
                            if field.boolean { y + 8 } else { y + 20 },
                            width - 40,
                            if !field.choices.is_empty() {
                                160
                            } else if multiline {
                                42
                            } else {
                                25
                            },
                        );
                        row += if multiline { 2 } else { 1 };
                    }
                }
            }
            place(PREV, 20, height - 82, 90, 28);
            place(CLEAR_CACHE, 20, height - 118, 190, 28);
            EnableWindow(
                GetDlgItem(h, CLEAR_CACHE as i32),
                i32::from(!self.pending && self.view.is_some()),
            );
            place(PAGE, 120, height - 78, width - 240, 22);
            place(NEXT, width - 110, height - 82, 90, 28);
            SetWindowTextW(
                GetDlgItem(h, PAGE as i32),
                wide(&format!(
                    "第 {} / {} 页 · 本组 {}–{} / {} 项",
                    self.page + 1,
                    pages,
                    if count == 0 {
                        0
                    } else {
                        self.page * capacity + 1
                    },
                    ((self.page + 1) * capacity).min(count),
                    count
                ))
                .as_ptr(),
            );
            EnableWindow(GetDlgItem(h, PREV as i32), i32::from(self.page > 0));
            EnableWindow(GetDlgItem(h, NEXT as i32), i32::from(self.page + 1 < pages));
            place(SAVE, 20, height - 44, 190, 30);
            place(VERIFY, 220, height - 44, 110, 30);
            place(CANCEL, width - 110, height - 44, 90, 30);
        }
    }
    unsafe fn focus_field(&mut self, h: HWND, key: &str) {
        unsafe {
            let Some(view) = &self.view else { return };
            let Some(index) = view.fields.iter().position(|f| f.key == key) else {
                return;
            };
            let group = view.fields[index].group.clone();
            self.group = self.groups.iter().position(|g| g == &group).unwrap_or(0);
            let position = view.fields[..index]
                .iter()
                .filter(|f| f.group == group)
                .count();
            let multiline = view
                .fields
                .iter()
                .any(|f| f.group == group && f.input == "lines");
            let mut rect: RECT = std::mem::zeroed();
            GetClientRect(h, &mut rect);
            let height = rect.bottom * 96 / GetDpiForWindow(h) as i32;
            let capacity = ((height - 238) / if multiline { 92 } else { 46 }).max(1) as usize;
            self.page = position / capacity;
            SendMessageW(GetDlgItem(h, GROUP as i32), CB_SETCURSEL, self.group, 0);
            self.layout(h);
            SetFocus(GetDlgItem(h, (FIELD + index) as i32));
        }
    }
    unsafe fn populate(&mut self, h: HWND, view: View) {
        unsafe {
            self.groups.clear();
            SendMessageW(GetDlgItem(h, GROUP as i32), CB_RESETCONTENT, 0, 0);
            for field in &view.fields {
                if !self.groups.contains(&field.group) {
                    self.groups.push(field.group.clone());
                    SendMessageW(
                        GetDlgItem(h, GROUP as i32),
                        CB_ADDSTRING,
                        0,
                        wide(&if let Some(number) = field
                            .group
                            .strip_prefix("节点 ")
                            .and_then(|n| n.parse::<usize>().ok())
                        {
                            view.nodes.get(number.saturating_sub(1)).map_or_else(
                                || "添加节点".into(),
                                |node| format!("节点：{}", node.name),
                            )
                        } else {
                            field.group.clone()
                        })
                        .as_ptr() as isize,
                    );
                }
            }
            SendMessageW(GetDlgItem(h, GROUP as i32), CB_SETCURSEL, 0, 0);
            self.group = 0;
            self.page = 0;
            for (i, field) in view.fields.iter().enumerate() {
                self.add(h, LABEL + i, "STATIC", &field.label, 0);
                let c = self.add(
                    h,
                    FIELD + i,
                    if field.boolean {
                        "BUTTON"
                    } else if !field.choices.is_empty() {
                        "COMBOBOX"
                    } else {
                        "EDIT"
                    },
                    if field.boolean {
                        &field.label
                    } else {
                        &field.value
                    },
                    WS_TABSTOP
                        | if field.boolean {
                            BS_AUTOCHECKBOX as u32
                        } else if !field.choices.is_empty() {
                            CBS_DROPDOWNLIST as u32 | WS_VSCROLL
                        } else if field.input == "lines" {
                            ES_MULTILINE as u32
                                | ES_AUTOVSCROLL as u32
                                | ES_WANTRETURN as u32
                                | WS_VSCROLL
                        } else if field.input == "password" {
                            ES_AUTOHSCROLL as u32 | ES_PASSWORD as u32
                        } else if field.input == "number" {
                            ES_AUTOHSCROLL as u32 | ES_NUMBER as u32
                        } else {
                            ES_AUTOHSCROLL as u32
                        },
                );
                if field.boolean {
                    SendMessageW(c, BM_SETCHECK, usize::from(field.value == "true"), 0);
                } else if !field.choices.is_empty() {
                    for choice in &field.choices {
                        SendMessageW(c, CB_ADDSTRING, 0, wide(choice).as_ptr() as isize);
                    }
                    if let Some(index) = field
                        .choices
                        .iter()
                        .position(|choice| choice == &field.value)
                    {
                        SendMessageW(c, CB_SETCURSEL, index, 0);
                    }
                } else {
                    SendMessageW(c, EM_SETLIMITTEXT, 8192, 0);
                }
            }
            self.view = Some(view);
            for id in [SAVE, CANCEL] {
                SetWindowPos(
                    GetDlgItem(h, id as i32),
                    HWND_BOTTOM,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
            self.layout(h);
            SetWindowTextW(GetDlgItem(h,STATUS as i32),wide("保存为新文件后可在配置页应用。监听、TUN 或持久文件变化需重启核心。系统路由不会在此修改。").as_ptr());
        }
    }
}

unsafe extern "system" fn procedure(h: HWND, msg: u32, w: usize, l: isize) -> isize {
    unsafe {
        if msg == WM_NCCREATE {
            let cs = &*(l as *const CREATESTRUCTW);
            SetWindowLongPtrW(h, GWLP_USERDATA, cs.lpCreateParams as isize);
        }
        let pointer = GetWindowLongPtrW(h, GWLP_USERDATA) as *mut Editor;
        if pointer.is_null() {
            return DefWindowProcW(h, msg, w, l);
        }
        let app = &mut *pointer;
        match msg {
            WM_GETMINMAXINFO => {
                let info = &mut *(l as *mut MINMAXINFO);
                let dpi = GetDpiForWindow(h) as i32;
                let area = super::layout::work_area(h);
                info.ptMinTrackSize.x = (480 * dpi / 96).min(area.right - area.left);
                info.ptMinTrackSize.y = (360 * dpi / 96).min(area.bottom - area.top);
                0
            }
            WM_CREATE => {
                app.fonts(h);
                app.add(
                    h,
                    GROUP,
                    "COMBOBOX",
                    "",
                    WS_TABSTOP | CBS_DROPDOWNLIST as u32 | WS_VSCROLL,
                );
                app.add(h, STATUS, "STATIC", "正在读取配置…", 0);
                app.add(
                    h,
                    SAVE,
                    "BUTTON",
                    "保存为新配置…",
                    WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
                );
                app.add(h, CANCEL, "BUTTON", "取消", WS_TABSTOP);
                app.add(h, PREV, "BUTTON", "上一页", WS_TABSTOP);
                app.add(h, NEXT, "BUTTON", "下一页", WS_TABSTOP);
                app.add(h, PAGE, "STATIC", "", 0);
                app.add(h, HISTORY, "BUTTON", "历史恢复…", WS_TABSTOP);
                app.add(h, BACKUP, "BUTTON", "导出备份…", WS_TABSTOP);
                app.add(h, VERIFY, "BUTTON", "只读核对", WS_TABSTOP);
                app.add(h, CLEAR_CACHE, "BUTTON", "清理 Fake-IP 缓存…", WS_TABSTOP);
                EnableWindow(GetDlgItem(h, SAVE as i32), 0);
                SetTimer(h, 1, 100, None);
                app.request(Action::Inspect {});
                app.layout(h);
                0
            }
            WM_SIZE => {
                app.layout(h);
                0
            }
            WM_COMMAND => {
                let id = w & 0xffff;
                if id == CLEAR_CACHE && !app.pending {
                    if let Some(view) = &app.view {
                        let revision = view.revision.clone();
                        if MessageBoxW(h, wide("请先停止核心并结束旧连接。清理已保存的 Fake-IP 映射？当前表单草稿保留。").as_ptr(), wide("清理 Fake-IP 缓存").as_ptr(), MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) == IDYES {
                            app.request(Action::ClearFakeIpCache { revision });
                            SetTimer(h, 1, 100, None);
                        }
                    }
                } else if id == VERIFY && !app.pending {
                    if let Some(view) = &app.view {
                        let revision = view.revision.clone();
                        app.request(Action::Verify { revision });
                        SetTimer(h, 1, 100, None);
                    }
                } else if (id == HISTORY || id == BACKUP) && !app.pending {
                    app.pending = true;
                    EnableWindow(h, 0);
                    if id == BACKUP {
                        super::profiles::backup(h, app.path.clone());
                    } else {
                        super::history::show(h, app.path.clone());
                    }
                    return 0;
                }
                if id == PREV || id == NEXT {
                    app.page = if id == PREV {
                        app.page.saturating_sub(1)
                    } else {
                        app.page + 1
                    };
                    app.layout(h);
                    return 0;
                }
                if id == GROUP && w >> 16 == CBN_SELCHANGE as usize {
                    let group = SendMessageW(GetDlgItem(h, GROUP as i32), CB_GETCURSEL, 0, 0);
                    if group >= 0 && (group as usize) < app.groups.len() {
                        app.group = group as usize;
                        app.page = 0;
                        app.layout(h);
                        let hint = app
                            .view
                            .as_ref()
                            .and_then(|v| {
                                v.fields.iter().find(|f| {
                                    f.group == app.groups[app.group] && f.key.ends_with(".enabled")
                                })
                            })
                            .map(|f| f.hint.as_str())
                            .unwrap_or("保存为新文件后可在配置页应用；此处不修改系统路由。");
                        SetWindowTextW(GetDlgItem(h, STATUS as i32), wide(hint).as_ptr());
                    }
                } else if id == CANCEL || id == IDCANCEL as usize {
                    if !app.pending {
                        DestroyWindow(h);
                    }
                } else if (id == SAVE || id == IDOK as usize)
                    && !app.pending
                    && let Some(view) = &app.view
                    && let Some(output) =
                        profiles::choose_file(h, "YAML / TOML 配置\0*.yaml;*.yml;*.toml\0\0", true)
                {
                    let values: BTreeMap<_, _> = view
                        .fields
                        .iter()
                        .enumerate()
                        .map(|(i, f)| {
                            let c = GetDlgItem(h, (FIELD + i) as i32);
                            let value = if f.boolean {
                                (SendMessageW(c, BM_GETCHECK, 0, 0) == BST_CHECKED as isize)
                                    .to_string()
                            } else {
                                let mut b = vec![
                                    0u16;
                                    GetWindowTextLengthW(c).clamp(0, 65536) as usize
                                        + 1
                                ];
                                let n = GetWindowTextW(c, b.as_mut_ptr(), b.len() as i32);
                                String::from_utf16_lossy(&b[..n as usize])
                            };
                            (f.key.clone(), value)
                        })
                        .filter(|(key, value)| {
                            view.fields
                                .iter()
                                .any(|f| &f.key == key && &f.value != value)
                        })
                        .collect();
                    let revision = view.revision.clone();
                    let confirm_remove =
                        passgo_control::profile::removal_sections(&view.fields, &values);
                    if !confirm_remove.is_empty()
                        && MessageBoxW(
                            h,
                            wide("关闭会删除对应整段配置及其规则。是否确认保存？原文件仍保留。")
                                .as_ptr(),
                            wide("确认移除配置段").as_ptr(),
                            MB_YESNO | MB_ICONWARNING,
                        ) != IDYES
                    {
                        return 0;
                    }
                    app.output = Some(output.clone());
                    for control in &app.controls {
                        EnableWindow(*control, 0);
                    }
                    SetTimer(h, 1, 100, None);
                    app.staged = Some(Action::Save {
                        revision: revision.clone(),
                        values: values.clone(),
                        confirm_remove: confirm_remove.clone(),
                        output: Some(output.to_string_lossy().into_owned()),
                    });
                    app.request(Action::Preview {
                        revision,
                        values,
                        confirm_remove,
                    });
                }
                0
            }
            HISTORY_DONE => {
                app.pending = false;
                EnableWindow(h, 1);
                SetActiveWindow(h);
                SetFocus(GetDlgItem(h, HISTORY as i32));
                0
            }
            WM_TIMER => {
                if let Ok(result) = app.rx.try_recv() {
                    KillTimer(h, 1);
                    app.pending = false;
                    for control in &app.controls {
                        EnableWindow(*control, 1);
                    }
                    match result {
                        Ok(Response {
                            explanation: Some(value),
                            notice,
                            error: None,
                            version: 1,
                            ..
                        }) if value.get("cleared").is_some() => {
                            SetWindowTextW(GetDlgItem(h, STATUS as i32), wide(&notice).as_ptr());
                            app.layout(h);
                        }
                        Ok(Response {
                            explanation: Some(value),
                            error: None,
                            ..
                        }) if value["verification"] == true => {
                            SetWindowTextW(
                                GetDlgItem(h, STATUS as i32),
                                wide(value["note"].as_str().unwrap_or("核对未完成；草稿保留"))
                                    .as_ptr(),
                            );
                        }
                        Ok(Response {
                            explanation: Some(preview),
                            error: None,
                            version: 1,
                            ..
                        }) => {
                            let compact = |value: &serde_json::Value| {
                                let text = value.as_str().unwrap_or("");
                                let shown: String = text
                                    .chars()
                                    .take(24)
                                    .map(|c| if c == '\n' { '↵' } else { c })
                                    .collect();
                                if text.chars().count() > 24 {
                                    format!("{shown}…")
                                } else {
                                    shown
                                }
                            };
                            let changes = preview["changes"]
                                .as_array()
                                .map(|rows| {
                                    rows.iter()
                                        .take(4)
                                        .map(|r| {
                                            format!(
                                                "{}：{} → {}",
                                                r["label"].as_str().unwrap_or("字段"),
                                                compact(&r["before"]),
                                                compact(&r["after"])
                                            )
                                        })
                                        .collect::<Vec<_>>()
                                        .join("\n")
                                })
                                .unwrap_or_default();
                            let text = format!(
                                "来源：当前本地配置 + 字段草稿\n{}\n共 {} 项变更，以下最多显示前 4 项摘要；完整值见表单。\n\n{}",
                                preview["impact"].as_str().unwrap_or(""),
                                preview["change_count"].as_u64().unwrap_or_else(|| {
                                    preview["changes"].as_array().map_or(0, Vec::len) as u64
                                }),
                                changes
                            );
                            if preview["valid"] == false {
                                app.staged = None;
                                app.output = None;
                                MessageBoxW(
                                    h,
                                    wide(&text).as_ptr(),
                                    wide("校验失败 · 未提交").as_ptr(),
                                    MB_OK | MB_ICONWARNING,
                                );
                                if let Some(key) = preview["error_field"].as_str() {
                                    app.focus_field(h, key);
                                }
                            } else if MessageBoxW(
                                h,
                                wide(&text).as_ptr(),
                                wide("确认配置变更").as_ptr(),
                                MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
                            ) == IDYES
                            {
                                if let Some(action) = app.staged.take() {
                                    for control in &app.controls {
                                        EnableWindow(*control, 0);
                                    }
                                    SetTimer(h, 1, 100, None);
                                    app.request(action);
                                }
                            } else {
                                app.staged = None;
                                app.output = None;
                            }
                        }
                        Ok(Response {
                            profile: Some(view),
                            error: None,
                            version: 1,
                            ..
                        }) => {
                            if let Some(path) = app.output.take() {
                                app.saved = Some(path);
                                DestroyWindow(h);
                            } else {
                                app.populate(h, view);
                            }
                        }
                        response => {
                            app.staged = None;
                            app.output = None;
                            let error = match response {
                                Ok(r) => {
                                    if let Some(key) = r.error_field.as_deref() {
                                        app.focus_field(h, key);
                                    }
                                    format!(
                                        "{}：{}",
                                        if r.outcome == "not_committed" {
                                            "未提交"
                                        } else {
                                            "结果未知待核对"
                                        },
                                        r.error.unwrap_or_else(|| "VERSION".into())
                                    )
                                }
                                Err(e) => e,
                            };
                            SetWindowTextW(
                                GetDlgItem(h, STATUS as i32),
                                wide(&format!("配置操作：{error}。草稿保留；可使用只读核对。"))
                                    .as_ptr(),
                            );
                        }
                    }
                }
                0
            }
            WM_DPICHANGED => {
                app.fonts(h);
                let r = &*(l as *const RECT);
                let area = super::layout::work_area(h);
                let width = (r.right - r.left).min(area.right - area.left);
                let height = (r.bottom - r.top).min(area.bottom - area.top);
                SetWindowPos(
                    h,
                    std::ptr::null_mut(),
                    r.left.clamp(area.left, area.right - width),
                    r.top.clamp(area.top, area.bottom - height),
                    width,
                    height,
                    SWP_NOZORDER,
                );
                app.layout(h);
                0
            }
            WM_CLOSE => {
                if !app.pending {
                    DestroyWindow(h);
                }
                0
            }
            _ => DefWindowProcW(h, msg, w, l),
        }
    }
}

pub(super) unsafe fn show(owner: HWND, path: PathBuf) -> Option<PathBuf> {
    unsafe {
        let name = wide("PassGoNetworkEditor");
        let instance = GetModuleHandleW(std::ptr::null());
        let class = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            lpszClassName: name.as_ptr(),
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            hbrBackground: (COLOR_WINDOW + 1) as _,
            ..std::mem::zeroed()
        };
        RegisterClassW(&class);
        let (tx, rx) = mpsc::channel();
        let mut app = Box::new(Editor {
            path,
            view: None,
            controls: Vec::new(),
            group: 0,
            groups: Vec::new(),
            page: 0,
            font: std::ptr::null_mut(),
            tx,
            rx,
            pending: false,
            output: None,
            saved: None,
            verify_path: None,
            staged: None,
        });
        let dpi = GetDpiForWindow(owner) as i32;
        let area = super::layout::work_area(owner);
        let width = (680 * dpi / 96).min(area.right - area.left);
        let height = (620 * dpi / 96).min(area.bottom - area.top);
        let h = CreateWindowExW(
            WS_EX_CONTROLPARENT | WS_EX_DLGMODALFRAME,
            name.as_ptr(),
            wide("节点与网络配置").as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            area.left + (area.right - area.left - width) / 2,
            area.top + (area.bottom - area.top - height) / 2,
            width,
            height,
            owner,
            std::ptr::null_mut(),
            instance,
            &mut *app as *mut Editor as _,
        );
        if h.is_null() {
            return None;
        }
        EnableWindow(owner, 0);
        let mut msg: MSG = std::mem::zeroed();
        while IsWindow(h) != 0 && GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            if IsDialogMessageW(h, &msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        EnableWindow(owner, 1);
        SetForegroundWindow(owner);
        DeleteObject(app.font as _);
        app.saved.take()
    }
}
