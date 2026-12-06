//! Local control serialization cost. This does not measure forwarding or WAN performance.
use passgo_control::Command;
use passgo_core::{client::Client, config::ClientConfig};
use std::{sync::Arc, time::Instant};

#[tokio::main]
async fn main() {
    let config: ClientConfig = toml::from_str(
        r#"
listen=["127.0.0.1:0"]
[[nodes]]
name="measurement"
host="127.0.0.1"
port=443
server_name="localhost"
token_env="TOKEN"
"#,
    )
    .expect("fixture config");
    let client =
        Client::with_credentials(config, Arc::new(|_| Some("11".repeat(32)))).expect("local core");
    for (name, command) in [("snapshot", Command::Snapshot), ("health", Command::Health)] {
        let mut samples = Vec::with_capacity(10000);
        let mut bytes = 0;
        for _ in 0..10000 {
            let start = Instant::now();
            let response = client.command(command.clone()).await;
            bytes = std::hint::black_box(serde_json::to_vec(&response).expect("response")).len();
            samples.push(start.elapsed().as_nanos());
        }
        samples.sort_unstable();
        println!(
            "{}",
            serde_json::json!({"operation":name,"samples":samples.len(),"p50_ns":samples[5000],"p95_ns":samples[9500],"response_bytes":bytes,"network_io":false})
        );
    }
}
