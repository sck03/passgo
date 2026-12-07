use super::*;
#[tokio::test]
async fn summary_is_bounded_without_eviction_or_sampling() {
    let measurements = Measurements::default();
    {
        let mut samples = measurements.samples.lock().await;
        for n in 0..16 {
            for p in [Protocol::Anchor, Protocol::Quota, Protocol::Folio] {
                for c in [Carrier::H2, Carrier::H3] {
                    samples.insert(
                        (format!("node-{n:02}"), p, c),
                        Arc::new(Mutex::new(Sample::default())),
                    );
                }
            }
        }
    }
    let config = UrlTestConfig {
        url: "http://127.0.0.1/"
            .to_string()
            .try_into()
            .expect("fixture URL"),
        interval_secs: 180,
        tolerance_ms: 50,
    };
    let view = measurements.snapshot(&config);
    assert_eq!(view.total, 96);
    assert_eq!(view.samples.len(), passgo_control::URL_TEST_VIEW_LIMIT);
    assert!(
        view.samples
            .iter()
            .all(|s| s.age_ms.is_none() && s.delay_ms.is_none())
    );
    assert_eq!(view.samples[0].node, "node-00");
    assert_eq!(view.samples[0].protocol, "Anchor");
    let samples = measurements.samples.lock().await;
    assert_eq!(samples.len(), 96);
    assert!(
        samples
            .values()
            .all(|sample| sample.try_lock().expect("unlocked").value.is_none())
    );
}
