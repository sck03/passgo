//! Keep a bounded history of the core's monotonic application-rate samples.
use passgo_control::Snapshot;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

#[derive(Default)]
pub struct Traffic {
    baseline: Option<(Instant, u64, u64)>,
    pub samples: VecDeque<[f64; 2]>,
}
impl Traffic {
    /// Return whether scrolling the history changes the plotted lines.
    pub fn update(&mut self, now: Instant, s: &Snapshot, same_instance: bool) -> bool {
        let (up, down) = (s.application_upload_bytes, s.application_download_bytes);
        let mut dirty = false;
        if !same_instance || !s.running {
            dirty = self.reset();
        }
        if !s.running {
            return dirty;
        }
        if let Some((then, last_up, last_down)) = self.baseline {
            let dt = now.saturating_duration_since(then);
            if up < last_up || down < last_down || dt > Duration::from_secs(10) {
                dirty |= self.reset();
            } else if dt < Duration::from_millis(500) {
                return dirty;
            } else if let (Some(up), Some(down)) =
                (s.application_upload_rate, s.application_download_rate)
            {
                let sample = [up as f64, down as f64];
                if self.samples.len() == 32 {
                    dirty |= self.samples.iter().any(|&v| v != sample);
                    self.samples.pop_front();
                } else {
                    dirty |= sample != [0.0; 2] || self.has_traffic();
                }
                self.samples.push_back(sample);
            } else {
                dirty |= self.reset();
            }
        }
        self.baseline = Some((now, up, down));
        dirty
    }
    pub fn has_traffic(&self) -> bool {
        self.samples.iter().any(|&v| v != [0.0; 2])
    }
    pub fn reset(&mut self) -> bool {
        let dirty = self.has_traffic();
        self.baseline = None;
        self.samples.clear();
        dirty
    }
}
pub fn quantity(mut value: f64) -> String {
    if !value.is_finite() || value < 0.0 {
        return "状态未知".into();
    }
    for unit in ["B", "KiB", "MiB", "GiB", "TiB", "PiB"] {
        if value < 1024.0 || unit == "PiB" {
            return if unit == "B" {
                format!("{value:.0} {unit}")
            } else {
                let number = format!("{value:.1}");
                format!("{} {unit}", number.strip_suffix(".0").unwrap_or(&number))
            };
        }
        value /= 1024.0;
    }
    unreachable!()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quantities_bound_precision_and_scale_large_totals() {
        assert_eq!(quantity(87.439345304), "87 B");
        assert_eq!(quantity(1539.182), "1.5 KiB");
        assert_eq!(quantity(2047.), "2 KiB");
        assert_eq!(quantity(1024_f64.powi(4)), "1 TiB");
        assert_eq!(quantity(f64::NAN), "状态未知");
    }
    #[test]
    fn rates_use_the_core_sample_and_reset_on_restart_gap_or_counter_rollback() {
        let at = Instant::now();
        let mut traffic = Traffic::default();
        let mut s = Snapshot {
            running: true,
            ..Default::default()
        };
        traffic.update(at, &s, false);
        s.application_upload_bytes = 300;
        s.application_download_bytes = 150;
        s.application_upload_rate = Some(111);
        s.application_download_rate = Some(42);
        traffic.update(at + Duration::from_millis(100), &s, true);
        assert!(traffic.samples.is_empty());
        traffic.update(at + Duration::from_secs(3), &s, true);
        assert_eq!(traffic.samples.back(), Some(&[111., 42.]));
        traffic.update(at + Duration::from_secs(4), &s, false);
        assert!(traffic.samples.is_empty());
        s.application_upload_rate = Some(0);
        s.application_download_rate = Some(0);
        traffic.update(at + Duration::from_secs(5), &s, true);
        assert_eq!(traffic.samples.back(), Some(&[0., 0.]));
        traffic.update(at + Duration::from_secs(30), &s, true);
        assert!(traffic.samples.is_empty());
        s.application_upload_bytes = 1;
        traffic.update(at + Duration::from_secs(31), &s, true);
        assert!(traffic.samples.is_empty());
    }
    #[test]
    fn idle_chart_stays_clean_and_last_activity_scrolls_off() {
        let at = Instant::now();
        let mut traffic = Traffic::default();
        let mut s = Snapshot {
            running: true,
            application_upload_rate: Some(0),
            application_download_rate: Some(0),
            ..Default::default()
        };
        let time = |i| at + Duration::from_secs(i);
        for i in 0..40 {
            assert!(!traffic.update(time(i), &s, i != 0));
        }
        s.application_download_bytes = 100;
        for i in 40..=72 {
            s.application_download_rate = Some(if i == 40 { 100 } else { 0 });
            assert!(traffic.update(time(i), &s, true));
        }
        assert!(!traffic.has_traffic());
        assert!(!traffic.update(time(73), &s, true));
        s.application_upload_bytes = 10;
        s.application_upload_rate = Some(10);
        assert!(traffic.update(time(74), &s, true));
        assert!(traffic.update(time(75), &s, false));
        s.application_upload_rate = Some(0);
        assert!(!traffic.update(time(76), &s, true));
    }
}
