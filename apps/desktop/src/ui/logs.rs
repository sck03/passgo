use super::*;
use crate::{app::Desktop, controller::Work};
pub(super) fn render(view: &Desktop, cx: &mut Context<Desktop>) -> AnyElement {
    let text = view
        .logs
        .as_ref()
        .and_then(|logs| logs["text"].as_str())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            view.snapshot
                .as_ref()
                .map(|s| {
                    s.events
                        .iter()
                        .rev()
                        .take(64)
                        .map(|event| format!("{} · {}", event.id, event.reason))
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_else(|| "尚无核心事件".into())
        });
    v_flex()
        .gap_4()
        .child(
            Button::new("read-logs")
                .label("读取本机运行日志")
                .disabled(view.file_pending)
                .on_click(cx.listener(|this, _, _, cx| {
                    if this.controller.send(Work::Logs).is_ok() {
                        this.file_pending = true;
                    }
                    cx.notify();
                })),
        )
        .child(card(
            view.dark,
            "最近核心事件 / 本机日志",
            div().text_sm().whitespace_normal().child(text),
        ))
        .into_any_element()
}
