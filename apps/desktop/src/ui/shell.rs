use super::*;
pub fn render(view: &mut Desktop, window: &mut Window, cx: &mut Context<Desktop>) -> AnyElement {
    let p = crate::palette::colors(view.dark);
    window.set_rem_size(px(14. * view.zoom));
    let width = window.viewport_size().width.as_f32() / view.zoom;
    let compact = width < 1000. || view.collapsed;
    let drawer = width < 640.;
    let rail = if compact { 64. } else { 200. };
    view.content_width = width - if drawer { 0. } else { rail } - 32.;
    let navigation = v_flex()
        .w(px(rail))
        .h_full()
        .flex_shrink_0()
        .p_2()
        .gap_2()
        .bg(rgb(p.rail))
        .child(
            div()
                .h_10()
                .px_2()
                .font_semibold()
                .child(if compact { "PG" } else { "PassGo" }),
        )
        .children(Page::ALL.map(|page| {
            Button::new(id("page", page as usize))
                .ghost()
                .icon(page.icon())
                .w_full()
                .selected(view.page == page)
                .when(!compact, |button| button.label(page.label()))
                .tooltip(page.label())
                .on_click(cx.listener(move |this, _, _, cx| this.navigate(page, cx)))
        }))
        .child(div().flex_1())
        .when(!compact, |nav| {
            nav.child(div().text_xs().px_2().child(env!("PASSGO_LABEL")))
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
    let editing = matches!(view.page, Page::Profiles | Page::Rules);
    let notice = view.notice.clone();
    let footer = v_flex()
        .flex_shrink_0()
        .border_t_1()
        .border_color(rgb(p.border))
        .px_4()
        .py_2()
        .gap_2()
        .when(editing, |footer| {
            footer.child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new("pinned-save")
                            .primary()
                            .label(if view.page == Page::Profiles {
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
                            .label("丢弃草稿")
                            .disabled(view.file_pending)
                            .on_click(cx.listener(|this, _, _, cx| this.discard_drafts(cx))),
                    ),
            )
        })
        .child(
            div()
                .id("status-notice")
                .text_sm()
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
    h_flex()
        .size_full()
        .overflow_hidden()
        .bg(rgb(p.background))
        .text_color(rgb(p.ink))
        .text_size(px(14. * view.zoom))
        .when(!drawer, |root| root.child(navigation))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .h_full()
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .px_4()
                        .py_2()
                        .gap_2()
                        .border_b_1()
                        .border_color(rgb(p.border))
                        .when(!drawer, |header| {
                            header.child(
                                Button::new("toggle-navigation")
                                    .ghost()
                                    .label(if compact { "展开" } else { "收起" })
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
                        .child(
                            Button::new("refresh")
                                .ghost()
                                .icon(IconName::RefreshCw)
                                .tooltip("只读刷新")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.control(passgo_control::Command::Snapshot, cx)
                                })),
                        ),
                )
                .when(drawer, |body| {
                    body.child(
                        h_flex()
                            .flex_shrink_0()
                            .flex_wrap()
                            .px_2()
                            .gap_1()
                            .children(Page::ALL.map(|page| {
                                Button::new(id("compact-page", page as usize))
                                    .small()
                                    .label(page.label())
                                    .selected(view.page == page)
                                    .on_click(
                                        cx.listener(move |this, _, _, cx| this.navigate(page, cx)),
                                    )
                            })),
                    )
                })
                .child(
                    v_flex()
                        .id(id("page-scroll", view.page as usize))
                        .track_scroll(&view.scrolls[view.page as usize])
                        .flex_1()
                        .min_h_0()
                        .min_w_0()
                        .overflow_y_scroll()
                        .p_4()
                        .gap_4()
                        .children(review)
                        .child(content)
                        .child(div().h_4().flex_shrink_0()),
                )
                .child(footer),
        )
        .into_any_element()
}
