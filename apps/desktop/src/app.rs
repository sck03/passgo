//! Confirmed state, drafts and request coordination shared by all desktop platforms.
mod control;
mod editing;
mod events;
mod fields;
mod files;
use crate::editor::Editor;
use crate::{
    controller::{self, Event, Work},
    dashboard::Traffic,
    ui::{self, Page},
};
use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::*;
use passgo_control::{
    Command, Snapshot,
    profile::{self, Action},
};
use std::{collections::BTreeMap, path::PathBuf, time::Instant};

pub struct Review {
    pub title: String,
    pub text: String,
    pub action: Action,
}
pub struct Desktop {
    pub controller: controller::Handle,
    pub snapshot: Option<Snapshot>,
    pub page: Page,
    pub dark: bool,
    pub follow_system: bool,
    pub collapsed: bool,
    pub zoom: f32,
    pub content_width: f32,
    pub viewport_height: f32,
    pub selected_node: Option<String>,
    pub selected_flow: Option<u64>,
    pub flow_stale: bool,
    pub profile_node: usize,
    pub diagnostics_open: bool,
    pub logs: crate::logs::Logs,
    pub scrolls: [ScrollHandle; 7],
    pub notice: String,
    pub pending: bool,
    pub measuring: bool,
    pub uncertain: bool,
    pub traffic: Traffic,
    pub path: PathBuf,
    pub endpoint: String,
    pub profile: Option<profile::View>,
    pub section: String,
    pub fields: BTreeMap<String, Editor>,
    pub drafts: BTreeMap<String, String>,
    pub rule_fields: BTreeMap<String, Editor>,
    pub rule_drafts: BTreeMap<String, String>,
    pub rule: Option<profile::rules::Draft>,
    pub rule_page: Option<profile::rules::Page>,
    pub rule_kind: profile::rules::Kind,
    pub explain_host: Entity<InputState>,
    pub explain_port: Entity<InputState>,
    pub explain_type: &'static str,
    pub explanation: Option<SharedString>,
    pending_url: Option<String>,
    pending_path: Option<PathBuf>,
    pub review: Option<Review>,
    pub next_commit: Option<Action>,
    pub file_ticket: u64,
    pub file_pending: bool,
    pub file_uncertain: bool,
    file_operation: bool,
    replace_profile: bool,
    review_epoch: u64,
    pub history: Option<serde_json::Value>,
    pub save_output: Option<String>,
    result_output: Option<PathBuf>,
    saving_rule: bool,
    pub draft_epoch: u64,
    pub submitted_epoch: u64,
    pub input_path: Entity<InputState>,
    pub input_url: Entity<InputState>,
    pub input_raw: Entity<TextareaState>,
    pub input_endpoint: Entity<InputState>,
    pub input_limit: Entity<InputState>,
    pub limit_unit: usize,
    pub limit_dirty: bool,
    limit_base: Option<(String, u64)>,
    submitted_limit: Option<u64>,
    pending_limit: Option<String>,
    pub input_filter: Entity<InputState>,
    pub input_log_filter: Entity<InputState>,
    _events: Task<()>,
    _subscriptions: Vec<Subscription>,
    field_subscriptions: Vec<Subscription>,
    rule_subscriptions: Vec<Subscription>,
}
pub fn input(
    window: &mut Window,
    cx: &mut App,
    value: &str,
    hint: &str,
    limit: usize,
) -> Entity<InputState> {
    cx.new(|cx| {
        let mut input = InputState::new(window, cx)
            .placeholder(hint.to_owned())
            .validate(move |text, _| text.len() <= limit);
        input.set_value(value.to_owned(), window, cx);
        input
    })
}
impl Desktop {
    pub fn new(
        endpoint: String,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (controller, events) = controller::start(endpoint.clone());
        let input_path = input(
            window,
            cx,
            &path.to_string_lossy(),
            "本地 YAML / TOML 配置路径",
            4096,
        );
        let input_url = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("粘贴 VPS 生成的完整配置 HTTPS 链接")
                .masked(true)
                .validate(|text, _| text.len() <= 4096)
        });
        let input_raw =
            cx.new(|cx| TextareaState::new(window, cx).placeholder("粘贴完整配置，先预览后保存"));
        let input_endpoint = input(window, cx, &endpoint, "本机控制地址", 4096);
        let input_limit = input(window, cx, "0", "0 表示不限速", 32);
        let input_filter = input(window, cx, "", "筛选节点、协议与原因", 256);
        let input_log_filter = input(window, cx, "", "筛选日志级别与原因", 256);
        let explain_host = input(window, cx, "", "域名或 IP", 253);
        let explain_port = input(window, cx, "443", "端口 1–65535", 5);
        let mut subscriptions =
            vec![
                cx.subscribe_in(&input_filter, window, |_, _, _: &InputEvent, _, cx| {
                    cx.notify()
                }),
            ];
        for field in [&explain_host, &explain_port] {
            subscriptions.push(
                cx.subscribe_in(field, window, |this, _, _: &InputEvent, _, cx| {
                    this.explanation = None;
                    cx.notify();
                }),
            );
        }
        subscriptions.push(cx.subscribe_in(
            &input_path,
            window,
            |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    if this.path_changed(cx) {
                        this.draft_epoch = this.draft_epoch.wrapping_add(1);
                    }
                    cx.notify();
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &input_log_filter,
            window,
            |this, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.logs.set_filter(input.read(cx).value().as_ref());
                    cx.notify();
                }
            },
        ));
        let raw = input_raw.clone();
        subscriptions.push(cx.subscribe_in(
            &input_raw,
            window,
            move |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change) {
                    if raw.read(cx).value().len() > 1048576 {
                        raw.update(cx, |input, cx| input.set_value("", window, cx));
                        this.notice = "完整配置最多1 MiB，超长内容已清除".into();
                    }
                    this.draft_epoch = this.draft_epoch.wrapping_add(1);
                    cx.notify();
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &input_url,
            window,
            |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.draft_epoch = this.draft_epoch.wrapping_add(1);
                    cx.notify();
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &input_limit,
            window,
            |this, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.submitted_limit = None;
                    let value =
                        passgo_control::rate::parse(&input.read(cx).value(), this.limit_scale());
                    let dirty = this
                        .snapshot
                        .as_ref()
                        .is_none_or(|s| value != Ok(s.upload_bytes_per_second));
                    if !this.limit_dirty && dirty {
                        this.limit_base = this
                            .snapshot
                            .as_ref()
                            .map(|s| (s.instance.clone(), s.generation));
                    }
                    this.limit_dirty = dirty;
                    cx.notify();
                }
            },
        ));
        subscriptions.push(
            cx.observe_window_visibility(window, |this, visibility, _, cx| {
                this.controller.visible.store(
                    visibility.is_visible(),
                    std::sync::atomic::Ordering::Release,
                );
                if visibility.is_visible() {
                    this.traffic.reset();
                    let _ = this.controller.send(Work::Wake);
                    cx.notify();
                }
            }),
        );
        subscriptions.push(cx.observe_window_appearance(window, |this, window, cx| {
            if this.follow_system {
                this.dark = matches!(
                    window.appearance(),
                    WindowAppearance::Dark | WindowAppearance::VibrantDark
                );
                crate::ui::theme(this.dark, cx);
                cx.notify();
            }
        }));
        subscriptions.push(cx.observe_window_display(window, |_, window, cx| {
            crate::layout::fit(window, cx);
            cx.notify();
        }));
        // A restore can report the maximized viewport for one event. Only
        // constrain geometry on display changes, never during native resizing.
        let events_task = Self::listen(events, cx);
        Self {
            controller,
            snapshot: None,
            page: Page::Overview,
            dark: matches!(
                window.appearance(),
                WindowAppearance::Dark | WindowAppearance::VibrantDark
            ),
            follow_system: true,
            collapsed: false,
            zoom: 1.,
            content_width: 800.,
            viewport_height: 640.,
            selected_node: None,
            selected_flow: None,
            flow_stale: true,
            profile_node: 0,
            diagnostics_open: false,
            logs: Default::default(),
            scrolls: std::array::from_fn(|_| ScrollHandle::new()),
            notice: "正在连接独立核心…".into(),
            pending: false,
            measuring: false,
            uncertain: false,
            traffic: Traffic::default(),
            path,
            endpoint,
            profile: None,
            section: "nodes".into(),
            fields: BTreeMap::new(),
            drafts: BTreeMap::new(),
            rule_fields: BTreeMap::new(),
            rule_drafts: BTreeMap::new(),
            rule: None,
            rule_page: None,
            rule_kind: profile::rules::Kind::Route,
            explain_host,
            explain_port,
            explain_type: "tcp",
            explanation: None,
            pending_url: None,
            pending_path: None,
            review: None,
            next_commit: None,
            file_ticket: 0,
            file_pending: false,
            file_uncertain: false,
            file_operation: false,
            replace_profile: true,
            review_epoch: 0,
            history: None,
            save_output: None,
            result_output: None,
            saving_rule: false,
            draft_epoch: 0,
            submitted_epoch: 0,
            input_path,
            input_url,
            input_raw,
            input_endpoint,
            input_limit,
            limit_unit: 0,
            limit_dirty: false,
            limit_base: None,
            submitted_limit: None,
            pending_limit: None,
            input_filter,
            input_log_filter,
            _events: events_task,
            _subscriptions: subscriptions,
            field_subscriptions: Vec::new(),
            rule_subscriptions: Vec::new(),
        }
    }
}
impl Desktop {
    fn listen(events: controller::outbox::Receiver, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                events.wait().await;
                let mut batch = Vec::with_capacity(8);
                while let Ok(event) = events.try_recv() {
                    batch.push(event);
                }
                let Some(this) = this.upgrade() else { break };
                this.update(cx, |view, cx| {
                    let mut changed = false;
                    for event in batch {
                        changed |= view.accept(event, cx);
                    }
                    if changed {
                        cx.notify();
                    }
                });
            }
        })
    }
    pub fn limit_scale(&self) -> u32 {
        passgo_control::rate::UNITS[self.limit_unit].1
    }
    pub fn change_unit(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.limit_dirty || self.pending {
            return;
        }
        self.limit_unit = index;
        self.discard_limit(cx);
    }
    pub fn stale_limit(&self) -> bool {
        self.limit_dirty
            && !matches!((&self.limit_base, &self.snapshot),
            (Some((instance, generation)), Some(s)) if *instance == s.instance && *generation == s.generation)
    }
    pub fn discard_limit(&mut self, cx: &mut Context<Self>) {
        self.pending_limit = self
            .snapshot
            .as_ref()
            .map(|s| passgo_control::rate::format(s.upload_bytes_per_second, self.limit_scale()));
        self.limit_dirty = false;
        self.limit_base = None;
        cx.notify();
    }
}
impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(limit) = self.pending_limit.take().filter(|v| {
            !self.limit_dirty && self.input_limit.read(cx).value().as_ref() != v.as_str()
        }) {
            self.input_limit
                .update(cx, |input, cx| input.set_value(limit, window, cx));
            self.limit_dirty = false;
        }
        if let Some(url) = self.pending_url.take() {
            self.input_url
                .update(cx, |input, cx| input.set_value(url, window, cx));
        }
        if let Some(path) = self.pending_path.take() {
            self.input_path.update(cx, |input, cx| {
                input.set_value(path.to_string_lossy().into_owned(), window, cx)
            });
        }
        if matches!(self.page, Page::Profiles | Page::Rules) {
            self.prepare_fields(window, cx);
        }
        ui::render(self, window, cx)
    }
}
