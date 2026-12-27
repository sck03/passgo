use super::*;
use crate::app::Desktop;
use passgo_control::Command;
pub(super) fn render(
    view: &Desktop,
    _window: &mut Window,
    cx: &mut Context<Desktop>,
) -> AnyElement {
    let s = view.snapshot.as_ref();
    let p = crate::palette::colors(view.dark);
    let resources = s.map_or_else(
        || "读取诊断后显示实际驻留内存与受控预留".into(),
        |s| {
            format!(
                "业务 {} · 受控预留 {} / {} · 驻留 {}",
                s.resources.flows_used,
                crate::dashboard::quantity(s.resources.flow_buffer_used as f64),
                crate::dashboard::quantity(s.resources.flow_buffer_limit as f64),
                s.backpressure
                    .as_ref()
                    .and_then(|b| b.resident_bytes)
                    .map_or("未知".into(), |n| crate::dashboard::quantity(n as f64))
            )
        },
    );
    let controls = h_flex()
        .flex_wrap()
        .gap_2()
        .child(dashboard::action(
            view,
            "adaptive-upload",
            if s.is_some_and(|s| s.adaptive_upload) {
                "关闭大流退让"
            } else {
                "启用大流退让"
            },
            dashboard::expected(view, |s| Command::AdaptiveUpload {
                expected_instance: s.instance.clone(),
                expected_generation: s.generation,
                enabled: !s.adaptive_upload,
            }),
            cx,
        ))
        .child(dashboard::action(
            view,
            "release-memory",
            "释放闲置内存",
            dashboard::expected(view, |s| Command::ReleaseMemory {
                expected_instance: s.instance.clone(),
                expected_generation: s.generation,
            }),
            cx,
        ))
        .child(dashboard::action(
            view,
            "clear-dns",
            "清理DNS缓存",
            dashboard::expected(view, |s| Command::ClearDnsCache {
                expected_instance: s.instance.clone(),
                expected_generation: s.generation,
            }),
            cx,
        ))
        .child(dashboard::action(
            view,
            "update-rules",
            "更新规则",
            dashboard::expected(view, |s| Command::UpdateRules {
                expected_instance: s.instance.clone(),
                expected_generation: s.generation,
            }),
            cx,
        ))
        .child(dashboard::action(
            view,
            "update-subscription",
            "更新节点订阅",
            dashboard::expected(view, |s| Command::UpdateSubscription {
                expected_instance: s.instance.clone(),
                expected_generation: s.generation,
            }),
            cx,
        ));
    v_flex()
        .gap_4()
        .child(card(
            view.dark,
            "外观",
            h_flex()
                .gap_2()
                .child(
                    Button::new("system-theme")
                        .label("跟随系统")
                        .selected(view.follow_system)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.follow_system = true;
                            this.dark = matches!(
                                window.appearance(),
                                WindowAppearance::Dark | WindowAppearance::VibrantDark
                            );
                            crate::ui::theme(this.dark, cx);
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("theme")
                        .label(if view.dark {
                            "切换浅色"
                        } else {
                            "切换深色"
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.dark = !this.dark;
                            this.follow_system = false;
                            crate::ui::theme(this.dark, cx);
                            cx.notify();
                        })),
                ),
        ))
        .child(card(
            view.dark,
            "控制连接",
            v_flex()
                .gap_2()
                .child(Input::new(&view.input_endpoint))
                .child(
                    Button::new("reconnect")
                        .label("连接本机核心")
                        .disabled(view.pending || view.file_pending)
                        .on_click(cx.listener(|this, _, _, cx| this.reconnect(cx))),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(p.muted))
                        .child(format!("当前地址：{}", view.endpoint)),
                ),
        ))
        .child(card(
            view.dark,
            "资源与维护",
            v_flex()
                .gap_3()
                .child(resources)
                .child(
                    s.and_then(|s| s.backpressure.as_ref())
                        .and_then(|b| b.sampled_at.clone())
                        .map_or("尚未主动采样".into(), |t| {
                            format!("诊断采样时间：{t}")
                        }),
                )
                .child(controls)
                .child(Input::new(&view.input_limit))
                .child(
                    Button::new("upload-limit")
                        .label("应用上传限额")
                        .disabled(view.pending || view.snapshot.is_none())
                        .on_click(cx.listener(|this, _, _, cx| {
                            match this.input_limit.read(cx).value().parse::<u64>() {
                                Ok(bytes) => {
                                    if let Some(s) = &this.snapshot {
                                        this.control(
                                            Command::UploadLimit {
                                                expected_instance: s.instance.clone(),
                                                expected_generation: s.generation,
                                                bytes_per_second: bytes,
                                            },
                                            cx,
                                        );
                                    }
                                }
                                Err(_) => {
                                    this.notice = "请输入有效的字节/秒整数".into();
                                    cx.notify();
                                }
                            }
                        })),
                ),
        ))
        .child(card(
            view.dark,
            "到节点地址族",
            h_flex().flex_wrap().gap_2().children(
                [
                    ("auto", "自动"),
                    ("ipv4-only", "仅IPv4"),
                    ("ipv6-only", "仅IPv6"),
                    ("prefer-ipv4", "优先IPv4"),
                    ("prefer-ipv6", "优先IPv6"),
                ]
                .map(|(family, label)| {
                    dashboard::action(
                        view,
                        id("family", family),
                        label,
                        dashboard::expected(view, |s| Command::Family {
                            expected_instance: s.instance.clone(),
                            expected_generation: s.generation,
                            family: family.into(),
                        }),
                        cx,
                    )
                    .selected(s.is_some_and(|s| s.node_family == family))
                }),
            ),
        ))
        .into_any_element()
}
