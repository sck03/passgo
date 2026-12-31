use super::*;
pub fn render(view: &mut Desktop, window: &mut Window, cx: &mut Context<Desktop>) -> AnyElement {
    let p = crate::palette::colors(view.dark);
    window.set_rem_size(px(14. * view.zoom));
    let shell = crate::layout::Shell::measure(
        window.viewport_size(),
        view.zoom,
        cfg!(windows) && !window.is_fullscreen(),
        view.collapsed,
    );
    let crate::layout::Shell {
        width,
        height,
        strip,
        compact,
        rail,
    } = shell;
    view.viewport_height = height;
    view.content_width = width - rail - if strip { 14. } else { 28. };
    let navigation = (!strip).then(|| {
        v_flex()
            .id("page-rail")
            .overflow_y_scroll()
            .w(px(rail * view.zoom))
            .h_full()
            .flex_shrink_0()
            .p_2()
            .gap_2()
            .bg(rgb(p.rail))
            .when(!cfg!(windows), |nav| {
                nav.child(div().h_10().px_2().font_semibold().child(if compact {
                    "PG"
                } else {
                    "PassGo"
                }))
            })
            .children(Page::ALL.map(|page| {
                Button::new(id("page", page as usize))
                    .ghost()
                    .icon(page.icon())
                    .w_full()
                    .selected(view.page == page)
                    .when(view.page == page, |button| {
                        button
                            .bg(rgb(p.nav))
                            .border_l_2()
                            .border_color(rgb(p.accent))
                            .font_semibold()
                    })
                    .when(!compact, |button| button.label(page.label()))
                    .tooltip(page.label())
                    .on_click(cx.listener(move |this, _, _, cx| this.navigate(page, cx)))
            }))
            .child(div().flex_1())
            .when(!compact, |nav| {
                nav.child(div().text_xs().px_2().child(env!("PASSGO_LABEL")))
            })
    });
    let content = match view.page {
        Page::Overview => dashboard::render(view, cx),
        Page::Proxies => proxies::render(view, cx),
        Page::Profiles => profiles::render(view, cx),
        Page::Connections => connections::render(view, cx),
        Page::Rules => rules::render(view, cx),
        Page::Logs => logs::render(view, cx),
        Page::Settings => settings::render(view, window, cx),
    };
    let review = view.review.as_ref().map(|review| {
        card(
            view.dark,
            review.title.clone(),
            v_flex().gap_3().child(review.text.clone()).child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new("confirm-file")
                            .primary()
                            .label("确认保存")
                            .disabled(view.file_pending)
                            .on_click(cx.listener(|this, _, _, cx| this.confirm(cx))),
                    )
                    .child(
                        Button::new("cancel-file")
                            .label("取消")
                            .disabled(view.file_pending)
                            .on_click(cx.listener(|this, _, _, cx| this.cancel_review(cx))),
                    ),
            ),
        )
    });
    let editing = (view.page == Page::Profiles && view.profile.is_some())
        || (view.page == Page::Rules && view.rule.is_some());
    let notice = view.notice.clone();
    let footer = v_flex()
        .flex_shrink_0()
        .border_t_1()
        .border_color(rgb(p.border))
        .when(strip, |footer| {
            footer.flex_row().items_center().px_2().py_1().gap_1()
        })
        .when(!strip, |footer| footer.px_4().py_2().gap_2())
        .when(
            view.snapshot.is_none() && view.page != Page::Logs,
            |footer| {
                footer.child(
                    Button::new("startup-logs")
                        .small()
                        .label("查看启动日志")
                        .on_click(cx.listener(|this, _, _, cx| this.navigate(Page::Logs, cx))),
                )
            },
        )
        .when(editing && view.review.is_none(), |footer| {
            footer.child(
                h_flex()
                    .flex_shrink_0()
                    .gap_1()
                    .child(
                        Button::new("pinned-save")
                            .primary()
                            .when(strip, |b| b.small())
                            .label(if strip {
                                if view.page == Page::Profiles {
                                    "预览"
                                } else {
                                    "保存"
                                }
                            } else if view.page == Page::Profiles {
                                "预览并保存"
                            } else {
                                "保存规则"
                            })
                            .disabled(
                                view.file_pending
                                    || view.file_uncertain
                                    || if view.page == Page::Profiles {
                                        view.profile.is_none()
                                    } else {
                                        view.rule.is_none() || !view.rule_drafts.is_empty()
                                    },
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.page == Page::Profiles {
                                    this.save_fields(cx);
                                } else if let Some(rule) = &this.rule {
                                    this.review_action(
                                        "保存规则",
                                        "保存本地文件，运行配置须独立应用。",
                                        passgo_control::profile::Action::PutRule {
                                            kind: rule.kind,
                                            index: rule.index,
                                            revision: rule.revision.clone(),
                                            document: rule.document.clone(),
                                            output: None,
                                        },
                                        cx,
                                    );
                                }
                            })),
                    )
                    .child(
                        Button::new("pinned-discard")
                            .when(strip, |b| b.small())
                            .label(if strip { "丢弃" } else { "丢弃草稿" })
                            .disabled(view.file_pending)
                            .on_click(cx.listener(|this, _, _, cx| this.discard_drafts(cx))),
                    ),
            )
        })
        .child(
            div()
                .id("status-notice")
                .min_w_0()
                .when(strip, |status| status.flex_1().text_xs())
                .when(!strip, |status| status.text_sm())
                .text_color(rgb(if view.uncertain || view.file_uncertain {
                    p.attention
                } else {
                    p.muted
                }))
                .text_ellipsis()
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(notice.clone()).build(window, cx)
                })
                .child(view.notice.clone()),
        );
    let body = h_flex()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_hidden()
        .bg(rgb(p.background))
        .text_color(rgb(p.ink))
        .text_size(px(14. * view.zoom))
        .children(navigation)
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .h_full()
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .gap_1()
                        .when(strip, |header| {
                            header.px_2().py_1().child(
                                h_flex()
                                    .id("page-strip")
                                    .flex_1()
                                    .min_w_0()
                                    .gap_1()
                                    .overflow_x_scroll()
                                    .children(
                                        Page::PRIMARY
                                            .into_iter()
                                            .chain(view.page.primary().secondary())
                                            .map(|page| {
                                                Button::new(id("compact-page", page as usize))
                                                    .small()
                                                    .ghost()
                                                    .flex_shrink_0()
                                                    .label(page.label())
                                                    .tooltip(page.label())
                                                    .selected(view.page == page)
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.navigate(page, cx)
                                                    }))
                                            }),
                                    ),
                            )
                        })
                        .when(!strip, |header| {
                            header
                                .px_4()
                                .py_2()
                                .when(width >= 1000., |header| {
                                    header.child(
                                        Button::new("toggle-navigation")
                                            .ghost()
                                            .icon(IconName::PanelLeft)
                                            .tooltip(if compact {
                                                "展开导航"
                                            } else {
                                                "收起导航"
                                            })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.collapsed = !this.collapsed;
                                                cx.notify();
                                            })),
                                    )
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_lg()
                                        .font_semibold()
                                        .child(view.page.label()),
                                )
                        })
                        .child(
                            Button::new("refresh")
                                .ghost()
                                .when(strip, |b| b.small())
                                .icon(IconName::RefreshCw)
                                .tooltip("只读刷新")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if this.page == Page::Logs {
                                        this.read_logs(cx);
                                    } else if this.page == Page::Connections {
                                        this.control(
                                            dashboard::expected(this, |s| {
                                                passgo_control::Command::FlowPage {
                                                    expected_instance: s.instance.clone(),
                                                    expected_generation: s.generation,
                                                    after: s.flows_after,
                                                }
                                            })
                                            .unwrap_or(passgo_control::Command::Snapshot),
                                            cx,
                                        );
                                    } else {
                                        this.control(passgo_control::Command::Snapshot, cx);
                                    }
                                })),
                        ),
                )
                .child(
                    v_flex()
                        .id(id("page-scroll", view.page as usize))
                        .track_scroll(&view.scrolls[view.page as usize])
                        .flex_1()
                        .min_h_0()
                        .min_w_0()
                        .overflow_y_scroll()
                        .when(strip, |body| body.p_2().gap_2())
                        .when(!strip, |body| body.p_4().gap_4())
                        .children(review)
                        .child(content)
                        .child(div().h_4().flex_shrink_0()),
                )
                .child(footer),
        );
    let root = v_flex()
        .size_full()
        .bg(rgb(p.surface))
        .text_color(rgb(p.ink));
    #[cfg(windows)]
    let root = root.when(!window.is_fullscreen(), |root| {
        root.child(caption(
            window,
            p,
            if strip {
                "PassGo · ".to_owned() + view.page.label()
            } else {
                "PassGo".into()
            },
        ))
    });
    root.child(body).into_any_element()
}

