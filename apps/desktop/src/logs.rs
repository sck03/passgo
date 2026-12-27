//! Bounded log data and cached filtering, independent of window rendering.
use gpui_kit::SharedString;
use passgo_control::EventView;
use std::sync::Arc;

#[derive(Default)]
pub struct Logs {
    loaded: bool,
    lines: Vec<SharedString>,
    filter: String,
    visible: Arc<Vec<SharedString>>,
}
impl Logs {
    pub fn visible(&self) -> Arc<Vec<SharedString>> {
        self.visible.clone()
    }
    pub fn set_text(&mut self, text: &str) {
        self.loaded = true;
        self.lines = text
            .lines()
            .rev()
            .take(2048)
            .map(|line| SharedString::from(line.chars().take(4096).collect::<String>()))
            .collect();
        self.refilter();
    }
    pub fn set_events(&mut self, events: &[EventView]) {
        if !self.loaded {
            self.lines = events
                .iter()
                .rev()
                .take(2048)
                .map(|event| SharedString::from(format!("{} · {}", event.id, event.reason)))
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
                .filter(|line| self.filter.is_empty() || line.to_lowercase().contains(&self.filter))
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
        logs.set_text("INFO connected\nWARN timeout");
        logs.set_filter("warn");
        assert_eq!(logs.visible()[0].as_ref(), "WARN timeout");
        let visible = logs.visible();
        logs.set_filter("WARN");
        logs.set_events(&[]);
        assert!(Arc::ptr_eq(&visible, &logs.visible()));
        logs.set_text("INFO done");
        assert!(logs.visible().is_empty());
        logs.set_filter("");
        assert_eq!(logs.visible()[0].as_ref(), "INFO done");
    }
    #[test]
    fn newest_lines_and_unicode_rows_stay_bounded() {
        let mut logs = Logs::default();
        let text = (0..3000).map(|n| format!("{n}\n")).collect::<String>();
        logs.set_text(&text);
        assert_eq!(logs.visible().len(), 2048);
        assert_eq!(logs.visible()[0].as_ref(), "2999");
        logs.set_text(&"界".repeat(5000));
        assert_eq!(logs.visible()[0].chars().count(), 4096);
    }
}
