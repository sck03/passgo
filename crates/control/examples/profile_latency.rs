//! Reproducible CPU-only editor measurement; no network, files or IPC runtime.
use passgo_control::profile::rules::{self, Kind};
use serde_json::json;
fn main() {
    let document = json!({"name":"fixture","action":"proxy","match":{"all":[{"domain_suffix":["example.invalid"]},{"not":{"port":[80]}}]}});
    let mut micros = Vec::with_capacity(10000);
    for _ in 0..10000 {
        let start = std::time::Instant::now();
        let result = rules::present(Kind::Route, document.clone(), vec![], None).expect("draft");
        std::hint::black_box(result);
        micros.push(start.elapsed().as_nanos());
    }
    micros.sort_unstable();
    println!(
        "{}",
        json!({"kind":"pure_draft","iterations":micros.len(),"p50_ns":micros[5000],"p95_ns":micros[9500],"p99_ns":micros[9900],"child_processes":0,"network_requests":0})
    );
}
