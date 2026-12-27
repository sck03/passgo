//! Confirmed state, drafts and request coordination shared by all desktop platforms.
mod control;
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
    pub upload: Option<String>,
}
pub struct Desktop {
    pub controller: controller::Handle,
    pub snapshot: Option<Snapshot>,
    pub page: Page,
    pub dark: bool,
    pub follow_system: bool,
    pub collapsed: bool,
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
    pub logs: Option<serde_json::Value>,
    pending_url: Option<String>,
    pending_path: Option<PathBuf>,
    pub review: Option<Review>,
    pub next_commit: Option<Action>,
    pub file_ticket: u64,
    pub file_pending: bool,
    pub file_uncertain: bool,
    file_operation: bool,
    review_epoch: u64,
    pub history: Option<serde_json::Value>,
    pub export: Option<String>,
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
    pub input_filter: Entity<InputState>,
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
        let input_url = input(window, cx, "", "完整配置 HTTPS 来源", 4096);
        let input_raw =
            cx.new(|cx| TextareaState::new(window, cx).placeholder("粘贴完整配置，先预览后保存"));
        let input_endpoint = input(window, cx, &endpoint, "本机控制地址", 4096);
        let input_limit = input(window, cx, "0", "上传字节/秒，0不固定限速", 32);
        let input_filter = input(window, cx, "", "筛选节点、协议与原因", 256);
        let mut subscriptions =
            vec![
                cx.subscribe_in(&input_filter, window, |_, _, _: &InputEvent, _, cx| {
                    cx.notify()
                }),
            ];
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
        let events_task = cx.spawn(async move |this, cx| {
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
                        changed |= view.accept(event);
                    }
                    if changed {
                        cx.notify();
                    }
                });
            }
        });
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
            logs: None,
            pending_url: None,
            pending_path: None,
            review: None,
            next_commit: None,
            file_ticket: 0,
            file_pending: false,
            file_uncertain: false,
            file_operation: false,
            review_epoch: 0,
            history: None,
            export: None,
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
            input_filter,
            _events: events_task,
            _subscriptions: subscriptions,
            field_subscriptions: Vec::new(),
            rule_subscriptions: Vec::new(),
        }
    }
}
fn projection(snapshot: &Snapshot) -> String {
    format!(
        "{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}",
        snapshot.instance,
        snapshot.generation,
        snapshot.network_generation,
        snapshot.running,
        snapshot.outbound_mode,
        snapshot.application_upload_bytes,
        snapshot.application_download_bytes,
        snapshot.flows_total,
        snapshot.sequence,
        snapshot.rule_update_status,
        snapshot.subscription_update_status
    )
}
impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
