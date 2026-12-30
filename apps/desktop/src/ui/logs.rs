use super::*;
pub(super) fn render(view: &Desktop, cx: &mut Context<Desktop>) -> AnyElement {
    let visible = view.logs.visible();
    let copy = visible.clone();
    let count = visible.len();
    let details = view.logs.details;
    v_flex()
        .gap_3()
        .child(
            div()
                .text_sm()
                .child("本机日志包含核心启动阶段和失败原因；核心尚未就绪时也可读取。"),
        )
        .child(
            h_flex()
                .flex_wrap()
                .gap_2()
                .child(
                    Button::new("read-logs")
                        .label("读取本机运行日志")
                        .disabled(view.file_pending)
                        .on_click(cx.listener(|this, _, _, cx| this.read_logs(cx))),
                )
                .child(
                    Button::new("copy-logs")
                        .label("复制筛选结果")
                        .disabled(count == 0)
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(
                                copy.iter()
                                    .map(|line| format!("{}\n{}", line.summary, line.detail))
                                    .collect::<Vec<_>>()
                                    .join("\n"),
                            ))
                        }),
                )
                .child(
                    Button::new("log-detail-mode")
                        .label(if details {
                            "显示易读摘要"
                        } else {
                            "显示技术详情"
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.logs.details = !this.logs.details;
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .text_sm()
                        .child(format!("{count} 行 · 最多保留最近 2048 行")),
                ),
        )
        .child(Input::new(&view.input_log_filter))
        .child(
            uniform_list(
                "log-lines",
                count,
                cx.processor(move |_, range: std::ops::Range<usize>, _, _| {
                    range
                        .map(|index| {
                            div()
                                .id(index)
                                .h_8()
                                .px_2()
                                .text_sm()
                                .text_ellipsis()
                                .child(if details {
                                    visible[index].detail.clone()
                                } else {
                                    visible[index].summary.clone()
                                })
                                .tooltip({
                                    let line = visible[index].detail.clone();
                                    move |window, cx| {
                                        gpui_kit::component::tooltip::Tooltip::new(line.to_string())
                                            .build(window, cx)
                                    }
                                })
                        })
                        .collect::<Vec<_>>()
                }),
            )
            .h(px(
                (view.viewport_height - 180.).clamp(120., 480.) * view.zoom
            ))
            .w_full(),
        )
        .into_any_element()
}
