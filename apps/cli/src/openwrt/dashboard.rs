//! Local process counters only. No DNS, probes or additional background task.
use super::super::Result;
use serde_json::{Value, json};
use std::path::Path;

fn process_stat(text: &str) -> Option<(u64, u64)> {
    // comm may contain spaces and parentheses; field 3 follows the last ')'.
    let fields: Vec<_> = text.rsplit_once(')')?.1.split_whitespace().collect();
    let user: u64 = fields.get(11)?.parse().ok()?;
    let system: u64 = fields.get(12)?.parse().ok()?;
    Some((user.checked_add(system)?, fields.get(19)?.parse().ok()?))
}
fn counters(state: &Path, proc: &Path, executable: &Path) -> Option<Value> {
    let child = super::read(&state.join("child"), 128).ok()?;
    let fields: Vec<_> = child.split_whitespace().collect();
    if fields.len() != 2 {
        return None;
    }
    let pid: u32 = fields[0].parse().ok()?;
    let birth: u64 = fields[1].parse().ok()?;
    if pid == 0 {
        return None;
    }
    let process = proc.join(pid.to_string());
    let stat = process_stat(&super::read(&process.join("stat"), 4096).ok()?)?;
    if stat.1 != birth || std::fs::read_link(process.join("exe")).ok()? != executable {
        return None;
    }
    let status = super::read(&process.join("status"), 16384).ok()?;
    let rss = status.lines().find_map(|line| {
        let mut fields = line.strip_prefix("VmRSS:")?.split_whitespace();
        let value: u64 = fields.next()?.parse().ok()?;
        (fields.next()? == "kB").then_some(value)
    })?;
    let cpu = super::read(&proc.join("stat"), 65536).ok()?;
    let first = cpu.lines().next()?.strip_prefix("cpu ")?;
    let ticks = first
        .split_whitespace()
        .take(8)
        .try_fold(0_u64, |sum, s| sum.checked_add(s.parse().ok()?))?;
    let cores = cpu
        .lines()
        .filter(|line| {
            line.strip_prefix("cpu")
                .and_then(|s| s.as_bytes().first())
                .is_some_and(u8::is_ascii_digit)
        })
        .count();
    if cores == 0
        || cores > 4096
        || process_stat(&super::read(&process.join("stat"), 4096).ok()?)?.1 != birth
        || super::read(&state.join("child"), 128).ok()? != child
    {
        return None;
    }
    Some(
        json!({"identity":format!("{pid}:{birth}"),"rss_bytes":rss.checked_mul(1024)?,
        "cpu_ticks":stat.0,"system_ticks":ticks,"cpu_count":cores}),
    )
}
pub(super) async fn print(endpoint: &str, state: &Path) -> Result<()> {
    let mut value = super::status::collect(endpoint, state, true).await;
    value["process"] = if value["core"]["running"] == true {
        counters(state, Path::new("/proc"), Path::new("/usr/bin/passgo")).unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    println!("{value}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn process_identity_and_counter_parsing_do_not_guess() {
        let mut fields = vec!["0"; 22];
        fields[0] = "S";
        fields[11] = "15";
        fields[12] = "7";
        fields[19] = "234";
        assert_eq!(
            process_stat(&format!("9 (name with ) spaces) {}", fields.join(" "))),
            Some((22, 234))
        );
        fields[11] = "18446744073709551615";
        assert_eq!(
            process_stat(&format!("9 (name) {}", fields.join(" "))),
            None
        );
        assert_eq!(process_stat("truncated"), None);
        assert!(
            counters(
                Path::new("/nonexistent-passgo-state"),
                Path::new("/proc"),
                Path::new("/usr/bin/passgo")
            )
            .is_none()
        );
    }
}
