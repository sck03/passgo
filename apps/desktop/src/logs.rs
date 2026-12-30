//! Bounded log data and cached filtering, independent of window rendering.
use gpui_kit::SharedString;
use passgo_control::EventView;
use std::sync::Arc;

#[derive(Clone, PartialEq, Eq)]
pub struct Row {
    pub summary: SharedString,
    pub detail: SharedString,
    search: String,
}
impl Row {
    fn new(prefix: &str, message: &str, detail: String) -> Self {
        let summary = format!("{prefix}{}", passgo_control::diagnostics::summary(message));
        let search = format!("{summary}\n{detail}").to_lowercase();
        Self {
            summary: summary.into(),
            detail: detail.into(),
            search,
        }
    }
}
#[derive(Default)]
pub struct Logs {
    loaded: bool,
    lines: Vec<Row>,
    filter: String,
    visible: Arc<Vec<Row>>,
    pub details: bool,
}
impl Logs {
    pub fn visible(&self) -> Arc<Vec<Row>> {
        self.visible.clone()
    }
    pub fn set_text(&mut self, text: &str) {
        self.loaded = true;
        let lines = text
            .lines()
            .rev()
            .take(2048)
            .map(|line| {
                let detail = line.chars().take(4096).collect::<String>();
                let (prefix, message) = detail
                    .rsplit_once("]: ")
                    .map_or((String::new(), detail.as_str()), |(prefix, message)| {
                        (format!("{prefix}] · "), message)
                    });
                Row::new(&prefix, message, detail.clone())
            })
            .collect();
        if self.lines != lines {
            self.lines = lines;
            self.refilter();
        }
    }
    pub fn set_events(&mut self, events: &[EventView]) {
        if !self.loaded {
            self.lines = events
                .iter()
                .rev()
                .take(2048)
                .map(|event| {
                    let detail = event.reason.chars().take(4096).collect::<String>();
                    Row::new(&format!("{} · ", event.id), &detail, detail.clone())
                })
                .collect();
            self.refilter();
        }
    }
    pub fn set_filter(&mut self, filter: &str) {
        let filter = filter.to_lowercase();
        if self.filter != filter {
            self.filter = filter;
            self.refilter();
        }
    }
    fn refilter(&mut self) {
        self.visible = Arc::new(
            self.lines
                .iter()
                .filter(|line| self.filter.is_empty() || line.search.contains(&self.filter))
                .cloned()
                .collect(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn filtering_reuses_rows_and_loaded_logs_survive_snapshot_events() {
        let mut logs = Logs::default();
        logs.set_text("NETWORK_MONITOR_READY\nSTARTUP_FAILED reason=io kind=AddrInUse");
        logs.set_filter("端口已被占用");
        assert!(logs.visible()[0].summary.contains("端口已被占用"));
        let visible = logs.visible();
        logs.set_filter("端口已被占用");
        logs.set_events(&[]);
        assert!(Arc::ptr_eq(&visible, &logs.visible()));
        logs.set_text("DAEMON_STOPPED");
        assert!(logs.visible().is_empty());
        logs.set_filter("");
        assert_eq!(logs.visible()[0].summary.as_ref(), "核心已正常停止");
    }
    #[test]
    fn newest_lines_and_unicode_rows_stay_bounded() {
        let mut logs = Logs::default();
        let text = (0..3000).map(|n| format!("{n}\n")).collect::<String>();
        logs.set_text(&text);
        assert_eq!(logs.visible().len(), 2048);
        assert_eq!(logs.visible()[0].detail.as_ref(), "2999");
        logs.set_text(&"界".repeat(5000));
        assert_eq!(logs.visible()[0].detail.chars().count(), 4096);
    }
    #[test]
    fn identical_reads_keep_rows_and_search_includes_technical_details() {
        let mut logs = Logs::default();
        logs.set_text("2026-12-29T12:00:00Z user.err passgo-core[8]: STARTUP_FAILED stage=listener-bind reason=io kind=AddrInUse os_code=98");
        let rows = logs.visible();
        logs.set_text("2026-12-29T12:00:00Z user.err passgo-core[8]: STARTUP_FAILED stage=listener-bind reason=io kind=AddrInUse os_code=98");
        assert!(Arc::ptr_eq(&rows, &logs.visible()));
        assert!(rows[0].summary.contains("绑定监听端口"));
        logs.set_filter("os_code=98");
        assert_eq!(logs.visible().len(), 1);
    }

    #[test]
    fn transfer_summary_keeps_the_request_id_in_searchable_details() {
        let mut logs = Logs::default();
        logs.set_events(&[EventView {
            id: 5,
            flow_id: Some(12),
            reason: "DIAL".into(),
        }]);
        assert!(logs.visible()[0].summary.contains("传输中断"));
        let trace = "a".repeat(32);
        let record = format!(
            "2026-12-30T02:01:40Z user.err passgo-core[8]: DIAL side=client trace={trace} kind=TCP route=PROXY protocol=Weave carrier=H3 stage=forward"
        );
        logs.set_text(&record);
        logs.set_filter(&trace);
        let rows = logs.visible();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].detail.as_ref(), record);
        assert!(rows[0].summary.contains("请求编号"));
        assert!(!rows[0].summary.contains(&trace));
        assert!(!rows[0].summary.contains("重置"));
    }
}