// Only the title is a non-client drag region. All three buttons use the
// same client-area click path, including cancellation on release outside.
#[cfg(windows)]
fn caption(window: &Window, p: crate::palette::Palette, title: String) -> Div {
    let maximized = window.is_maximized();
    let control = |id: &'static str, icon, hint: &'static str| {
        Button::new(id)
            .ghost()
            .icon(icon)
            .tooltip(hint)
            .w(px(46.))
            .h(px(34.))
    };
    h_flex()
        .h(px(36.))
        .flex_shrink_0()
        .bg(rgb(p.rail))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .items_center()
                .px_4()
                .window_control_area(WindowControlArea::Drag)
                .text_size(px(13.))
                .font_semibold()
                .child(title),
        )
        .child(
            control("window-min", IconName::WindowMinimize, "最小化")
                .on_click(|_, w, _| w.minimize_window()),
        )
        .child(
            control(
                "window-zoom",
                if maximized {
                    IconName::WindowRestore
                } else {
                    IconName::WindowMaximize
                },
                if maximized { "还原" } else { "最大化" },
            )
            .on_click(|_, w, _| passgo_window_frame::toggle_maximize(w)),
        )
        .child(
            control(
                "window-close",
                IconName::WindowClose,
                "关闭窗口，保留后台核心",
            )
            .on_click(|_, w, _| w.remove_window()),
        )
}
