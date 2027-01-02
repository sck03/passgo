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
                    flow_page: None,
                    snapshot: None,
                    error: None,
                    probe: None,
                    health: Some(HealthView {
                        active_flows: 0,
                        application_upload_bytes: 0,
                        application_download_bytes: 0,
                        application_upload_rate: None,
                        application_download_rate: None,
                        saved_file_matches: None,
                        sequence: 1,
                        network_generation: 1,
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
        #[cfg(unix)]
        let directory = crate::scratch::Scratch::new();
        #[cfg(unix)]
        let endpoint = directory
            .path()
            .join("control.sock")
            .to_string_lossy()
            .into_owned();
        #[cfg(windows)]
        let endpoint = format!(r"\\.\pipe\passgo-health-{}-{replaced}", std::process::id());
        let server_endpoint = endpoint.clone();
        let server = tokio::spawn(async move { ipc::serve(&server_endpoint, handler).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!server.is_finished(), "IPC fixture failed to bind");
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
    }
}
