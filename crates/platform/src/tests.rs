use super::*;
#[test]
fn shared_control_metadata_and_reply_validation_need_no_runtime_or_engine() {
    let name = b"flow_page";
    assert_eq!(unsafe { pg_control_kind(name.as_ptr(), name.len()) }, 1);
    let request = serde_json::to_vec(&Request {
        version: VERSION,
        command: Command::Snapshot,
    })
    .expect("request");
    let valid = serde_json::to_vec(&Response::ok(passgo_control::Snapshot {
        instance: "instance".into(),
        generation: 1,
        ..Default::default()
    }))
    .expect("reply");
    let mut message = [0u8; 256];
    assert_eq!(
        unsafe {
            pg_control_validate(
                request.as_ptr(),
                request.len(),
                valid.as_ptr(),
                valid.len(),
                message.as_mut_ptr(),
                message.len(),
            )
        },
        0
    );
    let invalid = serde_json::to_vec(&serde_json::json!({
        "version": VERSION - 1,
        "snapshot": null,
        "error": "CONFLICT"
    }))
    .expect("incompatible reply");
    let n = unsafe {
        pg_control_validate(
            request.as_ptr(),
            request.len(),
            invalid.as_ptr(),
            invalid.len(),
            message.as_mut_ptr(),
            message.len(),
        )
    };
    assert!(n > 0);
    assert_eq!(&message[..n as usize], "控制接口版本不兼容".as_bytes());
}
static LIFECYCLE: Mutex<()> = Mutex::new(());

#[test]
fn lifecycle_diagnostics_survive_failed_start_without_exposing_input_or_os_text() {
    let _serial = LIFECYCLE.lock().expect("lifecycle fixture");
    let attempt = pg_lifecycle_begin();
    assert!(attempt > 0);
    let private = b"private-host-token-path";
    assert_eq!(
        unsafe {
            pg_start(
                attempt,
                std::ptr::null(),
                1,
                private.as_ptr(),
                private.len(),
            )
        },
        -1
    );
    diagnostics::failure(
        attempt,
        6,
        &std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "private-host-token-path",
        )
        .into(),
    );
    assert_eq!(pg_lifecycle_record(attempt, u32::MAX, 0), ERROR);
    assert_eq!(pg_lifecycle_record(0, 24, 0), ERROR);
    let mut buffer = vec![0; diagnostics::CAPACITY];
    assert_eq!(
        unsafe { pg_lifecycle_diagnostics(buffer.as_mut_ptr(), buffer.len() - 1) },
        TOO_SMALL
    );
    assert_eq!(
        unsafe { pg_lifecycle_diagnostics(std::ptr::null_mut(), buffer.len()) },
        ERROR
    );
    let size = unsafe { pg_lifecycle_diagnostics(buffer.as_mut_ptr(), buffer.len()) };
    assert!(size > 0);
    let data = &buffer[..size as usize];
    assert!(!String::from_utf8_lossy(data).contains("private-host-token-path"));
    let value: serde_json::Value = serde_json::from_slice(data).expect("lifecycle diagnostics");
    let events = value["records"].as_array().expect("events");
    assert!(
        events
            .iter()
            .any(|row| row["attempt"] == attempt && row["code"] == "INPUT_INVALID")
    );
    assert!(
        events
            .iter()
            .any(|row| row["attempt"] == attempt && row["reason"] == "PERMISSION_DENIED")
    );
}

#[test]
fn profile_download_succeeds_through_the_bounded_abi_and_tls_verifier() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let _serial = LIFECYCLE.lock().expect("lifecycle fixture");
    let certificate =
        rcgen::generate_simple_self_signed(vec!["localhost".into()]).expect("certificate");
    let pem = certificate.cert.pem();
    let pin = passgo_transport::tls::certificate_pin(pem.as_bytes()).expect("pin");
    let tls = passgo_transport::tls::server(
        pem.as_bytes(),
        certificate.signing_key.serialize_pem().as_bytes(),
        b"http/1.1",
    )
    .expect("TLS");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
    let address = listener.local_addr().expect("address");
    listener.set_nonblocking(true).expect("async listener");
    let serving = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(10), async {
                let listener = tokio::net::TcpListener::from_std(listener).expect("listener");
                let (socket, _) = listener.accept().await.expect("accept");
                let mut socket = tokio_rustls::TlsAcceptor::from(tls).accept(socket).await.expect("TLS handshake");
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    request.push(socket.read_u8().await.expect("header"));
                    assert!(request.len() <= 8192);
                }
                assert!(request.starts_with(b"GET /profile HTTP/1.1\r\n"));
                let body = b"listen: [127.0.0.1:1080]\nproxies:\n- name: fixture\n  host: 127.0.0.1\n  port: 443\n  server-name: localhost\n";
                socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",body.len()).as_bytes()).await.expect("headers");
                socket.write_all(body).await.expect("profile");
                socket.shutdown().await.expect("finish");
            }).await.expect("bounded serving");
        });
    });
    let url = format!(
        "https://localhost:{}/profile#pin-sha256={pin}",
        address.port()
    );
    let mut output = vec![0; 1048576];
    let size = unsafe {
        profile::pg_fetch_profile(url.as_ptr(), url.len(), output.as_mut_ptr(), output.len())
    };
    serving.join().expect("HTTPS peer");
    assert!(size > 0, "valid profile download failed: {size}");
    let downloaded =
        passgo_core::config::document::decode(&output[..size as usize]).expect("downloaded config");
    assert_eq!(downloaded.nodes[0].name, "fixture");
    assert_eq!(
        downloaded.profile_source.expect("remembered source").url,
        url
    );
    assert_eq!(
        unsafe { copy(&vec![7; 70000], output.as_mut_ptr(), output.len()) },
        70000
    );
    assert_eq!(unsafe { copy(&[1, 2], output.as_mut_ptr(), 1) }, TOO_SMALL);
}
#[test]
fn stale_memory_pressure_callbacks_cannot_target_a_replacement_engine() {
    assert_eq!(pg_memory_pressure(u64::MAX, 2), ERROR);
    assert_eq!(pg_memory_pressure(0, 0), ERROR);
}

