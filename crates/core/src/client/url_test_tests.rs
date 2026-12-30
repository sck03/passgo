use super::*;

#[test]
fn denials_do_not_turn_into_an_unavailable_probe_path() {
    use passgo_transport::Error as Transport;
    for stage in ["PREPARE_FAILED", "HTTP_FAILED"] {
        for reason in [Reject::Denied, Reject::Auth, Reject::QueueLimit] {
            for error in [Error::Protocol(reason), Transport::Wire(reason).into()] {
                assert!(
                    matches!(Outcome::failure(&error, stage), Outcome::Terminal(r) if r == reason)
                );
            }
        }
        assert!(matches!(
            Outcome::failure(&Transport::Auth.into(), stage),
            Outcome::Terminal(Reject::Auth)
        ));
        assert!(
            matches!(Outcome::failure(&Transport::Connect.into(), stage), Outcome::Unavailable(reason) if reason == stage)
        );
    }
}

#[test]
fn ranking_preserves_the_current_path_only_inside_tolerance() {
    for (delay, expected) in [(149, "current"), (150, "current"), (151, "best")] {
        let mut candidates = [
            (Duration::from_millis(100), "best"),
            (Duration::from_millis(delay), "current"),
        ];
        rank(
            &mut candidates,
            |path| *path == "current",
            Duration::from_millis(50),
        );
        assert_eq!(candidates[0].1, expected);
    }
}

#[tokio::test(start_paused = true)]
async fn expired_samples_are_labelled_without_traversing_the_network() {
    let measurements = Measurements::default();
    let config = UrlTestConfig {
        url: "http://127.0.0.1/"
            .to_string()
            .try_into()
            .expect("fixture URL"),
        interval_secs: 180,
        tolerance_ms: 50,
    };
    measurements.samples.lock().await.insert(
        ("node".into(), Protocol::Mosaic, Carrier::H3),
        Arc::new(Mutex::new(Sample {
            value: Some((
                tokio::time::Instant::now(),
                Outcome::Measured(Duration::from_millis(42)),
            )),
            source: Source::Explicit,
        })),
    );
    assert!(measurements.snapshot(&config).samples[0].fresh);
    tokio::time::advance(Duration::from_secs(config.interval_secs)).await;
    let view = measurements.snapshot(&config);
    assert!(!view.samples[0].fresh);
    assert_eq!(view.samples[0].delay_ms, Some(42));
}

#[tokio::test]
async fn summary_is_bounded_without_eviction_or_sampling() {
    let measurements = Measurements::default();
    {
        let mut samples = measurements.samples.lock().await;
        for n in 0..16 {
            for p in Protocol::ALL {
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
    assert_eq!(view.total, 32 * Protocol::ALL.len());
    assert_eq!(view.samples.len(), passgo_control::URL_TEST_VIEW_LIMIT);
    assert!(
        view.samples
            .iter()
            .all(|s| s.age_ms.is_none() && s.delay_ms.is_none())
    );
    assert_eq!(view.samples[0].node, "node-00");
    assert_eq!(view.samples[0].protocol, "Anchor");
    let samples = measurements.samples.lock().await;
    assert_eq!(samples.len(), view.total);
    assert!(
        samples
            .values()
            .all(|sample| sample.try_lock().expect("unlocked").value.is_none())
    );
}
