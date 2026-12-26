//! Native bounded rule editor. Presentation comes from passgo-control; only core commits.
use super::*;
use passgo_control::profile::{
    Action, Response,
    rules::{self, Draft, Edit, Kind},
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::{collections::BTreeMap, path::PathBuf};
const KIND: usize = 4000;
const LIST: usize = 4001;
const NEW: usize = 4002;
const DELETE: usize = 4003;
const UP: usize = 4004;
const DOWN: usize = 4005;
const PREV: usize = 4006;
const NEXT: usize = 4007;
const TREE: usize = 4008;
const FIELD: usize = 4009;
const VALUE: usize = 4010;
const APPLY_FIELD: usize = 4011;
const OP: usize = 4012;
const RUN: usize = 4013;
const UNDO: usize = 4014;
const REDO: usize = 4015;
const SAVE: usize = 4016;
const CLOSE: usize = 4017;
const STATUS: usize = 4018;
const HOST: usize = 4019;
const EXPLAIN: usize = 4020;
const HINT: usize = 4021;
const PROTOCOL_KIND: usize = 4022;
const TOGGLE: usize = 4023;

use super::layout::work_area;

struct Editor {
    path: PathBuf,
    saved: Option<PathBuf>,
    output: Option<PathBuf>,
    kind: Kind,
    page: Option<rules::Page>,
    draft: Option<Draft>,
    undo: Vec<Draft>,
    redo: Vec<Draft>,
    dirty: bool,
    field: usize,
    pending: bool,
    font: HFONT,
    tx: mpsc::Sender<Result<Response, String>>,
    rx: mpsc::Receiver<Result<Response, String>>,
    cancel: Arc<AtomicBool>,
}
impl Drop for Editor {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}
unsafe fn text(h: HWND, id: usize) -> String {
    unsafe {
        let mut b = vec![0u16; 8193];
        let n = GetWindowTextW(GetDlgItem(h, id as i32), b.as_mut_ptr(), b.len() as i32);
        String::from_utf16_lossy(&b[..n as usize])
    }
}
unsafe fn set(h: HWND, id: usize, value: &str) {
    unsafe {
        SetWindowTextW(GetDlgItem(h, id as i32), wide(value).as_ptr());
    }
}
unsafe fn selected(h: HWND, id: usize, message: u32) -> Option<usize> {
    let n = unsafe { SendMessageW(GetDlgItem(h, id as i32), message, 0, 0) };
    (n >= 0).then_some(n as usize)
}
unsafe fn add_strings(h: HWND, id: usize, items: impl IntoIterator<Item = String>, list: bool) {
    unsafe {
        let c = GetDlgItem(h, id as i32);
        SendMessageW(
            c,
            if list {
                LB_RESETCONTENT
            } else {
                CB_RESETCONTENT
            },
            0,
            0,
        );
        for s in items {
            SendMessageW(
                c,
                if list { LB_ADDSTRING } else { CB_ADDSTRING },
                0,
                wide(&s).as_ptr() as isize,
            );
        }
        SendMessageW(c, if list { LB_SETCURSEL } else { CB_SETCURSEL }, 0, 0);
    }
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
            for id in KIND..=TOGGLE {
                SendMessageW(GetDlgItem(h, id as i32), WM_SETFONT, next as usize, 1);
            }
            if !self.font.is_null() {
                DeleteObject(self.font as _);
            }
            self.font = next;
        }
    }
    unsafe fn request(&mut self, h: HWND, action: Action) {
        if self.pending {
            return;
        }
        self.pending = true;
        unsafe {
            for id in KIND..=TOGGLE {
                if id != STATUS {
                    EnableWindow(GetDlgItem(h, id as i32), 0);
                }
            }
            SetTimer(h, 1, 100, None);
            set(h, STATUS, "正在校验…");
        }
        let path = self.path.clone();
        let tx = self.tx.clone();
        let cancel = self.cancel.clone();
        if matches!(action, Action::Draft { .. }) {
            let _ = tx.send(network_editor::exchange(path, action));
            unsafe {
                PostMessageW(h, WM_TIMER, 1, 0);
            }
        } else {
            let window = h as usize;
            std::thread::spawn(move || {
                let _ = tx.send(network_editor::exchange_cancel(path, action, &cancel));
                if !cancel.load(Ordering::Acquire) {
                    unsafe {
                        PostMessageW(window as HWND, WM_TIMER, 1, 0);
                    }
                }
            });
        }
    }

    unsafe fn error(&self, h: HWND, error: &str) {
        unsafe {
            set(
                h,
                STATUS,
                &format!("配置操作：{error}。草稿保留；结果未知时请核对已保存文件，勿重复提交。"),
            );
        }
    }
    unsafe fn render(&mut self, h: HWND) {
        unsafe {
            if let Some(d) = &self.draft {
                add_strings(
                    h,
                    TREE,
                    d.rows
                        .iter()
                        .map(|r| format!("{}{}", "  ".repeat(r.depth), r.label)),
                    true,
                );
                let index = d
                    .rows
                    .iter()
                    .position(|r| r.path == d.selection)
                    .unwrap_or(0);
                SendMessageW(GetDlgItem(h, TREE as i32), LB_SETCURSEL, index, 0);
                add_strings(h, FIELD, d.fields.iter().map(|f| f.label.clone()), false);
                self.field = self.field.min(d.fields.len().saturating_sub(1));
                SendMessageW(GetDlgItem(h, FIELD as i32), CB_SETCURSEL, self.field, 0);
                if let Some(f) = d.fields.get(self.field) {
                    set(h, VALUE, &f.value.replace('\n', "\r\n"));
                    ShowWindow(
                        GetDlgItem(h, VALUE as i32),
                        if f.boolean { SW_HIDE } else { SW_SHOW },
                    );
                    ShowWindow(
                        GetDlgItem(h, TOGGLE as i32),
                        if f.boolean { SW_SHOW } else { SW_HIDE },
                    );
                    set(h, TOGGLE, &f.label);
                    SendMessageW(
                        GetDlgItem(h, TOGGLE as i32),
                        BM_SETCHECK,
                        if f.value == "true" {
                            BST_CHECKED as usize
                        } else {
                            BST_UNCHECKED as usize
                        },
                        0,
                    );
                    let input = match f.input.as_str() {
                        "lines" => "每行一项",
                        "numbers" => "每行一个整数",
                        "number" => "非负整数",
                        "boolean" => "勾选启用",
                        _ => "文本",
                    };
                    set(h, HINT, &format!("{input}；{}", f.hint));
                }
            } else {
                add_strings(h, TREE, Vec::new(), true);
                add_strings(h, FIELD, Vec::new(), false);
                set(h, VALUE, "");
                ShowWindow(GetDlgItem(h, TOGGLE as i32), SW_HIDE);
                ShowWindow(GetDlgItem(h, VALUE as i32), SW_SHOW);
            }
            EnableWindow(GetDlgItem(h, UNDO as i32), i32::from(!self.undo.is_empty()));
            EnableWindow(GetDlgItem(h, REDO as i32), i32::from(!self.redo.is_empty()));
        }
    }
    fn update(&mut self, selection: Option<Vec<String>>, edit: Option<Edit>) -> Result<(), String> {
        let old = self.draft.as_ref().ok_or("请选择规则")?;
        let changed = edit.is_some();
        let mut next = rules::present(
            self.kind,
            old.document.clone(),
            selection.unwrap_or_else(|| old.selection.clone()),
            edit,
        )
        .map_err(String::from)?;
        next.revision = old.revision.clone();
        next.index = old.index;
        if changed && next.document != old.document {
            if self.undo.len() == 16 {
                self.undo.remove(0);
            }
            self.undo.push(old.clone());
            self.redo.clear();
            self.dirty = true;
        }
        self.draft = Some(next);
        Ok(())
    }
    unsafe fn flush(&mut self, h: HWND) -> Result<(), String> {
        if let Some(field) = self.draft.as_ref().and_then(|d| d.fields.get(self.field)) {
            let value = if field.boolean {
                unsafe {
                    SendMessageW(GetDlgItem(h, TOGGLE as i32), BM_GETCHECK, 0, 0)
                        == BST_CHECKED as isize
                }
                .to_string()
            } else {
                unsafe { text(h, VALUE) }.replace("\r\n", "\n")
            };
            if field.value != value {
                self.update(
                    None,
                    Some(Edit::Fields {
                        values: BTreeMap::from([(field.key.clone(), value)]),
                    }),
                )?;
            }
        }
        Ok(())
    }
    unsafe fn discard(&mut self, h: HWND) -> bool {
        unsafe {
            if self.flush(h).is_err() || self.dirty {
                MessageBoxW(
                    h,
                    wide("放弃当前未保存的规则草稿？").as_ptr(),
                    wide("确认切换").as_ptr(),
                    MB_YESNO | MB_ICONWARNING,
                ) == IDYES
            } else {
                true
            }
        }
    }
    unsafe fn output(&mut self, h: HWND) -> Option<Option<String>> {
        if self.saved.is_some() {
            return Some(None);
        }
        self.output = unsafe {
            profiles::choose_file(h, "新 YAML / TOML 配置\0*.yaml;*.yml;*.toml\0\0", true)
        };
        self.output
            .as_ref()
            .map(|p| Some(p.to_string_lossy().into_owned()))
    }
    unsafe fn command(&mut self, h: HWND, id: usize, notification: usize) -> Result<(), String> {
        unsafe {
            if self.pending {
                return Ok(());
            }
            if id == CLOSE || id == IDCANCEL as usize {
                if self.discard(h) {
                    DestroyWindow(h);
                }
                return Ok(());
            }
            if id == KIND && notification == CBN_SELCHANGE as usize {
                if !self.discard(h) {
                    SendMessageW(
                        GetDlgItem(h, KIND as i32),
                        CB_SETCURSEL,
                        usize::from(self.kind == Kind::Dns),
                        0,
                    );
                    return Ok(());
                }
                self.kind = if selected(h, KIND, CB_GETCURSEL) == Some(1) {
                    Kind::Dns
                } else {
                    Kind::Route
                };
                self.draft = None;
                self.page = None;
                self.undo.clear();
                self.redo.clear();
                self.dirty = false;
                self.request(
                    h,
                    Action::Rules {
                        kind: self.kind,
                        offset: 0,
                    },
                );
                return Ok(());
            }
            if (id == LIST && notification == LBN_SELCHANGE as usize) || id == NEW {
                if !self.discard(h) {
                    let index = self.draft.as_ref().and_then(|d| d.index);
                    let selected = self
                        .page
                        .as_ref()
                        .and_then(|p| p.items.iter().position(|item| Some(item.index) == index));
                    SendMessageW(
                        GetDlgItem(h, LIST as i32),
                        LB_SETCURSEL,
                        selected.unwrap_or(usize::MAX),
                        0,
                    );
                    return Ok(());
                }
                let index = if id == NEW {
                    None
                } else {
                    let n = selected(h, LIST, LB_GETCURSEL).ok_or("请选择规则")?;
                    Some(
                        self.page
                            .as_ref()
                            .ok_or("先读取规则")?
                            .items
                            .get(n)
                            .ok_or("规则已变化")?
                            .index,
                    )
                };
                self.request(
                    h,
                    Action::Rule {
                        kind: self.kind,
                        index,
                    },
                );
                return Ok(());
            }
            if id == PREV || id == NEXT {
                if !self.discard(h) {
                    return Ok(());
                }
                let p = self.page.as_ref().ok_or("先读取规则")?;
                let offset = if id == PREV {
                    p.offset.saturating_sub(32)
                } else {
                    (p.offset + 32).min(p.total)
                };
                self.draft = None;
                self.dirty = false;
                self.request(
                    h,
                    Action::Rules {
                        kind: self.kind,
                        offset,
                    },
                );
                return Ok(());
            }
            if id == EXPLAIN {
                self.flush(h)?;
                let choice = selected(h, PROTOCOL_KIND, CB_GETCURSEL).unwrap_or(0);
                self.request(
                    h,
                    Action::Explain {
                        host: text(h, HOST),
                        port: 443,
                        network: if choice == 1 { "udp" } else { "tcp" }.into(),
                        query_type: match choice {
                            2 => Some("A".into()),
                            3 => Some("AAAA".into()),
                            _ => None,
                        },
                    },
                );
                return Ok(());
            }
            if id == UNDO || id == REDO {
                let (source, target) = if id == UNDO {
                    (&mut self.undo, &mut self.redo)
                } else {
                    (&mut self.redo, &mut self.undo)
                };
                if let Some(d) = source.pop() {
                    if let Some(old) = self.draft.replace(d) {
                        target.push(old);
                    }
                    self.dirty = true;
                    self.render(h);
                }
                return Ok(());
            }
            if id == TREE && notification == LBN_SELCHANGE as usize {
                if let Err(e) = self.flush(h) {
                    if let Some(d) = &self.draft {
                        let index = d.rows.iter().position(|row| row.path == d.selection);
                        SendMessageW(
                            GetDlgItem(h, TREE as i32),
                            LB_SETCURSEL,
                            index.unwrap_or(usize::MAX),
                            0,
                        );
                    }
                    return Err(e);
                }
                let i = selected(h, TREE, LB_GETCURSEL).ok_or("请选择条件")?;
                let path = self
                    .draft
                    .as_ref()
                    .and_then(|d| d.rows.get(i))
                    .ok_or("请选择条件")?
                    .path
                    .clone();
                self.update(Some(path), None)?;
                self.field = 0;
                self.render(h);
            } else if id == FIELD && notification == CBN_SELCHANGE as usize {
                let field = selected(h, FIELD, CB_GETCURSEL).unwrap_or(0);
                if let Err(e) = self.flush(h) {
                    SendMessageW(GetDlgItem(h, FIELD as i32), CB_SETCURSEL, self.field, 0);
                    return Err(e);
                }
                self.field = field;
                self.render(h);
            } else if id == APPLY_FIELD {
                self.flush(h)?;
                self.render(h);
                set(h, STATUS, "字段已写入草稿，尚未保存。");
            } else if id == RUN {
                self.flush(h)?;
                let op = selected(h, OP, CB_GETCURSEL).unwrap_or(0);
                let branch = ["all", "any", "not"][op.min(5) % 3].to_string();
                let edit = match op {
                    0..=2 => Edit::Add { branch },
                    3..=5 => Edit::Wrap { branch },
                    6 => Edit::Copy,
                    7 => Edit::Remove,
                    8 => Edit::Move { direction: -1 },
                    _ => Edit::Move { direction: 1 },
                };
                self.update(None, Some(edit))?;
                self.field = 0;
                self.render(h);
            } else if id == SAVE {
                self.flush(h)?;
                let d = self.draft.clone().ok_or("请选择或新建规则")?;
                if let Some(output) = self.output(h) {
                    self.request(
                        h,
                        Action::PutRule {
                            revision: d.revision,
                            kind: self.kind,
                            index: d.index,
                            document: d.document,
                            output,
                        },
                    );
                }
            } else if [DELETE, UP, DOWN].contains(&id) {
                if !self.discard(h) {
                    return Ok(());
                }
                let n = selected(h, LIST, LB_GETCURSEL).ok_or("请选择规则")?;
                let p = self.page.as_ref().ok_or("先读取规则")?;
                let index = p.items.get(n).ok_or("请选择规则")?.index;
                let revision = p.revision.clone();
                let total = p.total;
                if id == DELETE
                    && MessageBoxW(
                        h,
                        wide("确认删除所选规则？").as_ptr(),
                        wide("删除规则").as_ptr(),
                        MB_YESNO | MB_ICONWARNING,
                    ) != IDYES
                {
                    return Ok(());
                }
                let to = if id == UP {
                    index.checked_sub(1)
                } else {
                    index.checked_add(1).filter(|i| *i < total)
                };
                if id != DELETE && to.is_none() {
                    return Err("规则已在边界".into());
                }
                if let Some(output) = self.output(h) {
                    let action = if id == DELETE {
                        Action::RemoveRule {
                            revision,
                            kind: self.kind,
                            index,
                            output,
                        }
                    } else {
                        Action::MoveRule {
                            revision,
                            kind: self.kind,
                            from: index,
                            to: to.unwrap_or(index),
                            output,
                        }
                    };
                    self.request(h, action);
                }
            }
            Ok(())
        }
    }
    unsafe fn layout(&self, h: HWND) {
        unsafe {
            let dpi = GetDpiForWindow(h) as i32;
            let mut r: RECT = std::mem::zeroed();
            GetClientRect(h, &mut r);
            let w = r.right * 96 / dpi;
            let height = r.bottom * 96 / dpi;
            let place = |id, x, y, cw, ch| {
                MoveWindow(
                    GetDlgItem(h, id),
                    x * dpi / 96,
                    y * dpi / 96,
                    cw * dpi / 96,
                    ch * dpi / 96,
                    1,
                );
            };
            place(KIND as i32, 16, 16, 220, 200);
            place(LIST as i32, 16, 56, 220, (height - 260).max(80));
            for (i, id) in [NEW, DELETE, UP, DOWN, PREV, NEXT].iter().enumerate() {
                place(
                    *id as i32,
                    16 + (i % 2) as i32 * 112,
                    height - 196 + (i / 2) as i32 * 34,
                    106,
                    28,
                );
            }
            let tree_height = (height - 440).clamp(64, 150);
            let field_y = tree_height + 28;
            let value_y = field_y + 82;
            place(TREE as i32, 252, 16, (w - 268).max(240), tree_height);
            place(FIELD as i32, 252, field_y, (w - 388).max(160), 320);
            place(APPLY_FIELD as i32, w - 128, field_y - 2, 112, 30);
            place(HINT as i32, 252, field_y + 36, w - 268, 44);
            place(
                VALUE as i32,
                252,
                value_y,
                w - 268,
                (height - value_y - 198).max(32),
            );
            place(TOGGLE as i32, 252, value_y, w - 268, 32);
            place(OP as i32, 252, height - 186, 220, 300);
            place(RUN as i32, 482, height - 188, 88, 30);
            place(UNDO as i32, 580, height - 188, 70, 30);
            place(REDO as i32, 660, height - 188, 70, 30);
            place(HOST as i32, 252, height - 144, (w - 574).max(100), 28);
            place(PROTOCOL_KIND as i32, w - 308, height - 144, 150, 160);
            place(EXPLAIN as i32, w - 148, height - 146, 132, 30);
            place(STATUS as i32, 16, height - 100, w - 32, 52);
            place(SAVE as i32, w - 252, height - 42, 136, 30);
            place(CLOSE as i32, w - 108, height - 42, 92, 30);
        }
    }
}
unsafe extern "system" fn procedure(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_NCCREATE {
            SetWindowLongPtrW(
                h,
                GWLP_USERDATA,
                (*(l as *const CREATESTRUCTW)).lpCreateParams as isize,
            );
        }
        let ptr = GetWindowLongPtrW(h, GWLP_USERDATA) as *mut Editor;
        if ptr.is_null() {
            return DefWindowProcW(h, msg, w, l);
        }
        let app = &mut *ptr;
        match msg {
            WM_CREATE => {
                let controls = [
                    (TOGGLE, "BUTTON", "启用", BS_AUTOCHECKBOX as u32),
                    (KIND, "COMBOBOX", "规则类型", CBS_DROPDOWNLIST as u32),
                    (LIST, "LISTBOX", "规则顺序", LBS_NOTIFY as u32 | WS_VSCROLL),
                    (
                        TREE,
                        "LISTBOX",
                        "条件树",
                        LBS_NOTIFY as u32 | WS_VSCROLL | WS_HSCROLL,
                    ),
                    (FIELD, "COMBOBOX", "条件字段", CBS_DROPDOWNLIST as u32),
                    (
                        VALUE,
                        "EDIT",
                        "",
                        ES_MULTILINE as u32
                            | ES_AUTOVSCROLL as u32
                            | ES_WANTRETURN as u32
                            | WS_VSCROLL,
                    ),
                    (OP, "COMBOBOX", "结构操作", CBS_DROPDOWNLIST as u32),
                    (HOST, "EDIT", "example.invalid", ES_AUTOHSCROLL as u32),
                    (
                        PROTOCOL_KIND,
                        "COMBOBOX",
                        "预览类型",
                        CBS_DROPDOWNLIST as u32,
                    ),
                    (HINT, "STATIC", "", 0),
                    (STATUS, "STATIC", "", 0),
                ];
                for (id, class, label, style) in controls.into_iter().chain(
                    [
                        (NEW, "新建"),
                        (DELETE, "删除"),
                        (UP, "规则上移"),
                        (DOWN, "规则下移"),
                        (PREV, "上一页"),
                        (NEXT, "下一页"),
                        (APPLY_FIELD, "写入字段"),
                        (RUN, "执行"),
                        (UNDO, "撤销"),
                        (REDO, "重做"),
                        (SAVE, "保存规则"),
                        (CLOSE, "关闭"),
                        (EXPLAIN, "离线预览"),
                    ]
                    .map(|(id, label)| (id, "BUTTON", label, 0)),
                ) {
                    let c = CreateWindowExW(
                        if class == "EDIT" || class == "LISTBOX" {
                            WS_EX_CLIENTEDGE
                        } else {
                            0
                        },
                        wide(class).as_ptr(),
                        wide(label).as_ptr(),
                        WS_CHILD | WS_VISIBLE | WS_TABSTOP | style,
                        0,
                        0,
                        1,
                        1,
                        h,
                        id as _,
                        GetModuleHandleW(null()),
                        null(),
                    );
                    SendMessageW(c, WM_SETFONT, GetStockObject(DEFAULT_GUI_FONT) as usize, 1);
                    if class == "EDIT" {
                        SendMessageW(c, EM_SETLIMITTEXT, 8192, 0);
                    }
                }
                add_strings(h, KIND, ["路由规则".into(), "DNS 规则".into()], false);
                add_strings(
                    h,
                    PROTOCOL_KIND,
                    ["TCP :443", "UDP :443", "DNS A", "DNS AAAA"].map(String::from),
                    false,
                );
                add_strings(
                    h,
                    OP,
                    [
                        "添加 AND 子条件",
                        "添加 OR 子条件",
                        "添加 NOT 子条件",
                        "包裹 AND",
                        "包裹 OR",
                        "包裹 NOT",
                        "复制条件",
                        "删除条件",
                        "条件上移",
                        "条件下移",
                    ]
                    .map(String::from),
                    false,
                );
                app.fonts(h);
                app.render(h);
                app.layout(h);
                app.request(
                    h,
                    Action::Rules {
                        kind: app.kind,
                        offset: 0,
                    },
                );
                0
            }
            WM_SIZE => {
                app.layout(h);
                0
            }
            WM_GETMINMAXINFO => {
                let dpi = GetDpiForWindow(h) as i32;
                let area = work_area(h);
                let p = &mut *(l as *mut MINMAXINFO);
                p.ptMinTrackSize = POINT {
                    x: (850 * dpi / 96).min(area.right - area.left),
                    y: (650 * dpi / 96).min(area.bottom - area.top),
                };
                0
            }
            WM_DPICHANGED => {
                app.fonts(h);
                let r = &*(l as *const RECT);
                let area = work_area(h);
                let width = (r.right - r.left).min(area.right - area.left);
                let height = (r.bottom - r.top).min(area.bottom - area.top);
                SetWindowPos(
                    h,
                    null_mut(),
                    r.left.clamp(area.left, area.right - width),
                    r.top.clamp(area.top, area.bottom - height),
                    width,
                    height,
                    SWP_NOZORDER,
                );
                app.layout(h);
                0
            }
            WM_COMMAND => {
                if let Err(e) = app.command(h, w & 0xffff, w >> 16) {
                    app.error(h, &e);
                }
                0
            }
            WM_TIMER => {
                if let Ok(result) = app.rx.try_recv() {
                    KillTimer(h, 1);
                    app.pending = false;
                    for id in KIND..=TOGGLE {
                        EnableWindow(GetDlgItem(h, id as i32), 1);
                    }
                    match result {
                        Ok(r) if r.version == 1 && r.error.is_none() => {
                            if let Some(p) = r.rules {
                                if let Some(path) = app.output.take() {
                                    app.path = path.clone();
                                    app.saved = Some(path);
                                }
                                add_strings(
                                    h,
                                    LIST,
                                    p.items
                                        .iter()
                                        .map(|i| format!("{}. {}", i.index + 1, i.name)),
                                    true,
                                );
                                set(
                                    h,
                                    STATUS,
                                    &format!(
                                        "共 {} 条；当前第 {}–{} 条。首个保存生成新副本，主界面应用后生效。",
                                        p.total,
                                        p.offset + usize::from(p.total > 0),
                                        (p.offset + 32).min(p.total)
                                    ),
                                );
                                app.page = Some(p);
                                app.draft = None;
                                app.dirty = false;
                                app.undo.clear();
                                app.redo.clear();
                            }
                            if let Some(d) = r.rule {
                                app.draft = Some(d);
                                app.dirty = false;
                                app.field = 0;
                                app.undo.clear();
                                app.redo.clear();
                                set(
                                    h,
                                    STATUS,
                                    "选择条件和字段进行编辑；最多 8 层、128 条件节点。",
                                );
                            }
                            if let Some(e) = r.explanation {
                                set(
                                    h,
                                    STATUS,
                                    &format!(
                                        "离线：动作={}，规则={}；只使用给定元数据，不解析 DNS、不验证实际出口。",
                                        e["action"], e["rule"]
                                    ),
                                );
                            }
                            app.render(h);
                        }
                        other => {
                            app.output = None;
                            let e = match other {
                                Ok(r) => r.error.unwrap_or_else(|| "VERSION".into()),
                                Err(e) => e,
                            };
                            app.error(h, &e);
                        }
                    }
                }
                0
            }
            WM_CLOSE => {
                if !app.pending && app.discard(h) {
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
        let name = wide("PassGoRuleEditor");
        let instance = GetModuleHandleW(null());
        let class = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            lpszClassName: name.as_ptr(),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: (COLOR_WINDOW + 1) as _,
            ..std::mem::zeroed()
        };
        RegisterClassW(&class);
        let (tx, rx) = mpsc::channel();
        let mut app = Box::new(Editor {
            cancel: Arc::new(AtomicBool::new(false)),
            path,
            saved: None,
            output: None,
            kind: Kind::Route,
            page: None,
            draft: None,
            undo: vec![],
            redo: vec![],
            dirty: false,
            field: 0,
            pending: false,
            font: null_mut(),
            tx,
            rx,
        });
        let dpi = GetDpiForWindow(owner) as i32;
        let area = work_area(owner);
        let width = (920 * dpi / 96).min(area.right - area.left);
        let height = (680 * dpi / 96).min(area.bottom - area.top);
        let h = CreateWindowExW(
            WS_EX_CONTROLPARENT | WS_EX_DLGMODALFRAME,
            name.as_ptr(),
            wide("路由 / DNS 嵌套规则编辑").as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            area.left + (area.right - area.left - width) / 2,
            area.top + (area.bottom - area.top - height) / 2,
            width,
            height,
            owner,
            null_mut(),
            instance,
            &mut *app as *mut Editor as _,
        );
        if h.is_null() {
            return None;
        }
        EnableWindow(owner, 0);
        let mut msg: MSG = std::mem::zeroed();
        while IsWindow(h) != 0 && GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            if IsDialogMessageW(h, &msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        EnableWindow(owner, 1);
        SetForegroundWindow(owner);
        if !app.font.is_null() {
            DeleteObject(app.font as _);
        }
        app.saved.take()
    }
}
