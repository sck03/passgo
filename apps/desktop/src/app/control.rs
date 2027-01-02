use super::*;

impl Desktop {
    pub fn control(&mut self, command: Command, cx: &mut Context<Self>) {
        if self.uncertain && matches!(command, Command::Snapshot) {
            if let Err(error) = self.controller.send(Work::Reconcile) {
                self.notice = error;
                cx.notify();
            }
            return;
        }
        if self.flow_stale && matches!(command, Command::CloseFlow { .. }) {
            self.notice = "连接详情尚未重新确认，请只读刷新".into();
            cx.notify();
            return;
        }
        let limit = if let Command::UploadLimit {
            bytes_per_second, ..
        } = &command
        {
            if self.stale_limit() {
                self.notice = "实例或配置已变化，请重新核对限额".into();
                cx.notify();
                return;
            }
            Some(*bytes_per_second)
        } else {
            None
        };
        let measurement = matches!(command, Command::TestNode { .. });
        let write = !command.read_only() && !measurement;
        if write && (self.pending || self.uncertain) {
            self.notice = "操作结果待核对，请先只读刷新".into();
            cx.notify();
            return;
        }
        match self.controller.send(Work::Control(command)) {
            Ok(()) => {
                if write {
                    self.submitted_limit = limit;
                }
                self.pending |= write;
                self.measuring |= measurement;
            }
            Err(error) => self.notice = error,
        }
        cx.notify();
    }

    pub fn navigate(&mut self, page: Page, cx: &mut Context<Self>) {
        if self.page == page {
            return;
        }
        if self.page == Page::Connections || page == Page::Connections {
            self.flow_stale = true;
            self.selected_flow = None;
        }
        self.page = page;
        self.controller.flow_visible.store(
            page == Page::Connections,
            std::sync::atomic::Ordering::Release,
        );
        let _ = self.controller.send(Work::Wake);
        match page {
            Page::Profiles if self.profile.is_none() && !self.path.as_os_str().is_empty() => {
                self.file(Action::Inspect {}, cx)
            }
            Page::Rules => self.file(
                Action::Rules {
                    kind: self.rule_kind,
                    offset: self.rule_page.as_ref().map_or(0, |page| page.offset),
                },
                cx,
            ),
            Page::Logs => self.read_logs(cx),
            _ => {}
        }
        cx.notify();
    }

    pub fn read_logs(&mut self, cx: &mut Context<Self>) {
        if self.file_pending {
            return;
        }
        self.file_ticket = self.file_ticket.wrapping_add(1);
        match self.controller.send(Work::Logs(self.file_ticket)) {
            Ok(()) => {
                self.file_pending = true;
                self.file_operation = false;
            }
            Err(error) => self.notice = error,
        }
        cx.notify();
    }

    pub fn connect(&mut self, cx: &mut Context<Self>) {
        if self.pending || self.uncertain {
            return;
        }
        if let Some(s) = &self.snapshot {
            let command = if s.running {
                Command::Stop {
                    expected_instance: s.instance.clone(),
                    expected_generation: s.generation,
                }
            } else {
                Command::Start {
                    expected_instance: s.instance.clone(),
                    expected_generation: s.generation,
                }
            };
            self.control(command, cx);
        } else if !self.path.as_os_str().is_empty() {
            match self
                .controller
                .send(Work::Launch(self.path.to_string_lossy().into_owned()))
            {
                Ok(()) => self.pending = true,
                Err(error) => self.notice = error,
            }
            cx.notify();
        } else {
            self.notice = "请先导入或选择本地配置".into();
            cx.notify();
        }
    }

    pub fn reconnect(&mut self, cx: &mut Context<Self>) {
        if self.pending || self.file_pending {
            self.notice = "请等待当前回执，再切换控制地址".into();
            cx.notify();
            return;
        }
        let endpoint = self.input_endpoint.read(cx).value().to_string();
        let valid = if cfg!(windows) {
            endpoint.starts_with(r"\\.\pipe\") && endpoint.len() <= 256
        } else {
            std::path::Path::new(&endpoint).is_absolute() && endpoint.len() <= 100
        };
        if !valid || endpoint.contains('\0') {
            self.notice = "只允许本机命名管道或绝对Unix控制路径".into();
            cx.notify();
            return;
        }
        let (controller, events) = controller::start(endpoint.clone());
        self.controller = controller;
        self.controller.flow_visible.store(
            self.page == Page::Connections,
            std::sync::atomic::Ordering::Release,
        );
        self.endpoint = endpoint;
        self.limit_base = None;
        self.submitted_limit = None;
        self.pending_limit = None;
        self.measuring = false;
        self.selected_node = None;
        self.selected_flow = None;
        self.flow_stale = true;
        self.snapshot = None;
        self.uncertain = false;
        self.traffic.reset();
        self._events = Self::listen(events, cx);
        self.notice = "正在连接新的本机控制地址".into();
        cx.notify();
    }
}
