//! Native UI actions submit versioned commands; routing stays in core.
use super::*;

impl App {
    pub(super) unsafe fn remember_profile(&self, path: &str) {
        unsafe {
            let picker = self.h(PATH);
            let label = wide(path);
            let ptr = label.as_ptr() as isize;
            let old = SendMessageW(picker, CB_FINDSTRINGEXACT, usize::MAX, ptr);
            if old >= 0 {
                SendMessageW(picker, CB_DELETESTRING, old as usize, 0);
            }
            if SendMessageW(picker, CB_GETCOUNT, 0, 0) >= 12 {
                SendMessageW(picker, CB_DELETESTRING, 11, 0);
            }
            SendMessageW(picker, CB_INSERTSTRING, 0, ptr);
            SendMessageW(picker, CB_SETCURSEL, 0, 0);
        }
    }
    pub(super) unsafe fn browse(&self, h: HWND) -> bool {
        unsafe {
            if let Some(path) = profiles::choose_file(
                h,
                "PassGo 配置\0*.yaml;*.yml;*.toml\0所有文件\0*.*\0",
                false,
            ) {
                self.remember_profile(&path.to_string_lossy());
                true
            } else {
                false
            }
        }
    }
    pub(super) unsafe fn command(&mut self, h: HWND, id: usize, notification: u32) {
        unsafe {
            if id == FILTER && notification == EN_CHANGE {
                self.filter(false);
                return;
            }
            if let Some(form) = forms::Form::edited(id)
                && ((id == LIMIT && notification == EN_CHANGE)
                    || (id != LIMIT && notification == CBN_SELCHANGE))
            {
                if let Some(s) = self.snapshot.clone() {
                    self.forms.edit(form, s.generation);
                    if id == GROUPS {
                        self.show_node_form(&s);
                        self.enable_forms();
                    }
                }
                return;
            }
            if notification != BN_CLICKED {
                return;
            }
            if let Some(page) = Page::ALL.into_iter().find(|p| *p as usize == id) {
                self.navigate(h, page);
                return;
            }
            match id {
                RESET_DRAFT if !self.pending => {
                    self.forms.discard_page(self.page);
                    if let Some(snapshot) = self.snapshot.clone() {
                        self.show_form(&snapshot);
                    }
                    let _ = self.tx.try_send(Work::Control(Command::Snapshot));
                    self.set(DETAIL, "已重置本页策略草稿；其他页和配置文件输入保留");
                    return;
                }
                RULE_EDITOR => {
                    if let Some(path) =
                        profiles::choose_file(h, "YAML / TOML 配置\0*.yaml;*.yml;*.toml\0\0", false)
                        && let Some(saved) = rule_editor::show(h, path)
                    {
                        self.set(PATH, &saved.to_string_lossy());
                        self.set(DETAIL, "规则副本已保存，请应用配置使其生效。");
                    }
                    return;
                }
                ADVANCED => {
                    self.navigate(h, Page::Profiles);
                    let choice = MessageBoxW(
                        h,
                        wide("编辑现有配置请选择“是”；从表单新建配置请选择“否”。").as_ptr(),
                        wide("节点与网络配置").as_ptr(),
                        MB_YESNOCANCEL,
                    );
                    if choice == IDCANCEL {
                        return;
                    }
                    if let Some(path) = profiles::choose_file(
                        h,
                        "YAML / TOML 配置\0*.yaml;*.yml;*.toml\0\0",
                        choice == IDNO,
                    ) && let Some(saved) = network_editor::show(h, path)
                    {
                        self.set(PATH, &saved.to_string_lossy());
                        self.set(DETAIL, passgo_control::profile::outcome_notice("saved"));
                    }
                    return;
                }
                SCAN | DOWNLOAD => {
                    if self.pending {
                        return;
                    }
                    let work = if id == SCAN {
                        let Some(path) =
                            profiles::choose_file(h, "二维码 PNG 图片\0*.png\0", false)
                        else {
                            return;
                        };
                        Work::Scan(path)
                    } else {
                        let url = text(self.h(SUBSCRIPTION));
                        if !url.trim().starts_with("https://") {
                            self.set(DETAIL, "请输入 HTTPS 订阅地址");
                            return;
                        }
                        let Some(path) =
                            profiles::choose_file(h, "新 PassGo 配置\0*.yaml;*.yml;*.toml\0", true)
                        else {
                            return;
                        };
                        Work::Download(url, path)
                    };
                    if self.tx.try_send(work).is_ok() {
                        self.pending = true;
                        self.enable();
                        self.set(
                            DETAIL,
                            if id == SCAN {
                                "正在读取二维码…"
                            } else {
                                "正在经本机网络下载订阅…"
                            },
                        );
                    }
                    return;
                }
                DASH_FLOWS | TOOLS_FLOWS => {
                    self.navigate(h, Page::Connections);
                    return;
                }
                TOGGLE_NAV | TOGGLE_THEME => {
                    if id == TOGGLE_NAV {
                        self.prefs.connections_tab = !self.prefs.connections_tab;
                        self.set(
                            id,
                            if self.prefs.connections_tab {
                                "将连接收入工具"
                            } else {
                                "将连接加入侧栏"
                            },
                        );
                        self.layout(h);
                    } else {
                        self.prefs.appearance = (self.prefs.appearance + 1) % 3;
                        self.set(id, self.prefs.theme_label());
                        self.fonts(h, GetDpiForWindow(h));
                        RedrawWindow(
                            h,
                            null(),
                            null_mut(),
                            RDW_INVALIDATE | RDW_ALLCHILDREN | RDW_ERASE,
                        );
                    }
                    if !self.prefs.save() {
                        self.set(DETAIL, "界面偏好仅在本次生效，保存失败");
                    }
                    return;
                }
                EXIT => {
                    DestroyWindow(h);
                    return;
                }
                BROWSE => {
                    self.browse(h);
                    return;
                }
                EDIT => {
                    let path = text(self.h(PATH));
                    if std::path::Path::new(&path).is_file() {
                        let _ = std::process::Command::new("notepad.exe").arg(path).spawn();
                    } else {
                        self.set(DETAIL, "请先选择要编辑的 YAML / TOML 配置文件");
                    }
                    return;
                }
                BACK => {
                    self.navigate(h, self.report_origin);
                    return;
                }
                DIAGNOSTICS | FLOW_DETAIL => {
                    self.report_diagnostics = id == DIAGNOSTICS;
                    if id == DIAGNOSTICS
                        && let Some(snapshot) = &self.snapshot
                    {
                        if self
                            .tx
                            .try_send(Work::Control(Command::Diagnostics {
                                expected_instance: snapshot.instance.clone(),
                                expected_generation: snapshot.generation,
                            }))
                            .is_err()
                        {
                            self.set(DETAIL, "读取队列繁忙；诊断请求未执行，请稍后重试");
                            return;
                        }
                        self.set(DETAIL, "正在读取诊断；当前显示上次确认快照");
                    }
                    let content = if id == FLOW_DETAIL {
                        let Some(flow) = self.selected_flow() else {
                            self.set(DETAIL, "请先选择一条活动连接");
                            return;
                        };
                        connections::describe(flow)
                    } else {
                        self.snapshot
                            .as_ref()
                            .map(diagnostics::describe)
                            .unwrap_or_else(|| "核心状态未知，请刷新。".into())
                    };
                    if self.page != Page::Report {
                        self.report_origin = self.page;
                    }
                    SetWindowTextW(
                        self.h(REPORT),
                        wide(&content.replace('\n', "\r\n")).as_ptr(),
                    );
                    self.navigate(h, Page::Report);
                    self.set(
                        PAGE_TITLE,
                        if id == FLOW_DETAIL {
                            "连接详情 · 快照"
                        } else {
                            "诊断详情 · 快照"
                        },
                    );
                    SendMessageW(self.h(REPORT), EM_SETSEL, 0, 0);
                    return;
                }
                FLOW_FIRST | FLOW_NEXT => {
                    if let Some(s) = &self.snapshot {
                        let after = if id == FLOW_NEXT { s.flows_next } else { None };
                        if (id == FLOW_FIRST || after.is_some())
                            && self
                                .tx
                                .try_send(Work::Control(Command::FlowPage {
                                    expected_instance: s.instance.clone(),
                                    expected_generation: s.generation,
                                    after,
                                }))
                                .is_err()
                        {
                            self.set(DETAIL, "读取队列繁忙；分页请求未执行，请稍后重试");
                        }
                    }
                    return;
                }
                _ => {}
            }
            if self.pending || (id == TEST_NODE && self.measuring) {
                return;
            }
            let work = if id == CONNECT && self.snapshot.is_none() {
                if text(self.h(PATH)).is_empty() && !self.browse(h) {
                    return;
                }
                Work::Launch(text(self.h(PATH)))
            } else {
                let Some(s) = &self.snapshot else { return };
                let expected_generation = self.forms.generation(id, s.generation);
                let expected_instance = s.instance.clone();
                let command = match id {
                    CLEAR_DNS_CACHE => Command::ClearDnsCache {
                        expected_instance: expected_instance.clone(),
                        expected_generation,
                    },
                    SYSTEM_PROXY => {
                        let enabled = s.system_proxy == Some(false);
                        if enabled && MessageBoxW(h, wide("启用当前用户的 HTTP/HTTPS 系统代理？使用 PassGo 本地混合入口；停止核心会恢复原设置，退出界面不影响代理。").as_ptr(),wide("系统代理").as_ptr(), MB_YESNO | MB_ICONQUESTION) != IDYES { return; }
                        Command::SystemProxy {
                            expected_instance: expected_instance.clone(),
                            expected_generation,
                            enabled,
                        }
                    }
                    MODE_RULE | MODE_GLOBAL | MODE_DIRECT => Command::OutboundMode {
                        expected_instance: expected_instance.clone(),
                        expected_generation,
                        mode: match id {
                            MODE_GLOBAL => "global",
                            MODE_DIRECT => "direct",
                            _ => "rule",
                        }
                        .into(),
                    },
                    TEST_NODE => Command::TestNode {
                        expected_instance: expected_instance.clone(),
                        expected_generation,
                        name: text(self.h(NODES)),
                        protocol: passgo_control::protocol_key(selection(self.h(PROTOCOL)))
                            .unwrap_or("")
                            .into(),
                    },
                    ADAPTIVE => Command::AdaptiveUpload {
                        expected_instance: expected_instance.clone(),
                        expected_generation,
                        enabled: !s.adaptive_upload,
                    },
                    CLOSE_FLOW => {
                        let Some(flow) = self.selected_flow() else {
                            self.set(DETAIL, "请先选择一条活动连接");
                            return;
                        };
                        Command::CloseFlow {
                            expected_instance: expected_instance.clone(),
                            expected_generation,
                            flow_id: flow.id,
                        }
                    }
                    APPLY_LIMIT => {
                        let rate = text(self.h(LIMIT))
                            .trim()
                            .parse::<f64>()
                            .ok()
                            .filter(|rate| {
                                rate.is_finite()
                                    && *rate >= 0.0
                                    && *rate * 125_000.0 < u64::MAX as f64
                            });
                        let Some(rate) = rate else {
                            self.set(DETAIL, "请输入非负 Mbit/s 上限；0 不设置固定限速");
                            return;
                        };
                        Command::UploadLimit {
                            expected_instance: expected_instance.clone(),
                            expected_generation,
                            bytes_per_second: (rate * 125_000.0).round() as u64,
                        }
                    }
                    APPLY_FAMILY => Command::Family {
                        expected_instance: expected_instance.clone(),
                        expected_generation,
                        family: ["auto", "ipv4-only", "ipv6-only"]
                            [selection(self.h(FAMILY)).min(2)]
                        .into(),
                    },
                    UPDATE_RULES => Command::UpdateRules {
                        expected_instance: expected_instance.clone(),
                        expected_generation,
                    },
                    RELEASE_MEMORY => Command::ReleaseMemory {
                        expected_instance: expected_instance.clone(),
                        expected_generation,
                    },
                    UPDATE_SUBSCRIPTION => Command::UpdateSubscription {
                        expected_instance: expected_instance.clone(),
                        expected_generation,
                    },
                    CONNECT => {
                        if s.running {
                            Command::Stop {
                                expected_instance: expected_instance.clone(),
                                expected_generation,
                            }
                        } else {
                            Command::Start {
                                expected_instance: expected_instance.clone(),
                                expected_generation,
                            }
                        }
                    }
                    APPLY => Command::ApplyFile {
                        expected_instance: expected_instance.clone(),
                        expected_generation,
                        path: text(self.h(PATH)),
                    },
                    NODE if selection(self.h(GROUPS)) > 0 => Command::SelectGroup {
                        expected_instance: expected_instance.clone(),
                        expected_generation,
                        group: text(self.h(GROUPS)),
                        member: text(self.h(NODES)),
                    },
                    NODE | SELECT => {
                        let group = self.h(if id == NODE { NODE_STRATEGY } else { STRATEGY });
                        let index = SendMessageW(group, CB_GETCURSEL, 0, 0);
                        let Some(strategy) = Strategy::ALL.get(index as usize) else {
                            self.set(DETAIL, "请选择节点组或协议组的策略");
                            return;
                        };
                        if id == NODE {
                            Command::SelectNode {
                                expected_instance: expected_instance.clone(),
                                expected_generation,
                                name: text(self.h(NODES)),
                                strategy: strategy.key().into(),
                            }
                        } else {
                            Command::Select {
                                expected_instance: expected_instance.clone(),
                                expected_generation,
                                protocol: passgo_control::protocol_key(selection(self.h(PROTOCOL)))
                                    .unwrap_or("")
                                    .into(),
                                strategy: strategy.key().into(),
                            }
                        }
                    }
                    PROFILE => Command::Routing {
                        expected_instance: expected_instance.clone(),
                        expected_generation,
                        profile: ["balanced", "proxy-all", "bypass-cn"]
                            [selection(self.h(PROFILES)).min(2)]
                        .into(),
                    },
                    _ => return,
                };
                Work::Control(command)
            };
            if self.tx.try_send(work).is_ok() {
                if id == TEST_NODE {
                    self.measuring = true;
                } else {
                    self.pending = true;
                    self.forms.begin(id);
                }
                self.set(DETAIL, "正在等待后台核心确认…");
                self.enable();
            } else {
                self.set(DETAIL, "操作队列忙，请稍后重试");
            }
        }
    }
}
