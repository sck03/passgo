//! Render confirmed core snapshots and preserve native drafts.
use super::*;

impl App {
    pub(super) unsafe fn update(&mut self, h: HWND, reply: Reply) {
        unsafe {
            if reply.measurement {
                self.measuring = false;
                let message = match reply.result {
                    Ok(response) if response.error.is_none() => {
                        match (response.snapshot, response.probe, &self.snapshot) {
                            (Some(observed), Some(probe), Some(current))
                                if observed.instance == current.instance
                                    && observed.generation == current.generation
                                    && observed.network_generation
                                        == current.network_generation =>
                            {
                                format!(
                                    "{} · {} / {}　{} ms（{}，来源：{}，返回时样本年龄 {} ms；HTTP 响应，UDP 质量另计）",
                                    probe.node,
                                    probe.protocol,
                                    probe.carrier,
                                    probe.delay_ms,
                                    if probe.cached {
                                        "缓存结果"
                                    } else {
                                        "本次测量"
                                    },
                                    probe.source,
                                    probe.age_ms
                                )
                            }
                            _ => "测量期间配置或网络已变化，请重新测试".into(),
                        }
                    }
                    Ok(response) => response.error.unwrap_or_else(|| "测量未确认".into()),
                    Err(error) => error,
                };
                self.set(PROBE_RESULT, &message);
                self.enable();
                return;
            }
            if !reply.operation
                && reply
                    .result
                    .as_ref()
                    .ok()
                    .and_then(|r| r.snapshot.as_ref())
                    .is_some_and(|next| {
                        self.snapshot.as_ref().is_some_and(|old| {
                            old.instance == next.instance && old.sequence > next.sequence
                        })
                    })
            {
                return;
            }
            let old_mode = self.mode_button();
            let mut chart_dirty = false;
            if reply.operation {
                self.pending = false;
            }
            let confirmed = reply
                .result
                .as_ref()
                .is_ok_and(|r| r.error.is_none() && r.snapshot.is_some());
            let own_change = reply.operation && self.forms.complete(confirmed);
            match reply.result {
                Ok(response) if response.error.is_none() && response.snapshot.is_some() => {
                    let mut s = response.snapshot.expect("checked snapshot");
                    let same_diagnostics = self.snapshot.as_ref().is_some_and(|old| {
                        old.instance == s.instance
                            && old.generation == s.generation
                            && old.network_generation == s.network_generation
                    });
                    if same_diagnostics && s.backpressure.is_none() {
                        s.backpressure = self
                            .snapshot
                            .as_ref()
                            .and_then(|old| old.backpressure.clone());
                    }
                    self.set(
                        SYSTEM_PROXY,
                        match s.system_proxy {
                            Some(true) => "恢复系统代理",
                            Some(false) => "启用系统代理",
                            None => "核对并恢复系统代理",
                        },
                    );
                    if own_change
                        && let Some(old) = &self.snapshot
                        && old.instance == s.instance
                    {
                        self.forms.confirm_change(old.generation, s.generation);
                    }
                    let changed = self.snapshot.as_ref().is_none_or(|old| {
                        old.instance != s.instance || old.generation != s.generation
                    });
                    self.set(
                        TITLE,
                        if s.running {
                            "代理已启动"
                        } else {
                            "代理已断开"
                        },
                    );
                    let same = self
                        .snapshot
                        .as_ref()
                        .is_some_and(|old| old.instance == s.instance && old.running == s.running);
                    if changed
                        || self
                            .snapshot
                            .as_ref()
                            .is_some_and(|old| old.network_generation != s.network_generation)
                    {
                        self.set(
                            PROBE_RESULT,
                            if s.url_test.is_some() {
                                "选择节点和协议后可测试响应延迟"
                            } else {
                                "测速不可用：请先启用 URLTest 并配置测试地址"
                            },
                        );
                    }
                    if self.visible {
                        chart_dirty = self.traffic.update(std::time::Instant::now(), &s, same);
                    }
                    for (i, (id, total, n)) in [
                        (UP_RATE, UP_TOTAL, s.application_upload_bytes),
                        (DOWN_RATE, DOWN_TOTAL, s.application_download_bytes),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        self.set(
                            id,
                            &self.traffic.samples.back().map_or_else(
                                || "待采样".into(),
                                |r| format!("{}/s", quantity(r[i])),
                            ),
                        );
                        self.set(total, &format!("累计 {}", quantity(n as f64)));
                    }
                    let strategy =
                        |key: &str| key.parse::<Strategy>().map_or("未知", Strategy::label);
                    self.show_node_status(&s);
                    self.set(
                        PROTOCOL_CURRENT,
                        &format!(
                            "{}  ·  {}",
                            strategy(&s.protocol_strategy),
                            s.protocol_order.join("  /  ")
                        ),
                    );
                    self.set(
                        STATE_SUMMARY,
                        &format!(
                            "{}  ·  节点组 {}  ·  协议组 {}",
                            match s.outbound_mode.as_str() {
                                "rule" => "规则模式",
                                "global" => "全局模式",
                                "direct" => "直连模式",
                                _ => "模式未知",
                            },
                            strategy(&s.node_strategy),
                            strategy(&s.protocol_strategy)
                        ),
                    );
                    self.set(DASH_FLOWS, &format!("活动连接 · {}", s.flows_total));
                    let setting = |configured| if configured { "已配置" } else { "未配置" };
                    self.set(
                        NETWORK_LABEL,
                        &format!(
                            "网络与带宽　DNS {} · TUN {}",
                            setting(s.dns_configured),
                            setting(s.tun_configured)
                        ),
                    );
                    if let Some(p) = response.probe {
                        self.set(
                            PROBE_RESULT,
                            &format!(
                                "{} · {} / {}　{} ms",
                                p.node, p.protocol, p.carrier, p.delay_ms
                            ),
                        );
                        self.set(DETAIL, "测速完成 · 有效期内复用同路径样本");
                    } else if self.snapshot.is_none() || reply.operation {
                        self.set(
                            DETAIL,
                            if reply.operation {
                                "后台核心已确认"
                            } else {
                                "已连接后台核心"
                            },
                        );
                    }
                    self.set(
                        CONNECT,
                        if s.running {
                            "断开代理"
                        } else {
                            "连接代理"
                        },
                    );
                    self.set(
                        ADAPTIVE,
                        if s.adaptive_upload {
                            "关闭大流退让"
                        } else {
                            "开启大流退让"
                        },
                    );
                    self.forms.observe_instance(&s.instance);
                    if changed || reply.operation {
                        self.show_form(&s);
                    }
                    self.set(
                        RULE_NOTE,
                        &if s.rule_update_status.is_empty() {
                            format!(
                                "{} · 新连接采用最新策略 · {} 份规则 · CN {}",
                                if s.persistent_configuration {
                                    "设置已保存"
                                } else {
                                    "设置仅在本次运行有效"
                                },
                                s.rule_set_count,
                                if s.cn_rules_ready {
                                    "就绪"
                                } else {
                                    "未就绪"
                                }
                            )
                        } else {
                            s.rule_update_status.clone()
                        },
                    );
                    self.set(
                        SUBSCRIPTION_STATUS,
                        if !s.subscription_configured {
                            "未配置自动订阅"
                        } else if s.subscription_update_status.is_empty() {
                            "订阅已配置"
                        } else {
                            &s.subscription_update_status
                        },
                    );
                    let new_instance = self
                        .snapshot
                        .as_ref()
                        .is_none_or(|old| old.instance != s.instance);
                    if self.page == Page::Report
                        && self.report_diagnostics
                        && (s.backpressure.is_some() || !same_diagnostics)
                    {
                        self.set(REPORT, &diagnostics::describe(&s).replace('\n', "\r\n"));
                    }
                    self.snapshot = Some(s);
                    if self.page == Page::Connections || (new_instance && self.page == Page::Report)
                    {
                        self.filter(new_instance);
                    }
                }
                Ok(response) => {
                    if response.error.as_deref() == Some("LISTENER_RESTART_REQUIRED")
                        && self.snapshot.as_ref().is_some_and(|s| !s.egress_managed && !s.tun_configured)
                        && MessageBoxW(h,wide("监听配置需要重启后台核心。现有连接会断开，配置校验或启动失败时恢复旧配置。是否继续？").as_ptr(),wide("确认重启核心").as_ptr(),MB_YESNO|MB_ICONWARNING)==IDYES {
                        let s=self.snapshot.as_ref().expect("snapshot");
                        if self.tx.try_send(Work::Control(Command::RestartFile{expected_instance:s.instance.clone(),expected_generation:s.generation,path:text(self.h(PATH))})).is_ok(){self.pending=true;self.enable();}
                        return;
                    }
                    if reply.operation
                        && let Some(s) = self.snapshot.clone()
                    {
                        self.show_form(&s);
                    }
                    let error = match response.error.as_deref().unwrap_or("RESPONSE") {
                        "SYSTEM_PROXY_REQUIRES_FIXED_LOOPBACK" => {
                            "系统代理需要固定的 127.0.0.1 混合监听端口"
                        }
                        "SYSTEM_PROXY_REQUIRES_LOCAL_INGRESS" => {
                            "请先启动本地入口；TUN/网关接管不叠加系统代理"
                        }
                        "SYSTEM_PROXY_RESTORE_UNCONFIRMED" => {
                            "系统代理恢复未确认，请运行 passgo proxy-recover 后核对"
                        }
                        "SYSTEM_PROXY_FAILED" => {
                            "系统代理未能确认启用，请检查是否有其他实例持有设置"
                        }
                        "INSTANCE_CONFLICT" => "后台核心已重启，请刷新后核对操作",
                        "RESTART_VIA_NETWORK_OWNER" => {
                            "此配置需要网络管理器恢复并重启接管，请使用网关或宿主接管工具"
                        }
                        "CONFLICT" => "配置已被其他界面修改；草稿保留，可重置本页草稿后重新编辑",
                        "CONFIG_FILE_CONFLICT" => "配置文件已被外部编辑，请重新导入后再修改",
                        "CONFIG_SAVE_FAILED" => {
                            "配置保存失败，原设置继续生效；请检查文件权限和磁盘空间"
                        }
                        "CONTROL_BUSY" => "后台控制队列繁忙，请稍后重试",
                        "FLOW_NOT_FOUND" => "该连接已结束，请刷新连接列表",
                        "PROBE_DENIED" => "测速目标被策略拒绝",
                        "PROBE_UNAVAILABLE" => "所选节点或协议没有可用的测速路径",
                        "PROBE_FAILED" | "PROBE_TIMEOUT" => "测速失败，请检查所选节点和测试地址",
                        "CORE_STOPPED" => "请先启动代理再测速",
                        "CN_RULE_SET_REQUIRED" => "尚未加载 CN 规则集；请在高级配置中添加并校验",
                        "INVALID_CONFIG_FILE" | "INVALID_CONFIG" => "配置校验失败，原配置继续生效",
                        "LISTENER_RESTART_REQUIRED" => "监听地址变更需要重新启动后台核心",
                        "UPLOAD_LIMIT" => "上行上限超出允许范围，原上限继续生效",
                        "URLTEST_CONFIG_REQUIRED" => {
                            "请在配置文件的 [url_test] 中填写测试 URL，应用配置后再选择 URLTest"
                        }
                        _ => "操作未生效，请检查配置或查看诊断",
                    };
                    self.set(DETAIL, error);
                    if matches!(
                        response.error.as_deref(),
                        Some("CONFLICT" | "INSTANCE_CONFLICT")
                    ) {
                        let _ = self.tx.try_send(Work::Control(Command::Snapshot));
                    }
                }
                Err(error) => {
                    if self.snapshot.is_none()
                        && !reply.operation
                        && text(self.h(TITLE)) == "后台核心未连接"
                    {
                        return;
                    }
                    self.snapshot = None;
                    if self.report_diagnostics {
                        self.set(REPORT, "核心状态未知，诊断采样已失效；请只读核对。");
                    }
                    self.set(NETWORK_LABEL, "网络与带宽");
                    chart_dirty = self.traffic.reset();
                    self.set(STATE_SUMMARY, "尚未取得核心快照");
                    for id in [
                        UP_RATE,
                        DOWN_RATE,
                        UP_TOTAL,
                        DOWN_TOTAL,
                        NODE_CURRENT,
                        PROTOCOL_CURRENT,
                        PROBE_RESULT,
                    ] {
                        self.set(id, "—");
                    }
                    self.set(DASH_FLOWS, "活动连接 · —");
                    self.set(RULE_NOTE, "等待规则状态");
                    self.set(TITLE, "后台核心未连接");
                    self.set(DETAIL, &format!("{error} · 选择配置后启动"));
                    self.set(CONNECT, "启动核心");
                    if matches!(self.page, Page::Connections | Page::Report) {
                        self.filter(true);
                    }
                }
            }
            self.enable();
            let mode = self.mode_button();
            if old_mode != mode {
                for id in old_mode.into_iter().chain(mode) {
                    InvalidateRect(self.h(id), null(), 0);
                }
            }
            if chart_dirty
                && self.visible
                && let Some(rect) = &self.chart
            {
                InvalidateRect(h, rect, 0);
            }
        }
    }
}
