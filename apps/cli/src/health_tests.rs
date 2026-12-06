use super::*;
use passgo_control::{HealthView, Response};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[tokio::test]
async fn monitor_exits_on_stopped_or_replaced_core() {
    for replaced in [false, true] {
        let count = Arc::new(AtomicUsize::new(0));
        let calls = count.clone();
        let handler: ipc::Handler = Arc::new(move |request| {
            assert!(matches!(request.command, Command::Health));
            let first = calls.fetch_add(1, Ordering::Relaxed) == 0;
            Box::pin(async move {
                Response {
                    version: VERSION,
                    snapshot: None,
                    error: None,
                    probe: None,
                    health: Some(HealthView {
                        instance: if first || !replaced {
                            "original"
                        } else {
                            "replacement"
                        }
                        .into(),
                        generation: 1,
                        running: first || replaced,
                    }),
                }
            })
        });
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.local/tests");
        std::fs::create_dir_all(&root).expect("fixture directory");
        let endpoint = if cfg!(windows) {
            format!(r"\\.\pipe\passgo-health-{}-{replaced}", std::process::id())
        } else {
            root.join(format!("health-{}-{replaced}.sock", std::process::id()))
                .to_string_lossy()
                .into_owned()
        };
        let server_endpoint = endpoint.clone();
        let server = tokio::spawn(async move { ipc::serve(&server_endpoint, handler).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        let error = tokio::time::timeout(Duration::from_secs(5), monitor(&endpoint, true))
            .await
            .expect("bounded detection")
            .expect_err("terminal health");
        assert_eq!(count.load(Ordering::Relaxed), 2);
        assert_eq!(
            error.to_string(),
            if replaced {
                "core instance changed"
            } else {
                "core is stopped"
            }
        );
        server.abort();
        let _ = server.await;
        if !cfg!(windows) {
            let _ = std::fs::remove_file(endpoint);
        }
    }
}
