//! Bounded log data and cached filtering, independent of window rendering.
use gpui_kit::SharedString;
use passgo_control::EventView;
use std::{collections::HashMap, sync::Arc};

#[derive(Clone, PartialEq, Eq)]
pub struct Row {
    pub summary: SharedString,
    pub detail: SharedString,
    search: String,
}
impl Row {
    fn new(summary: String, detail: String) -> Self {
        let search = format!("{summary}\n{detail}").to_lowercase();
        Self {
            summary: summary.into(),
            detail: detail.into(),
            search,
        }
    }
}
/// Input is newest first. Only a recovery warning with an explicit request
/// identifier can be folded into a later outcome. Keep every original line.
#[derive(Default)]
struct Records {
    rows: Vec<(String, String)>,
    outcomes: HashMap<String, usize>,
    prepared: HashMap<String, &'static str>,
}
impl Records {
    fn push(&mut self, prefix: &str, message: &str, detail: &str, request: Option<String>) {
        let code = message.split_whitespace().next().unwrap_or_default();
        if matches!(code, "DAEMON_STARTED" | "DAEMON_READY" | "DAEMON_STOPPED") {
            self.outcomes.clear();
            self.prepared.clear();
        }
        let mut summary = passgo_control::diagnostics::summary(message);
        if matches!(code, "SETUP_TIMEOUT" | "SETUP_UNAVAILABLE") {
            let result = request.as_ref().and_then(|key| self.prepared.get(key));
            summary.push_str(" · ");
            summary.push_str(result.copied().unwrap_or("结果未知"));
        }
        if let Some(key) = request {
            let outcome = match field(message, "outcome=") {
                Some("opened") => Some("随后已建立，结束状态未知"),
                Some("completed") => Some("连接已正常结束"),
                Some("cancelled") => Some("连接已取消"),
                Some("open-failed") => Some("建立连接失败"),
                Some("forward-failed") => Some("转发失败"),
                _ => None,
            };
            if let Some(result) = outcome {
                self.prepared.entry(key.clone()).or_insert(result);
                if let Some(setup) = trace(message, "setup_trace=") {
                    self.prepared.entry(setup).or_insert(result);
                }
            }
            if code.starts_with("ANCHOR_RECOVERY_") {
                if let Some(index) = self.outcomes.remove(&key) {
                    let (summary, raw) = &mut self.rows[index];
                    summary.push_str(" · 含恢复告警");
                    raw.push('\n');
                    raw.push_str(detail);
                    return;
                }
            } else if matches!(
                code,
                "EXPIRED"
                    | "TIMEOUT"
                    | "CANCELLED"
                    | "DIAL"
                    | "COMPLETED"
                    | "TRANSPORT_CLOSED"
                    | "FORWARD_IO"
                    | "TRANSPORT_IO"
                    | "TRANSPORT_FAILED"
                    | "ANCHOR_REATTACHED"
                    | "AUTH"
                    | "DENIED"
                    | "LIMIT"
            ) || code == "FLOW_AFTER_SETUP"
                && field(message, "outcome=") != Some("opened")
            {
                self.outcomes.insert(key, self.rows.len());
            }
        }
        self.rows
            .push((format!("{prefix}{summary}"), detail.into()));
    }

    fn finish(self) -> Vec<Row> {
        self.rows
            .into_iter()
            .map(|(summary, detail)| Row::new(summary, detail))
            .collect()
    }
}
fn field<'a>(message: &'a str, prefix: &str) -> Option<&'a str> {
    message
        .split_whitespace()
        .find_map(|part| part.strip_prefix(prefix))
}
fn trace(message: &str, prefix: &str) -> Option<String> {
    if field(message, "occurrences=").is_some_and(|n| n != "1") {
        return None;
    }
    let id = field(message, prefix)?;
    (id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()) && id.bytes().any(|b| b != b'0'))
        .then(|| id.to_owned())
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
        let mut records = Records::default();
        for line in text.lines().rev().take(2048) {
            let detail = line.chars().take(4096).collect::<String>();
            let (prefix, message) = detail
                .rsplit_once("]: ")
                .map_or((String::new(), detail.as_str()), |(prefix, message)| {
                    (format!("{prefix}] · "), message)
                });
            records.push(&prefix, message, &detail, trace(message, "trace="));
        }
        let lines = records.finish();
        if self.lines != lines {
            self.lines = lines;
            self.refilter();
        }
    }
    pub fn set_events(&mut self, events: &[EventView]) {
        if !self.loaded {
            let mut records = Records::default();
            for event in events.iter().rev().take(2048) {
                let detail = event.reason.chars().take(4096).collect::<String>();
                records.push(
                    &format!("{} · ", event.id),
                    &detail,
                    &detail,
                    event.flow_id.map(|v| v.to_string()),
                );
            }
            self.lines = records.finish();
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
    fn failed_preparations_keep_raw_counts_and_match_only_confirmed_results() {
        let mut logs = Logs::default();
        let setup = "f".repeat(32);
        let trace = "a".repeat(32);
        let failed = format!("SETUP_TIMEOUT trace={setup} stage=handshake");
        logs.set_text(&format!("{failed}\nDAEMON_READY\n{failed} occurrences=2\n{failed}\nFLOW_AFTER_SETUP trace={trace} setup_trace={setup} outcome=opened\nFLOW_AFTER_SETUP trace={trace} setup_trace={setup} outcome=completed"));
        logs.set_filter("SETUP_TIMEOUT");
        let rows = logs.visible();
        assert_eq!(rows.len(), 3);
        assert!(rows[0].summary.contains("正常结束"));
        assert!(rows[1..].iter().all(|row| row.summary.contains("结果未知")));
    }
    #[test]
    fn recovery_only_joins_a_matching_outcome_and_keeps_both_lines() {
        let mut logs = Logs::default();
        let trace = "b".repeat(32);
        let warning = format!("ANCHOR_RECOVERY_TIMEOUT trace={trace}");
        let outcome = format!("EXPIRED stage=recovery trace={trace}");
        logs.set_text(&format!(
            "ANCHOR_RECOVERY_EOF\n{warning}\nEXPIRED\n{outcome}"
        ));
        assert_eq!(logs.visible().len(), 3);
        logs.set_filter("RECOVERY_TIMEOUT");
        assert_eq!(logs.visible().len(), 1);
        assert!(logs.visible()[0].summary.contains("恢复期限"));
        assert!(logs.visible()[0].detail.contains(&outcome));
        assert!(logs.visible()[0].detail.contains(&warning));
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