#[test]
fn profile_qr_bounds_reject_before_reading_oversized_frames() {
    let image = vec![255u8; 64 * 64];
    let mut output = vec![0u8; 4096];
    unsafe {
        assert_eq!(
            profile::pg_decode_qr(
                image.as_ptr(),
                image.len(),
                64,
                64,
                output.as_mut_ptr(),
                output.len()
            ),
            0
        );
        assert_eq!(
            profile::pg_decode_qr(
                image.as_ptr(),
                4194304,
                2048,
                2048,
                output.as_mut_ptr(),
                output.len()
            ),
            ERROR
        );
        assert_eq!(
            profile::pg_decode_qr(
                image.as_ptr(),
                image.len(),
                63,
                64,
                output.as_mut_ptr(),
                output.len()
            ),
            ERROR
        );
        assert_eq!(
            profile::pg_decode_qr(image.as_ptr(), image.len(), 64, 64, output.as_mut_ptr(), 1),
            ERROR
        );
    }
}

#[test]
fn lifecycle_bounds_credentials_stale_handles_and_cancelled_reads() {
    let _serial = LIFECYCLE.lock().expect("lifecycle fixture");
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.local/tests/platform");
    std::fs::create_dir_all(&root).expect("platform test");
    let path = root.join("client.toml");
    let occupied = std::net::TcpListener::bind("127.0.0.1:0").expect("occupied listener");
    let address = occupied.local_addr().expect("address");
    std::fs::write(
        &path,
        r#"
listen = ["127.0.0.1:0"]
[[nodes]]
name = "fixture"
host = "127.0.0.1"
port = 443
server_name = "localhost"
token_env = "TOKEN"
[dns]
listen = "127.0.0.1:1053"
direct_resolver = "127.0.0.1:5353"
proxy_resolver = "127.0.0.1:5353"
[tun]
name = "passgo"
ipv4 = "198.19.255.1/30"
ipv6 = "fd00:7061:7373::1/126"
dns_hijack = true
"#
        .replace("127.0.0.1:0", &address.to_string()),
    )
    .expect("platform test");
    let path = path.to_str().expect("platform test").as_bytes();
    let credentials =
        serde_json::to_vec(&serde_json::json!({"TOKEN": "ab".repeat(32)})).expect("platform test");
    unsafe {
        assert_eq!(
            pg_start(
                pg_lifecycle_begin(),
                std::ptr::null(),
                1,
                credentials.as_ptr(),
                credentials.len()
            ),
            -1
        );
        assert_eq!(
            pg_start(
                pg_lifecycle_begin(),
                path.as_ptr(),
                path.len(),
                b"{}".as_ptr(),
                2
            ),
            -1
        );
        assert_eq!(
            pg_start(
                pg_lifecycle_begin(),
                path.as_ptr(),
                path.len(),
                credentials.as_ptr(),
                credentials.len()
            ),
            -1
        );
        drop(occupied);
        let id = pg_start(
            pg_lifecycle_begin(),
            path.as_ptr(),
            path.len(),
            credentials.as_ptr(),
            credentials.len(),
        );
        assert!(id > 0);
        {
            use std::io::{Read, Write};
            let mut socket = std::net::TcpStream::connect(address).expect("mobile SOCKS listener");
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .expect("timeout");
            socket.write_all(&[5, 1, 0]).expect("greeting");
            let mut reply = [0; 2];
            socket.read_exact(&mut reply).expect("SOCKS response");
            assert_eq!(reply, [5, 0]);
        }
        let id = id as u64;
        assert_eq!(
            pg_start(
                pg_lifecycle_begin(),
                path.as_ptr(),
                path.len(),
                credentials.as_ptr(),
                credentials.len()
            ),
            -2
        );
        let mut out = vec![0; MAX_MESSAGE];
        let size = pg_settings(id, out.as_mut_ptr(), out.len());
        assert!(size > 0);
        let settings: serde_json::Value =
            serde_json::from_slice(&out[..size as usize]).expect("settings");
        assert_eq!(settings["dns6"], "fd00:7061:7373::2");
        assert_eq!(pg_input_batch(id, out.as_ptr(), 9001), ERROR);
        assert_eq!(pg_input_batch(id, std::ptr::null(), 1), ERROR);
        assert_eq!(pg_output_batch(id, out.as_mut_ptr(), 2), TOO_SMALL);
        let snapshot = serde_json::to_vec(&Request {
            version: VERSION,
            command: Command::Snapshot,
        })
        .expect("snapshot request");
        let n = pg_command(
            id,
            snapshot.as_ptr(),
            snapshot.len(),
            out.as_mut_ptr(),
            out.len(),
        );
        assert!(n > 0, "snapshot command failed: {n}");
        let response: Response = serde_json::from_slice(&out[..n as usize]).expect("platform test");
        assert!(response.snapshot.expect("platform test").running);
        assert!(!String::from_utf8_lossy(&out[..n as usize]).contains(&"ab".repeat(32)));
        assert_eq!(pg_network_changed(id), 0);
        let network = pg_command(
            id,
            snapshot.as_ptr(),
            snapshot.len(),
            out.as_mut_ptr(),
            out.len(),
        );
        assert!(network > 0, "network snapshot command failed: {network}");
        let response: Response =
            serde_json::from_slice(&out[..network as usize]).expect("platform test");
        let state = response.snapshot.expect("platform test");
        assert_eq!(state.generation, 1);
        assert_eq!(state.network_generation, 2);
        let read = std::thread::spawn(move || {
            let mut output = [0; MAX_MESSAGE];
            pg_output_batch(id, output.as_mut_ptr(), output.len())
        });
        assert_eq!(pg_stop(id), 0);
        assert!(std::net::TcpStream::connect_timeout(&address, Duration::from_secs(1)).is_err());
        assert_eq!(read.join().expect("platform test"), -1);
        assert_eq!(pg_stop(id), -1);
        let next = pg_start(
            pg_lifecycle_begin(),
            path.as_ptr(),
            path.len(),
            credentials.as_ptr(),
            credentials.len(),
        );
        assert!(next > id as i64);
        assert_eq!(pg_input_batch(id, out.as_ptr(), 40), -1);
        // Simulate an ABI caller descheduled beyond the bounded stop wait.
        let held = engine(next as u64).expect("in-flight ABI call");
        assert_eq!(stop(next as u64, Duration::ZERO), BUSY);
        assert!(engine(next as u64).is_none());
        assert_eq!(pg_settings(next as u64, out.as_mut_ptr(), out.len()), ERROR);
        assert_eq!(
            pg_start(
                pg_lifecycle_begin(),
                path.as_ptr(),
                path.len(),
                credentials.as_ptr(),
                credentials.len()
            ),
            BUSY as i64
        );
        drop(held);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            if lifecycle::idle() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "stop did not reap the old runtime"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let profile_path = root.join("client.toml");
        let mut config = passgo_core::config::ClientConfig::load(&profile_path).expect("profile");
        config.nodes[0].token = Some("ab".repeat(32));
        std::fs::write(
            &profile_path,
            passgo_core::config::document::encode_for_path(&profile_path, &config)
                .expect("profile"),
        )
        .expect("profile");
        let final_id = pg_start(
            pg_lifecycle_begin(),
            path.as_ptr(),
            path.len(),
            b"{}".as_ptr(),
            2,
        );
        assert!(final_id > next);
        let n = pg_command(
            final_id as u64,
            snapshot.as_ptr(),
            snapshot.len(),
            out.as_mut_ptr(),
            out.len(),
        );
        assert!(n > 0);
        assert!(!String::from_utf8_lossy(&out[..n as usize]).contains(&"ab".repeat(32)));
        assert_eq!(pg_stop(next as u64), ERROR);
        assert_eq!(pg_stop(final_id as u64), 0);
        let mut diagnostics = vec![0; diagnostics::CAPACITY];
        let size = pg_lifecycle_diagnostics(diagnostics.as_mut_ptr(), diagnostics.len());
        assert!(size > 0);
        let value: serde_json::Value =
            serde_json::from_slice(&diagnostics[..size as usize]).expect("stopped diagnostics");
        assert_eq!(
            value["records"]
                .as_array()
                .expect("events")
                .last()
                .expect("stop event")["code"],
            "STOPPED"
        );
        assert!(!String::from_utf8_lossy(&diagnostics[..size as usize]).contains(&"ab".repeat(32)));
    }
}
