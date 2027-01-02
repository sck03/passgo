#![allow(clippy::unwrap_used)]
use super::*;
#[test]
fn upgrade_rechecks_previous_install_and_pending_editor_before_switching() {
    let fixture = Fixture::new();
    fixture.manager.install(&fixture.package('a')).unwrap();
    let manager = &fixture.manager;
    let previous = files::pointer(&manager.base.join("current"))
        .unwrap()
        .unwrap();
    upgrade::check_previous(manager, &previous).unwrap();
    assert!(upgrade::check_previous(manager, &"b".repeat(40)).is_err());
    fixture.profile();
    manager.draft(false).unwrap();
    assert!(upgrade::check_previous(manager, &previous).is_err());
    assert_eq!(
        files::pointer(&manager.base.join("current")).unwrap(),
        Some(previous)
    );
}
#[test]
fn transaction_releases_prompt_time_and_rejects_changed_draft_and_revision() {
    let fixture = Fixture::new();
    fixture.manager.install(&fixture.package('a')).unwrap();
    let manager = &fixture.manager;
    fixture.profile();
    let before = manager.revision().unwrap();
    let lock = manager.begin(&before).unwrap();
    assert!(manager.lock().is_err());
    let draft = manager.draft(false).unwrap();
    drop(lock);
    assert!(manager.begin(&before).is_err());
    let observed = manager.revision().unwrap();
    let editor = manager.draft_lock().unwrap();
    assert!(manager.lock().is_ok());
    assert!(manager.discard().is_err());
    assert!(manager.save().is_err());
    drop(editor);
    fs::write(draft.join("server.toml"), "changed externally").unwrap();
    assert!(manager.begin(&observed).is_err());
    let candidate = manager.revision().unwrap();
    let lock = manager.begin(&candidate).unwrap();
    manager.discard().unwrap();
    drop(lock);
    let active = manager.revision().unwrap();
    files::atomic(
        &manager.config.join("current"),
        "c".repeat(32).as_bytes(),
        0o640,
    )
    .unwrap();
    assert!(manager.begin(&active).is_err());
}

#[test]
fn stop_and_boot_policy_are_distinct_and_read_back() {
    let fixture = Fixture::new();
    fixture.manager.install(&fixture.package('a')).unwrap();
    fixture.events.lock().unwrap().clear();
    fixture.active.store(true, Ordering::SeqCst);
    fixture.manager.stop().unwrap();
    assert!(!fixture.active.load(Ordering::SeqCst));
    assert!(
        !fixture
            .events
            .lock()
            .unwrap()
            .iter()
            .any(|line| line.contains("disable"))
    );
    assert!(fixture.manager.autostart(true).is_err());
    fixture
        .systemd
        .lock()
        .unwrap()
        .insert("UnitFileState".into(), "enabled".into());
    fixture.manager.autostart(true).unwrap();
    assert!(!fixture.active.load(Ordering::SeqCst));
    assert!(
        !fixture
            .events
            .lock()
            .unwrap()
            .iter()
            .any(|line| line.starts_with("systemctl start"))
    );
}

#[test]
fn post_commit_failure_does_not_report_a_retained_draft_or_unsaved_revision() {
    use passgo_core::route::{catalogs, release::Publication};

    let fixture = Fixture::new();
    fixture.manager.install(&fixture.package('a')).unwrap();
    let manager = &fixture.manager;
    let original = fixture.profile();
    let draft = manager.draft(false).unwrap();
    let path = draft.join("server.toml");
    let mut config: passgo_core::config::ServerConfig =
        toml::from_str(&files::text(&path, 1024 * 1024).unwrap()).unwrap();
    config.egress.rule_cache = Some(manager.data.join("rules"));
    settings::write_candidate(&path, &config).unwrap();
    // Missing data would fail the preflight before reaching the post-commit fault.
    assert!(Manager::check(&draft).is_err());
    catalogs::prepare(
        &manager.data.join("rules"),
        include_bytes!("../../../../assets/rules/sites.pgr"),
        include_bytes!("../../../../assets/rules/ip.pgr"),
    )
    .unwrap()
    .with_publication(Publication {
        tag: "post-commit-test".into(),
        published_at: acme::now().unwrap(),
    })
    .unwrap()
    .commit()
    .unwrap();
    Manager::check(&draft).unwrap();
    fixture
        .systemd
        .lock()
        .unwrap()
        .insert("MainPID".into(), "unavailable".into());
    let error = manager.save().unwrap_err().to_string();
    assert!(
        error.contains("配置已保存") && error.contains("草稿已清理"),
        "{error}"
    );
    assert!(!draft.exists());
    let current = manager.active().unwrap().unwrap();
    assert_ne!(current, original);
    files::verify(&current).unwrap();
    files::verify(&original).unwrap();
}

#[test]
fn startup_hint_uses_the_current_attempt_and_the_last_core_error() {
    let platform = service::Platform {
        runner: Box::new(|command, _| {
            let args: Vec<_> = command
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            assert!(args.contains(&format!("_SYSTEMD_INVOCATION_ID={}", "a".repeat(32))));
            Ok(Output {
                status: ExitStatus::from_raw(0),
                stdout: format!(
                    "passgo: {}\npassgo: {} reason=io kind=PermissionDenied os_code=13\n",
                    crate::daemon::SERVER_STARTUP_HINTS[0],
                    crate::daemon::SERVER_STARTUP_HINTS[1]
                )
                .into_bytes(),
                stderr: Vec::new(),
            })
        }),
    };
    assert!(
        service::failure_hint(&platform, &BTreeMap::new())
            .unwrap()
            .is_none()
    );
    let state = BTreeMap::from([("InvocationID".into(), "a".repeat(32))]);
    assert_eq!(
        service::failure_hint(&platform, &state).unwrap().as_deref(),
        Some(crate::daemon::SERVER_STARTUP_HINTS[1])
    );
}
#[test]
#[ignore = "explicit VPS terminal and official rule-download acceptance"]
fn isolated_terminal_wizard_and_menu() {
    let fixture = Fixture::new();
    fixture.manager.install(&fixture.package('a')).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(fixture.manager.update_rules()).unwrap();
    runtime.block_on(configure(&fixture.manager)).unwrap();
    let profile = fixture
        .manager
        .active()
        .unwrap()
        .expect("lowercase yes must save");
    assert!(!fixture.manager.config.join("draft").exists());
    Manager::check(&profile).unwrap();
    let text = connection::Saved::load(&profile).unwrap().basic().unwrap();
    let mut config = passgo_core::config::document::decode(text.as_bytes()).unwrap();
    config.validate().unwrap();
    // Independent loopback peer uses the same saved identity and certificate.
    // Its explicit private exception is fixture-only; saved egress policy is unchanged.
    let mut server = passgo_core::config::ServerConfig::load(&profile.join("server.toml")).unwrap();
    server.egress.allow_private = vec!["127.0.0.0/8".parse().unwrap()];
    let token = files::text(&profile.join("device-token.hex"), 64).unwrap();
    runtime.block_on(async {
        let running = passgo_core::server::Server::start(server).await.unwrap();
        config.nodes[0].host = "127.0.0.1".into();
        for carrier in [passgo_transport::Carrier::H2, passgo_transport::Carrier::H3] {
            for protocol in passgo_protocol::Protocol::ALL {
                config.carriers = vec![carrier];
                config.protocols = vec![protocol];
                let token = token.clone();
                let client = passgo_core::client::Client::with_credentials(
                    config.clone(),
                    Arc::new(move |_| Some(token.clone())),
                )
                .unwrap();
                let socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
                let address = socket.local_addr().unwrap();
                let mut tunnel = client
                    .open_udp(
                        passgo_protocol::Target::new(address.ip().to_string(), address.port())
                            .unwrap(),
                        passgo_core::client::FlowOptions::udp(false),
                    )
                    .await
                    .unwrap();
                tunnel
                    .send(bytes::Bytes::from_static(b"verified-inline-trust"))
                    .await
                    .unwrap();
                let mut bytes = [0; 64];
                let (count, peer) = tokio::time::timeout(
                    std::time::Duration::from_secs(3),
                    socket.recv_from(&mut bytes),
                )
                .await
                .unwrap()
                .unwrap();
                assert_eq!(&bytes[..count], b"verified-inline-trust");
                socket.send_to(&bytes[..count], peer).await.unwrap();
                assert_eq!(
                    tunnel.recv().await.unwrap(),
                    bytes::Bytes::from_static(b"verified-inline-trust")
                );
                tunnel.close().await;
            }
        }
        running.shutdown().await;
    });
    runtime.block_on(menu(&fixture.manager)).unwrap();
}
#[test]
fn dns_hook_failure_retains_durable_cleanup_intent() {
    let mut fixture = Fixture::new();
    fixture.manager.install(&fixture.package('a')).unwrap();
    let executable = fixture.root.path().join("dns-hook");
    fs::write(&executable, "fixture hook").unwrap();
    let settings = acme_dns::Settings::Hook { executable };
    let previous = std::mem::replace(
        &mut fixture.manager.platform.runner,
        Box::new(|_, _| Err("simulated hook interruption".into())),
    );
    let runtime = tokio::runtime::Runtime::new().unwrap();
    assert!(
        runtime
            .block_on(acme_dns::present(
                &fixture.manager,
                &settings,
                "test.invalid",
                "proof".into()
            ))
            .is_err()
    );
    let pending = fixture.manager.config.join("acme/pending-dns.json");
    assert!(pending.exists());
    fixture.manager.platform.runner = previous;
    runtime
        .block_on(acme_dns::cleanup(&fixture.manager))
        .unwrap();
    assert!(!pending.exists());
    assert!(
        fixture
            .events
            .lock()
            .unwrap()
            .iter()
            .any(|event| event.contains("cleanup _acme-challenge.test.invalid proof"))
    );
}
#[test]
fn certificate_timer_owns_only_its_two_units_and_fresh_renewal_is_idle() {
    let fixture = Fixture::new();
    fixture.manager.install(&fixture.package('a')).unwrap();
    let profile = fixture.profile();
    connection::write(
        &profile,
        &connection::Settings {
            template: Default::default(),
            host: "localhost.invalid".into(),
            server_name: "localhost.invalid".into(),
            private_ca: false,
            issued_at: acme::now().unwrap(),
            acme: Some(acme::Settings {
                email: "test@example.invalid".into(),
                webroot: None,
                dns: None,
            }),
        },
    )
    .unwrap();
    files::manifest(&profile).unwrap();
    certificate_timer(&fixture.manager).unwrap();
    let before = fixture.events.lock().unwrap().len();
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(renew_certificate(&fixture.manager))
        .unwrap();
    assert_eq!(fixture.events.lock().unwrap().len(), before);
    let timer = fixture
        .manager
        .unit
        .with_file_name("passgo-certificate.timer");
    fs::write(&timer, "foreign timer").unwrap();
    assert!(certificate_timer(&fixture.manager).is_err());
    assert!(remove_certificate_timer(&fixture.manager).is_err());
    assert_eq!(fs::read_to_string(timer).unwrap(), "foreign timer");
}
#[test]
fn confirmation_accepts_case_and_reports_only_matching_words() {
    for input in ["YES", "yes", "Yes", " yes "] {
        assert!(confirmation(input, "YES"));
    }
    for input in ["", "y", "no", "yes please"] {
        assert!(!confirmation(input, "YES"));
    }
    assert!(confirmation("save", "SAVE"));
}
#[test]
fn client_export_contains_public_inline_trust_and_preserves_device_secrets() {
    let fixture = Fixture::new();
    fixture.manager.install(&fixture.package('a')).unwrap();
    let profile = fixture.profile();
    connection::write(
        &profile,
        &connection::Settings {
            template: Default::default(),
            host: "localhost".into(),
            server_name: "localhost".into(),
            private_ca: true,
            issued_at: 1,
            acme: None,
        },
    )
    .unwrap();
    let token = files::text(&profile.join("device-token.hex"), 64).unwrap();
    let key = files::text(&profile.join("server-key.pem"), 16384).unwrap();
    let text = connection::Saved::load(&profile).unwrap().basic().unwrap();
    let config = passgo_core::config::document::decode(text.as_bytes()).unwrap();
    config.validate().unwrap();
    assert!(config.nodes[0].ca_file.is_none());
    assert!(
        config.nodes[0]
            .ca_pem
            .as_ref()
            .unwrap()
            .contains("BEGIN CERTIFICATE")
    );
    assert!(!text.contains(&token));
    assert!(!text.contains(&key));
    assert!(!text.contains("PRIVATE KEY"));
    files::atomic(
        &profile.join("device-token.hex"),
        "42".repeat(32).as_bytes(),
        0o600,
    )
    .unwrap();
    assert!(connection::Saved::load(&profile).is_err());
    assert!(subscription::verified_profiles(&profile, false).is_err());
}

#[test]
fn first_install_document_preserves_the_registry_plan_and_device_identity() {
    let fixture = Fixture::new();
    fixture.manager.install(&fixture.package('a')).unwrap();
    let profile = fixture.profile();
    let previous = passgo_core::config::ServerConfig::load(&profile.join("server.toml")).unwrap();
    let device = files::text(&profile.join("device.toml"), 4096).unwrap();
    for dual in [false, true] {
        let plan = listener_plan::initial(listener_plan::DEFAULT_FIRST_PORT, dual).unwrap();
        let document = plan
            .render(&device, &fixture.manager.data.join("rules"))
            .unwrap();
        let config: passgo_core::config::ServerConfig = toml::from_str(&document).unwrap();
        config.validate().unwrap();
        assert_eq!(config.listen, plan.listen);
        assert_eq!(config.protocol_ports, plan.protocol_ports);
        assert_eq!(config.protocols, previous.protocols);
        assert_eq!(config.devices[0].id, previous.devices[0].id);
        assert_eq!(
            config.devices[0].token_sha256,
            previous.devices[0].token_sha256
        );
        assert_eq!(
            config.resources.congestion,
            passgo_transport::Congestion::Bbr
        );
        assert_eq!(
            config.egress.rule_cache,
            Some(fixture.manager.data.join("rules"))
        );
    }
}

#[test]
fn portable_subscription_templates_include_credentials_only_in_full_profiles() {
    let fixture = Fixture::new();
    fixture.manager.install(&fixture.package('a')).unwrap();
    fixture.profile();
    let profile = fixture.manager.active().unwrap().unwrap();
    connection::write(
        &profile,
        &connection::Settings {
            template: Default::default(),
            host: "192.0.2.1".into(),
            server_name: "localhost".into(),
            private_ca: true,
            issued_at: 0,
            acme: None,
        },
    )
    .unwrap();
    let mut server = passgo_core::config::ServerConfig::load(&profile.join("server.toml")).unwrap();
    let plan = listener_plan::initial(listener_plan::DEFAULT_FIRST_PORT, true).unwrap();
    server.listen = plan.listen;
    server.protocol_ports = plan.protocol_ports;
    server.validate().unwrap();
    let settings = connection::read(&profile).unwrap().unwrap();
    let token = files::text(&profile.join("device-token.hex"), 64).unwrap();
    let templates = subscription::templates(&server, &settings, None, &token).unwrap();
    assert_eq!(templates.len(), passgo_core::subscription::TEMPLATES.len());
    for name in passgo_core::subscription::TEMPLATES {
        let yaml = &templates[name];
        assert!(!yaml.contains("PRIVATE KEY"));
        if name == "nodes.yaml" {
            let nodes = passgo_core::config::document::nodes(yaml.as_bytes()).unwrap();
            assert_eq!(nodes[0].protocol_ports, server.protocol_ports);
            assert!(nodes[0].ports.is_empty());
            assert!(nodes[0].port_strategy == passgo_core::config::PortStrategy::Random);
            assert!(!yaml.contains(&token));
            assert!(!yaml.contains("ca-pem"));
            assert!(!yaml.contains("token-env:"));
            assert!(!yaml.contains("token:"));
            assert!(!yaml.contains("ca-file:"));
            assert!(!yaml.contains("routing:"));
            assert!(!yaml.contains("proxy-groups:"));
            assert!(!yaml.contains("rules:"));
            assert!(!yaml.contains("fake-ip-store"));
            continue;
        }
        let path = fixture.root.path().join(name);
        files::atomic(&path, yaml.as_bytes(), 0o600).unwrap();
        let config = passgo_core::config::ClientConfig::load(&path).unwrap();
        assert_eq!(config.nodes[0].token.as_deref(), Some(token.as_str()));
        assert_eq!(config.upload_bytes_per_second, 0);
        assert!(config.resources == passgo_core::config::ClientResources::default());
        assert!(!yaml.contains("pending:"));
        assert!(!yaml.contains("upload-bytes-per-second:"));
        assert_eq!(config.nodes[0].protocol_ports, server.protocol_ports);
        assert!(config.nodes[0].ports.is_empty());
        assert!(config.nodes[0].port_strategy == passgo_core::config::PortStrategy::Random);
        assert!(config.url_test.is_some());
        let dns = config.dns.as_ref().unwrap();
        assert!(dns.fake_ip);
        let expected = if name == "openwrt.yaml" {
            PathBuf::from("/etc/passgo/fakeip.db")
        } else {
            fixture.root.path().join("fakeip.db")
        };
        assert_eq!(dns.fake_ip_store.as_ref(), Some(&expected));
        assert_eq!(
            config.protocol_strategy,
            passgo_core::config::Strategy::Auto
        );
        assert_eq!(config.proxy_groups.len(), 2);
        check_fixed_vps(&config);
        assert_eq!(
            config.default_udp_mode,
            Some(passgo_protocol::Mode::StreamDgram)
        );
        for (host, class) in [
            ("www.youtube.com", passgo_protocol::quota::Class::Bulk),
            ("r1.googlevideo.com", passgo_protocol::quota::Class::Bulk),
            ("github.com", passgo_protocol::quota::Class::Bulk),
            ("api.github.com", passgo_protocol::quota::Class::Normal),
        ] {
            let decision = config
                .routing
                .decide_flow(
                    &config.rules,
                    &passgo_protocol::Target::new(host, 443).unwrap(),
                    passgo_protocol::Kind::Tcp,
                )
                .unwrap();
            assert_eq!(decision.action, passgo_core::route::Action::Proxy);
            assert_eq!(decision.requirements.class.unwrap_or_default(), class);
        }
        for (host, action, group) in [
            ("www.baidu.com", passgo_core::route::Action::Direct, None),
            (
                "www.youtube.com",
                passgo_core::route::Action::Proxy,
                Some("自动出口"),
            ),
            (
                "github.com",
                passgo_core::route::Action::Proxy,
                Some("固定 VPS"),
            ),
        ] {
            let decision = config
                .routing
                .decide(
                    &config.rules,
                    &passgo_protocol::Target::new(host, 443).unwrap(),
                )
                .unwrap();
            assert_eq!(decision.action, action);
            assert_eq!(decision.node.as_deref(), group);
            assert!(decision.protocol.is_none());
        }
        let quic = config
            .routing
            .decide_flow(
                &config.rules,
                &passgo_protocol::Target::new("www.youtube.com", 443).unwrap(),
                passgo_protocol::Kind::Udp,
            )
            .unwrap();
        assert_eq!(quic.node.as_deref(), Some("自动出口"));
        assert_eq!(
            quic.requirements.udp_mode,
            Some(passgo_protocol::Mode::StreamDgram)
        );
        assert_eq!(quic.requirements.udp_min_packet, 1200);
        for host in ["192.168.1.1", "223.5.5.5"] {
            let local = config
                .routing
                .decide_flow(
                    &config.rules,
                    &passgo_protocol::Target::new(host, 443).unwrap(),
                    passgo_protocol::Kind::Udp,
                )
                .unwrap();
            assert_eq!(local.action, passgo_core::route::Action::Direct);
        }
        // Client construction opens the store. Never touch the host's OpenWrt
        // database or share state between templates in this test.
        let mut runtime = config.clone();
        let database = path.with_extension("db");
        runtime.dns.as_mut().unwrap().fake_ip_store = Some(database.clone());
        passgo_core::client::Client::with_credentials(runtime, std::sync::Arc::new(|_| None))
            .unwrap();
        assert!(database.is_file());
        config
            .validate_runtime(matches!(name, "mobile.yaml" | "openwrt.yaml"))
            .unwrap();
        assert_eq!(
            config.routing.profile,
            passgo_core::route::Profile::BypassCn
        );
        assert_eq!(config.protocols, server.protocols);
        assert_eq!(config.path, server.path);
        assert_eq!(
            config.tun.is_some(),
            matches!(name, "mobile.yaml" | "openwrt.yaml")
        );
        if name == "desktop.yaml" {
            assert_eq!(config.control.as_deref(), Some(r"\\.\pipe\passgo"));
        }
        if matches!(name, "desktop-linux.yaml" | "desktop-macos.yaml") {
            assert_eq!(
                config.control.as_deref(),
                Some("/tmp/passgo-desktop/control.sock")
            );
        }
        if name == "openwrt.yaml" {
            assert_eq!(config.dns.as_ref().unwrap().listen.port(), 1053);
            assert_eq!(
                config.control.as_deref(),
                Some("/var/run/passgo/control.sock")
            );
        }
        assert!(
            config.nodes[0].bootstrap_resolver.is_none(),
            "numeric nodes need no bootstrap DNS"
        );
    }
    // Public roots alone reject this certificate; a correct explicit pin validates it.
    assert!(
        passgo_transport::tls::verify_public_certificate(
            &files::read(&profile.join("server.pem"), 16384).unwrap(),
            &settings.server_name
        )
        .is_err()
    );
    check_source_certificate_for_test(&profile, &settings);
}

fn check_fixed_vps(config: &passgo_core::config::ClientConfig) {
    use passgo_core::{config::Strategy, route::Action};
    use passgo_protocol::{Kind, Target};

    let mut multi = config.clone();
    for (name, address) in [("second", "192.0.2.2"), ("third", "192.0.2.3")] {
        let mut node = multi.nodes[0].clone();
        node.name = name.into();
        node.host = address.into();
        node.ports = vec![if node.port == 8443 { 9443 } else { 8443 }];
        multi.nodes.push(node);
        for group in &mut multi.proxy_groups {
            group.proxies.push(name.into());
            if group.name == "固定 VPS" {
                assert_eq!(group.strategy, Strategy::Manual);
                group.selected = Some(name.into());
            }
        }
        multi.validate().unwrap();
        for group in &multi.proxy_groups {
            if group.name == "固定 VPS" {
                let selected = group.selected_member().unwrap();
                let member = multi.nodes.iter().find(|n| n.name == selected).unwrap();
                assert_eq!(member.host, address);
                assert_eq!(member.ports.len(), 1);
            } else {
                assert_eq!(group.strategy, Strategy::Auto);
                assert_eq!(group.selected_member(), None);
                assert_eq!(group.proxies.len(), multi.nodes.len());
            }
        }
    }
    let group = config
        .proxy_groups
        .iter()
        .find(|g| g.name == "固定 VPS")
        .unwrap();
    assert_eq!(group.strategy, Strategy::Manual);
    assert_eq!(group.selected_member(), Some("my-vps"));
    for host in [
        "facebook.com",
        "graph.facebook.com",
        "static.xx.fbcdn.net",
        "messenger.com",
        "i.instagram.com",
        "scontent.cdninstagram.com",
        "threads.net",
        "web.whatsapp.com",
        "x.com",
        "pbs.twimg.com",
        "www.linkedin.com",
        "web.telegram.org",
        "discord.com",
        "www.reddit.com",
        "www.tiktok.com",
        "accounts.google.com",
        "oauth2.googleapis.com",
        "login.microsoftonline.com",
        "account.apple.com",
        "login.paypal.com",
        "checkout.stripe.com",
        "wise.com",
        "www.coinbase.com",
        "api.openai.com",
        "chatgpt.com",
        "claude.ai",
        "gemini.google.com",
        "generativelanguage.googleapis.com",
        "api.github.com",
        "github.com",
        "raw.githubusercontent.com",
        "gitlab.com",
        "proton.me",
        "www.hsbc.co.uk",
        "www.revolut.com",
        "login.yahoo.com",
        "accounts.google.com.",
    ] {
        for (kind, port) in [
            (Kind::Tcp, 80),
            (Kind::Udp, 443),
            (Kind::Tcp, 8443),
            (Kind::Udp, 3478),
        ] {
            let target = Target::new(host, port).unwrap();
            let rule = config
                .routing
                .decide_flow(&config.rules, &target, kind)
                .unwrap_or_else(|| panic!("missing fixed rule for {host}"));
            assert_eq!(rule.action, Action::Proxy, "{host}");
            assert_eq!(rule.node.as_deref(), Some("固定 VPS"), "{host}");
            assert!(rule.protocol.is_none() && rule.ports.is_empty(), "{host}");
            assert!(rule.requirements.udp_mode.is_none(), "{host}");
        }
    }
    for host in ["www.google.com", "www.gstatic.com", "youtube.com"] {
        let target = Target::new(host, 443).unwrap();
        let rule = config
            .routing
            .decide_flow(&config.rules, &target, Kind::Udp)
            .unwrap();
        assert_eq!(rule.node.as_deref(), Some("自动出口"), "{host}");
        assert_eq!(rule.requirements.udp_min_packet, 1200);
    }
    for host in [
        "notfacebook.com",
        "instagram.com.example.org",
        "paypal.com.cn",
        "linkedin.cn",
        "example.cloudfront.net",
        "example.org",
        "www.hsbc.com.cn",
        "www.alipay.com",
    ] {
        let target = Target::new(host, 443).unwrap();
        assert_ne!(
            config
                .routing
                .decide(&config.rules, &target)
                .and_then(|r| r.node.as_deref()),
            Some("固定 VPS"),
            "{host}"
        );
    }
}

#[test]
fn template_defaults_preserve_explicit_limits_and_reject_invalid_resource_candidates() {
    let fixture = Fixture::new();
    fixture.manager.install(&fixture.package('a')).unwrap();
    let profile = fixture.profile();
    let mut server = passgo_core::config::ServerConfig::load(&profile.join("server.toml")).unwrap();
    let mut settings = connection::Settings {
        template: Default::default(),
        host: "192.0.2.1".into(),
        server_name: "localhost".into(),
        private_ca: true,
        issued_at: 0,
        acme: None,
    };
    let token = files::text(&profile.join("device-token.hex"), 64).unwrap();
    let mut previous = subscription::templates(&server, &settings, None, &token).unwrap();
    for name in passgo_core::subscription::TEMPLATES.into_iter().take(3) {
        let mut config = passgo_core::config::document::decode(previous[name].as_bytes()).unwrap();
        config.upload_bytes_per_second = 12345;
        config.resources.pending = Some(0);
        config.resources.flows = 41;
        config.resources.window_bytes = 256 * 1024;
        previous.insert(
            name.into(),
            passgo_core::config::document::encode(&config).unwrap(),
        );
    }
    server.subscription = Some(passgo_core::subscription::Published {
        device_id: server.devices[0].id.clone(),
        token_sha256: "11".repeat(32),
        profiles: previous,
    });
    let generated = subscription::templates(&server, &settings, None, &token).unwrap();
    let inherited =
        passgo_core::config::document::decode(generated["desktop.yaml"].as_bytes()).unwrap();
    assert_eq!(inherited.resources.pending, Some(0));
    assert_eq!(inherited.resources.flows, 41);
    assert_eq!(inherited.resources.window_bytes, 256 * 1024);
    let other =
        passgo_core::config::document::decode(generated["desktop-linux.yaml"].as_bytes()).unwrap();
    assert_eq!(other.resources.pending, None);
    assert_eq!(other.upload_bytes_per_second, 0);
    assert_eq!(
        passgo_core::config::document::decode(generated["desktop.yaml"].as_bytes())
            .unwrap()
            .upload_bytes_per_second,
        12345
    );
    subscription::template::Options {
        upload_limit: Some(0),
        buffer_bytes: Some(8 * 1024 * 1024),
        window_bytes: Some(128 * 1024),
        port_strategy: Some("ordered".into()),
        prefer: Some("h2".into()),
        congestion: Some("bbr".into()),
        ..Default::default()
    }
    .apply(&mut settings.template)
    .unwrap();
    let generated = subscription::templates(&server, &settings, None, &token).unwrap();
    let config =
        passgo_core::config::document::decode(generated["desktop.yaml"].as_bytes()).unwrap();
    assert_eq!(config.upload_bytes_per_second, 0);
    assert_eq!(config.resources.buffer_bytes, 8 * 1024 * 1024);
    assert_eq!(config.resources.window_bytes, 128 * 1024);
    assert_eq!(config.resources.pending, Some(0));
    assert_eq!(config.resources.flows, 41);
    assert!(config.nodes[0].port_strategy == passgo_core::config::PortStrategy::Ordered);
    assert_eq!(config.carriers[0], passgo_transport::Carrier::H2);
    assert_eq!(config.protocols, server.protocols);
    assert_eq!(
        config.resources.congestion,
        passgo_transport::Congestion::Bbr
    );
    let original = files::read(&profile.join("server.toml"), 1024 * 1024).unwrap();
    let original_resources = settings.template.resources.clone();
    assert!(
        subscription::template::Options {
            buffer_bytes: Some(1),
            ..Default::default()
        }
        .apply(&mut settings.template)
        .is_err()
    );
    assert_eq!(
        files::read(&profile.join("server.toml"), 1024 * 1024).unwrap(),
        original
    );
    assert!(settings.template.resources == original_resources);
    assert!(
        subscription::template::Options {
            congestion: Some("bbr3".into()),
            ..Default::default()
        }
        .apply(&mut settings.template)
        .is_err()
    );
    assert!(settings.template.resources == original_resources);
}
#[test]
fn publication_rebuild_checks_real_credentials_rotation_and_the_saved_profiles() {
    use passgo_core::{
        config::{ServerConfig, document},
        subscription::Published,
    };
    let fixture = Fixture::new();
    fixture.manager.install(&fixture.package('a')).unwrap();
    let profile = fixture.profile();
    let mut settings = connection::Settings {
        template: Default::default(),
        host: "localhost".into(),
        server_name: "localhost".into(),
        private_ca: true,
        issued_at: 0,
        acme: None,
    };
    settings.template.port_strategy = passgo_core::config::PortStrategy::Ordered;
    connection::write(&profile, &settings).unwrap();
    let path = profile.join("server.toml");
    let mut server: ServerConfig =
        toml::from_str(&files::text(&path, 1024 * 1024).unwrap()).unwrap();
    let primary = server.devices[0].id.clone();
    server.devices.insert(
        0,
        passgo_core::config::Device {
            id: "other".into(),
            token_sha256: "33".repeat(32),
        },
    );
    server.listen.extend([
        "127.0.0.1:34443".parse::<std::net::SocketAddr>().unwrap(),
        "127.0.0.1:14443".parse().unwrap(),
    ]);
    server.subscription = Some(Published {
        profiles: BTreeMap::new(),
        device_id: primary,
        token_sha256: String::new(),
    });
    let key = profile.join("subscription-token.hex");
    let old = "1a".repeat(32);
    files::atomic(&key, old.as_bytes(), 0o600).unwrap();
    subscription::refresh(&profile, &mut server).unwrap();
    let first = subscription::verified_profiles(&profile, true).unwrap();
    assert_eq!(
        subscription::links(&first).unwrap().len(),
        passgo_core::subscription::TEMPLATES.len()
    );
    let new = "2b".repeat(32);
    files::atomic(&key, new.as_bytes(), 0o600).unwrap();
    assert!(subscription::verified_profiles(&profile, true).is_err());
    subscription::refresh(&profile, &mut server).unwrap();
    let second = subscription::verified_profiles(&profile, true).unwrap();
    assert!(first["nodes.yaml"] == second["nodes.yaml"]);
    for (name, body) in &second {
        assert!(!body.contains(&old));
        if name == "nodes.yaml" {
            assert!(!body.contains(&new));
            continue;
        }
        let client = document::decode(body.as_bytes()).unwrap();
        assert_eq!(client.nodes[0].ports, vec![34443, 14443]);
        assert!(
            client
                .profile_source
                .unwrap()
                .url
                .contains(&format!("/{new}/{name}#pin-sha256="))
        );
        assert!(
            client
                .subscription
                .unwrap()
                .url
                .contains(&format!("/{new}/nodes.yaml#pin-sha256="))
        );
    }
    let saved = files::read(&path, 1024 * 1024).unwrap();
    let mut broken = server.clone();
    broken.subscription.as_mut().unwrap().device_id = "other".into();
    assert!(subscription::refresh(&profile, &mut broken).is_err());
    broken = server.clone();
    broken
        .subscription
        .as_mut()
        .unwrap()
        .profiles
        .insert("mobile.yaml".into(), "bad: [".into());
    assert!(subscription::refresh(&profile, &mut broken).is_err());
    assert!(saved == files::read(&path, 1024 * 1024).unwrap());
    let device = files::text(&profile.join("device-token.hex"), 64).unwrap();
    files::atomic(&key, device.as_bytes(), 0o600).unwrap();
    assert!(subscription::refresh(&profile, &mut server).is_err());
    assert!(saved == files::read(&path, 1024 * 1024).unwrap());
}
fn check_source_certificate_for_test(profile: &Path, settings: &connection::Settings) {
    let pem = files::read(&profile.join("server.pem"), 16384).unwrap();
    passgo_transport::tls::verify_pinned_certificate(&pem, &settings.server_name).unwrap();
    let server = passgo_core::config::ServerConfig::load(&profile.join("server.toml")).unwrap();
    let token = files::text(&profile.join("device-token.hex"), 64).unwrap();
    let templates =
        subscription::templates(&server, settings, Some(&"ab".repeat(32)), &token).unwrap();
    let pin = passgo_transport::tls::certificate_pin(&pem).unwrap();
    for name in passgo_core::subscription::TEMPLATES {
        if name == "nodes.yaml" {
            continue;
        }
        let config = passgo_core::config::document::decode(templates[name].as_bytes()).unwrap();
        assert!(config.routing.updates.cache_dir.is_relative());
        assert!(
            config
                .subscription
                .unwrap()
                .url
                .ends_with(&format!("#pin-sha256={pin}"))
        );
        assert!(
            config
                .profile_source
                .unwrap()
                .url
                .ends_with(&format!("#pin-sha256={pin}"))
        );
    }
}
use std::{
    collections::BTreeMap,
    fs,
    net::{TcpListener, UdpSocket},
    os::unix::{fs::symlink, process::ExitStatusExt},
    process::{ExitStatus, Output},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

struct Fixture {
    root: crate::scratch::Scratch,
    manager: Manager,
    events: Arc<Mutex<Vec<String>>>,
    active: Arc<AtomicBool>,
    fail_restart: Arc<AtomicBool>,
    fail_reload: Arc<AtomicBool>,
    systemd: Arc<Mutex<BTreeMap<String, String>>>,
}
impl Fixture {
    fn new() -> Self {
        let root = crate::scratch::Scratch::new();
        let mut manager = Manager::new(root.path());
        fs::create_dir_all(manager.unit.parent().unwrap()).unwrap();
        fs::create_dir_all(manager.lock_path.parent().unwrap()).unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let account = Arc::new(AtomicBool::new(false));
        let active = Arc::new(AtomicBool::new(false));
        let fail_restart = Arc::new(AtomicBool::new(false));
        let fail_reload = Arc::new(AtomicBool::new(false));
        let systemd = Arc::new(Mutex::new(BTreeMap::new()));
        let (history, exists, live, failure, reload_failure, systemd_state) = (
            events.clone(),
            account.clone(),
            active.clone(),
            fail_restart.clone(),
            fail_reload.clone(),
            systemd.clone(),
        );
        let data = manager.data.to_string_lossy().to_string();
        manager.platform.runner = Box::new(move |command, _| {
            let program = command.get_program().to_string_lossy();
            let args: Vec<_> = command
                .get_args()
                .map(|a| a.to_string_lossy().to_string())
                .collect();
            history
                .lock()
                .unwrap()
                .push(format!("{program} {}", args.join(" ")));
            let mut code = 0;
            let mut text = String::new();
            if program == "getent" {
                if args[0] == "passwd" && exists.load(Ordering::SeqCst) {
                    text = format!("passgo-server:x:991:991::{data}:/usr/sbin/nologin\n");
                } else {
                    code = 2;
                }
            } else if program == "useradd" {
                exists.store(true, Ordering::SeqCst);
            } else if program == "systemctl" && args[0] == "show" {
                text = format!(
                    "ActiveState={}\nSubState=dead\nMainPID=0\nUnitFileState=disabled\n",
                    if live.load(Ordering::SeqCst) {
                        "active"
                    } else {
                        "inactive"
                    }
                );
                for (key, value) in systemd_state.lock().unwrap().iter() {
                    text.push_str(&format!("{key}={value}\n"));
                }
            } else if program == "systemctl"
                && ((args[0] == "daemon-reload" && reload_failure.load(Ordering::SeqCst))
                    || (args[0] == "restart" && failure.load(Ordering::SeqCst)))
            {
                code = 1;
            } else if program == "systemctl" && args[0] == "stop" {
                live.store(false, Ordering::SeqCst);
            }
            Ok(Output {
                status: ExitStatus::from_raw(code << 8),
                stdout: text.into_bytes(),
                stderr: Vec::new(),
            })
        });
        Self {
            root,
            manager,
            events,
            active,
            fail_restart,
            fail_reload,
            systemd,
        }
    }
    fn package(&self, character: char) -> PathBuf {
        let revision = character.to_string().repeat(40);
        let package = self.root.path().join(&revision);
        fs::create_dir(&package).unwrap();
        fs::create_dir(package.join("vps")).unwrap();
        fs::write(package.join("passgo"), b"fixture executable").unwrap();
        fs::write(
            package.join("BUILD.json"),
            serde_json::to_vec(
                &serde_json::json!({"schema":1,"commit":revision,"arch":std::env::consts::ARCH}),
            )
            .unwrap(),
        )
        .unwrap();
        fs::write(package.join("install-vps.sh"), b"fixture installer").unwrap();
        fs::write(
            package.join("vps/launcher.sh"),
            include_bytes!("../../../../scripts/vps/launcher.sh"),
        )
        .unwrap();
        fs::write(
            package.join("vps/server.sh"),
            include_bytes!("../../../../scripts/vps/server.sh"),
        )
        .unwrap();
        fs::write(
            package.join("vps/passgo-server.service"),
            service::UNIT_BODY,
        )
        .unwrap();
        let license = package.join("licenses/third-party/toml-0.9.12+spec-1.1.0");
        fs::create_dir_all(&license).unwrap();
        fs::write(license.join("LICENSE-APACHE"), b"fixture license").unwrap();
        files::manifest(&package).unwrap();
        package
    }
    fn profile(&self) -> PathBuf {
        let id = "f".repeat(32);
        let path = self.manager.config.join("profiles").join(&id);
        fs::create_dir(&path).unwrap();
        crate::tools::certificate(&path, vec!["localhost".into()]).unwrap();
        crate::tools::keygen(&path).unwrap();
        let config = format!(
            "listen=['127.0.0.1:24443']\ncertificate='server.pem'\nprivate_key='server-key.pem'\n{}",
            files::text(&path.join("device.toml"), 4096).unwrap()
        );
        fs::write(path.join("server.toml"), config).unwrap();
        files::manifest(&path).unwrap();
        files::atomic(&self.manager.config.join("current"), id.as_bytes(), 0o640).unwrap();
        path
    }
}

const LEGACY_LOG_SCRIPT: &[u8] = b"#!/bin/sh\nset -eu\nIFS= read -r version < /opt/passgo-vps/current || [ -n \"$version\" ]\ncase \"$version\" in ''|*[!a-f0-9]*) exit 1;; esac\n[ \"${#version}\" = 40 ] || exit 1\nexec \"/opt/passgo-vps/releases/$version/passgo\" logs --role server prune\n";
const LEGACY_LOG_TIMER: &str = "# PassGo log maintenance v1\n[Unit]\nDescription=PassGo minute log maintenance\n[Timer]\nOnBootSec=60\nOnUnitActiveSec=60\nAccuracySec=1\n[Install]\nWantedBy=timers.target\n";

const LOG_SERVICE: &str = "# PassGo log maintenance v1\n[Unit]\nDescription=PassGo expired log removal\n[Service]\nType=oneshot\nUser=passgo-server\nGroup=passgo-server\nExecStart=/opt/passgo-vps/log-prune\nUMask=0077\nTimeoutStartSec=30\nNoNewPrivileges=true\nProtectSystem=strict\nProtectHome=true\nPrivateTmp=true\nReadWritePaths=/var/lib/passgo-server\n";
const PREVIOUS_TIMER: &str = "# PassGo log maintenance v1\n[Unit]\nDescription=PassGo minute log maintenance\nBindsTo=passgo-server.service\nAfter=passgo-server.service\nPartOf=passgo-server.service\nRefuseManualStart=yes\n[Timer]\nOnActiveSec=60\nOnUnitActiveSec=60\nAccuracySec=1\n[Install]\nWantedBy=passgo-server.service\n";

fn legacy_log_assets(fixture: &Fixture) {
    fs::write(fixture.manager.base.join("log-prune"), LEGACY_LOG_SCRIPT).unwrap();
    fs::write(
        fixture
            .manager
            .unit
            .with_file_name("passgo-log-prune.service"),
        LOG_SERVICE,
    )
    .unwrap();
    fs::write(
        fixture
            .manager
            .unit
            .with_file_name("passgo-log-prune.timer"),
        LEGACY_LOG_TIMER,
    )
    .unwrap();
}

#[test]
fn log_scheduler_retires_both_generations_without_starting_the_stopped_main() {
    for body in [LEGACY_LOG_TIMER, PREVIOUS_TIMER] {
        let fixture = Fixture::new();
        fixture.manager.install(&fixture.package('a')).unwrap();
        legacy_log_assets(&fixture);
        let timer = fixture
            .manager
            .unit
            .with_file_name("passgo-log-prune.timer");
        fs::write(&timer, body).unwrap();
        fixture.events.lock().unwrap().clear();
        logs::remove(&fixture.manager).unwrap();
        logs::remove(&fixture.manager).unwrap();
        assert_eq!(
            *fixture.events.lock().unwrap(),
            [
                "systemctl disable --now passgo-log-prune.timer",
                "systemctl daemon-reload",
            ]
        );
        assert!(!fixture.active.load(Ordering::SeqCst));
        assert!(!timer.exists());
        assert!(
            !fixture
                .manager
                .unit
                .with_file_name("passgo-log-prune.service")
                .exists()
        );
        assert!(!fixture.manager.base.join("log-prune").exists());
    }
}

#[test]
fn log_scheduler_disable_failure_preserves_the_legacy_assets() {
    let mut fixture = Fixture::new();
    fixture.manager.install(&fixture.package('a')).unwrap();
    legacy_log_assets(&fixture);
    fixture.manager.platform.runner = Box::new(|command, _| {
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(command.get_program(), "systemctl");
        assert_eq!(args, ["disable", "--now", "passgo-log-prune.timer"]);
        Ok(Output {
            status: ExitStatus::from_raw(1 << 8),
            stdout: Vec::new(),
            stderr: Vec::new(),
        })
    });
    assert!(logs::remove(&fixture.manager).is_err());
    assert_eq!(
        files::read(&fixture.manager.base.join("log-prune"), 8192).unwrap(),
        LEGACY_LOG_SCRIPT
    );
    assert_eq!(
        files::text(
            &fixture
                .manager
                .unit
                .with_file_name("passgo-log-prune.timer"),
            8192,
        )
        .unwrap(),
        LEGACY_LOG_TIMER
    );
}

#[test]
fn log_scheduler_rejects_any_modified_asset_before_systemd_actions() {
    for index in 0..3 {
        let fixture = Fixture::new();
        fixture.manager.install(&fixture.package('a')).unwrap();
        legacy_log_assets(&fixture);
        let paths = [
            fixture.manager.base.join("log-prune"),
            fixture
                .manager
                .unit
                .with_file_name("passgo-log-prune.service"),
            fixture
                .manager
                .unit
                .with_file_name("passgo-log-prune.timer"),
        ];
        let mut body = files::read(&paths[index], 8192).unwrap();
        body.extend_from_slice(b"\n# deployment customization\n");
        fs::write(&paths[index], &body).unwrap();
        fixture.events.lock().unwrap().clear();
        assert!(logs::remove(&fixture.manager).is_err());
        assert!(fixture.events.lock().unwrap().is_empty());
        assert_eq!(files::read(&paths[index], 8192).unwrap(), body);
    }
}

#[test]
fn log_scheduler_rejects_a_foreign_override_or_dangling_link() {
    let fixture = Fixture::new();
    fixture.manager.install(&fixture.package('a')).unwrap();
    legacy_log_assets(&fixture);
    let overrides = fixture
        .manager
        .unit
        .with_file_name("passgo-log-prune.timer.d");
    fs::create_dir(&overrides).unwrap();
    fixture.events.lock().unwrap().clear();
    assert!(logs::remove(&fixture.manager).is_err());
    fs::remove_dir(overrides).unwrap();
    let timer = fixture
        .manager
        .unit
        .with_file_name("passgo-log-prune.timer");
    fs::remove_file(&timer).unwrap();
    std::os::unix::fs::symlink("foreign", &timer).unwrap();
    assert!(logs::remove(&fixture.manager).is_err());
    assert!(timer.is_symlink());
    assert!(fixture.events.lock().unwrap().is_empty());
}

#[test]
fn reject_checksum_tampering_traversal_duplicate_and_symlink() {
    let fixture = Fixture::new();
    let package = fixture.package('a');
    files::verify(&package).unwrap();
    assert_eq!(
        Manager::verify_package(&package).unwrap().revision,
        "a".repeat(40)
    );
    assert!(fixture.events.lock().unwrap().is_empty());
    fs::write(package.join("extra"), b"extra").unwrap();
    assert!(files::verify(&package).is_err());
    fs::remove_file(package.join("extra")).unwrap();
    for name in [
        "../outside",
        "/absolute",
        "a/./b",
        "a//b",
        "passgo\nmalicious",
    ] {
        fs::write(
            package.join("SHA256SUMS"),
            format!("{}  {name}\n", "0".repeat(64)),
        )
        .unwrap();
        assert!(files::verify(&package).is_err());
    }
    fs::write(
        package.join("SHA256SUMS"),
        format!("{0}  passgo\n{0}  passgo\n", "0".repeat(64)),
    )
    .unwrap();
    assert!(files::verify(&package).is_err());
    files::manifest(&package).unwrap();
    symlink(package.join("passgo"), package.join("link")).unwrap();
    assert!(files::verify(&package).is_err());
}
#[test]
fn atomic_permissions_survive_private_umask() {
    use std::os::unix::fs::PermissionsExt;
    const CHILD: &str = "PASSGO_ADMIN_UMASK_CHILD";
    if std::env::var_os(CHILD).is_none() {
        // umask is process-global. Isolate it from the parallel test runner.
        let status = Command::new("/bin/sh")
            .args(["-c", "umask 077; exec \"$1\" --exact server_admin::tests::atomic_permissions_survive_private_umask --nocapture", "passgo-umask-test"])
            .arg(std::env::current_exe().unwrap())
            .env(CHILD, "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let fixture = Fixture::new();
    for mode in [0o755, 0o644, 0o640, 0o600] {
        let file = fixture.root.path().join(format!("mode-{mode:o}"));
        for content in [b"first".as_slice(), b"replacement".as_slice()] {
            files::atomic(&file, content, mode).unwrap();
            assert_eq!(
                fs::metadata(&file).unwrap().permissions().mode() & 0o777,
                mode
            );
            assert_eq!(files::read(&file, 64).unwrap(), content);
        }
    }
    fixture.manager.install(&fixture.package('a')).unwrap();
    for path in [
        fixture.manager.shortcut.clone(),
        fixture.manager.base.join("server"),
    ] {
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o755
        );
    }
}
#[test]
fn install_does_not_start_unconfigured_server_and_keeps_only_two_releases() {
    let fixture = Fixture::new();
    for id in ['a', 'b', 'c'] {
        fixture.manager.install(&fixture.package(id)).unwrap();
    }
    assert_eq!(
        files::pointer(&fixture.manager.base.join("current")).unwrap(),
        Some("c".repeat(40))
    );
    assert!(
        !fixture
            .manager
            .base
            .join("releases")
            .join("a".repeat(40))
            .exists()
    );
    assert!(
        fixture
            .manager
            .base
            .join("releases")
            .join("b".repeat(40))
            .exists()
    );
    assert!(
        !fixture
            .events
            .lock()
            .unwrap()
            .iter()
            .any(|e| e.contains("restart"))
    );
}
#[test]
fn preserve_foreign_shortcut_and_systemd_overrides() {
    let fixture = Fixture::new();
    fs::create_dir_all(fixture.manager.shortcut.parent().unwrap()).unwrap();
    fs::write(&fixture.manager.shortcut, b"existing pager").unwrap();
    assert!(fixture.manager.install(&fixture.package('a')).is_err());
    assert_eq!(
        fs::read(&fixture.manager.shortcut).unwrap(),
        b"existing pager"
    );
    let mut state = BTreeMap::new();
    state.insert(
        "FragmentPath".into(),
        "/lib/systemd/system/passgo-server.service".into(),
    );
    assert!(service::ownership(&fixture.manager.unit, true, &state).is_err());
    state.insert(
        "FragmentPath".into(),
        fixture.manager.unit.to_string_lossy().to_string(),
    );
    state.insert("DropInPaths".into(), "/override.conf".into());
    assert!(service::ownership(&fixture.manager.unit, true, &state).is_err());
}

#[test]
fn service_inherits_deployment_resource_limits() {
    for key in [
        "MemoryMax=",
        "MemoryHigh=",
        "TasksMax=",
        "LimitNOFILE=",
        "LimitAS=",
    ] {
        assert!(
            !service::UNIT_BODY
                .lines()
                .any(|line| line.trim_start().starts_with(key)),
            "{key}"
        );
    }
}

#[test]
fn service_rejects_missing_ownership_and_systemd_overrides() {
    let fixture = Fixture::new();
    fs::write(&fixture.manager.unit, service::UNIT_BODY).unwrap();
    assert!(service::ownership(&fixture.manager.unit, false, &BTreeMap::new()).is_err());
    for state in [
        BTreeMap::from([("DropInPaths".into(), "/override.conf".into())]),
        BTreeMap::from([(
            "FragmentPath".into(),
            "/lib/systemd/system/passgo-server.service".into(),
        )]),
    ] {
        assert!(service::ownership(&fixture.manager.unit, true, &state).is_err());
        assert_eq!(
            files::text(&fixture.manager.unit, 8192).unwrap(),
            service::UNIT_BODY
        );
    }
}

#[test]
fn service_preserves_foreign_and_modified_units() {
    let unit = service::UNIT_BODY;
    for body in [
        "foreign service".to_string(),
        unit.replace("UMask=0077", "UMask=0077\nMemoryMax=512M"),
        service::UNIT_BODY.replace("\n", "\r\n"),
        format!("{unit}# local override\n"),
    ] {
        let fixture = Fixture::new();
        fixture.manager.install(&fixture.package('a')).unwrap();
        fs::write(&fixture.manager.unit, &body).unwrap();
        fixture.events.lock().unwrap().clear();
        assert!(fixture.manager.install(&fixture.package('b')).is_err());
        assert_eq!(files::text(&fixture.manager.unit, 8192).unwrap(), body);
        assert_eq!(
            files::pointer(&fixture.manager.base.join("current")).unwrap(),
            Some("a".repeat(40))
        );
        assert!(
            fixture
                .events
                .lock()
                .unwrap()
                .iter()
                .all(|event| event.starts_with("systemctl show "))
        );
    }
}
#[test]
fn failed_upgrade_restores_pointer_before_recovery_restart() {
    let fixture = Fixture::new();
    fixture.manager.install(&fixture.package('a')).unwrap();
    fixture.profile();
    fixture.active.store(true, Ordering::SeqCst);
    fixture.fail_restart.store(true, Ordering::SeqCst);
    fixture.events.lock().unwrap().clear();
    let result = fixture
        .manager
        .install(&fixture.package('b'))
        .unwrap_err()
        .to_string();
    assert!(result.contains("UNKNOWN"));
    assert!(!result.contains("confirmed running"));
    assert_eq!(
        files::text(&fixture.manager.unit, 8192).unwrap(),
        service::UNIT_BODY
    );
    assert_eq!(
        files::pointer(&fixture.manager.base.join("current")).unwrap(),
        Some("a".repeat(40))
    );
    let events = fixture.events.lock().unwrap();
    // Fresh installations publish the main unit without an external log timer.
    assert_eq!(
        events
            .iter()
            .filter(|event| event.starts_with("systemctl ") && !event.starts_with("systemctl show "))
            .map(String::as_str)
            .collect::<Vec<_>>(),
        [
            "systemctl daemon-reload",
            "systemctl restart passgo-server.service",
            "systemctl daemon-reload",
            "systemctl restart passgo-server.service",
        ]
    );
    drop(events);
    assert!(fixture.manager.restart().is_err());
    fixture
        .manager
        .stop()
        .expect("the restored current service remains stoppable after restart failure");
    assert!(!fixture.active.load(Ordering::SeqCst));
}

#[test]
fn failed_upgrade_reports_unknown_when_restore_or_reload_cannot_be_confirmed() {
    for fail_restore in [false, true] {
        let mut fixture = Fixture::new();
        fixture.manager.install(&fixture.package('a')).unwrap();
        fixture.profile();
        fixture.active.store(true, Ordering::SeqCst);
        fixture.fail_restart.store(true, Ordering::SeqCst);
        let current = fixture.manager.base.join("current");
        let reload_failure = fixture.fail_reload.clone();
        let runner = std::mem::replace(
            &mut fixture.manager.platform.runner,
            Box::new(|_, _| unreachable!()),
        );
        fixture.manager.platform.runner = Box::new(move |command, seconds| {
            let result = runner(command, seconds);
            if command.get_program() == "systemctl"
                && command
                    .get_args()
                    .next()
                    .is_some_and(|arg| arg == "restart")
            {
                if fail_restore {
                    fs::remove_file(&current).unwrap();
                    fs::create_dir(&current).unwrap();
                } else {
                    reload_failure.store(true, Ordering::SeqCst);
                }
            }
            result
        });
        fixture.events.lock().unwrap().clear();
        let error = fixture
            .manager
            .install(&fixture.package('b'))
            .unwrap_err()
            .to_string();
        assert!(error.contains("recovery UNKNOWN"));
        assert!(!error.contains("confirmed running"));
        assert_eq!(
            fixture
                .events
                .lock()
                .unwrap()
                .iter()
                .filter(|event| event.starts_with("systemctl restart"))
                .count(),
            1
        );
    }
}

#[test]
fn failed_upgrade_preserves_new_foreign_units_and_overrides_during_recovery() {
    for foreign_unit in [false, true] {
        let mut fixture = Fixture::new();
        fixture.manager.install(&fixture.package('a')).unwrap();
        fixture.profile();
        fixture.active.store(true, Ordering::SeqCst);
        fixture.fail_restart.store(true, Ordering::SeqCst);
        let unit = fixture.manager.unit.clone();
        let systemd = fixture.systemd.clone();
        let runner = std::mem::replace(
            &mut fixture.manager.platform.runner,
            Box::new(|_, _| unreachable!()),
        );
        fixture.manager.platform.runner = Box::new(move |command, seconds| {
            let result = runner(command, seconds);
            if command.get_program() == "systemctl"
                && command
                    .get_args()
                    .next()
                    .is_some_and(|arg| arg == "restart")
            {
                if foreign_unit {
                    fs::write(&unit, "foreign service").unwrap();
                } else {
                    systemd
                        .lock()
                        .unwrap()
                        .insert("DropInPaths".into(), "/override.conf".into());
                }
            }
            result
        });
        fixture.events.lock().unwrap().clear();
        let error = fixture
            .manager
            .install(&fixture.package('b'))
            .unwrap_err()
            .to_string();
        assert!(error.contains("recovery UNKNOWN"));
        assert_eq!(
            files::text(&fixture.manager.unit, 8192).unwrap(),
            if foreign_unit {
                "foreign service"
            } else {
                service::UNIT_BODY
            }
        );
        assert_eq!(
            files::pointer(&fixture.manager.base.join("current")).unwrap(),
            Some("b".repeat(40))
        );
        let events = fixture.events.lock().unwrap();
        // Publication precedes the failed start. Recovery must stop here.
        assert_eq!(
            events
                .iter()
                .filter(|event| {
                    event.starts_with("systemctl ") && !event.starts_with("systemctl show ")
                })
                .map(String::as_str)
                .collect::<Vec<_>>(),
            [
                "systemctl daemon-reload",
                "systemctl restart passgo-server.service",
            ]
        );
    }
}

#[test]
fn program_rollback_checks_release_and_switches_both_pointers() {
    let fixture = Fixture::new();
    fixture.manager.install(&fixture.package('a')).unwrap();
    fixture.manager.install(&fixture.package('b')).unwrap();
    fixture.events.lock().unwrap().clear();
    fixture.manager.rollback(true).unwrap();
    assert_eq!(
        files::pointer(&fixture.manager.base.join("current")).unwrap(),
        Some("a".repeat(40))
    );
    assert_eq!(
        files::pointer(&fixture.manager.base.join("previous")).unwrap(),
        Some("b".repeat(40))
    );
    assert_eq!(
        files::text(&fixture.manager.unit, 8192).unwrap(),
        service::UNIT_BODY
    );
    let events = fixture.events.lock().unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| event.starts_with("systemctl daemon-reload"))
            .count(),
        1
    );
    assert!(!events.iter().any(|event| event.contains("restart")));
}

#[test]
fn program_rollback_preserves_foreign_units_overrides_and_unverified_targets() {
    for case in ["foreign", "drop-in", "fragment", "checksum", "unit"] {
        let fixture = Fixture::new();
        fixture.manager.install(&fixture.package('a')).unwrap();
        let target = fixture.manager.base.join("releases").join("a".repeat(40));
        fixture.manager.install(&fixture.package('b')).unwrap();
        match case {
            "foreign" => fs::write(&fixture.manager.unit, "foreign service").unwrap(),
            "drop-in" => {
                fixture
                    .systemd
                    .lock()
                    .unwrap()
                    .insert("DropInPaths".into(), "/override.conf".into());
            }
            "fragment" => {
                fixture.systemd.lock().unwrap().insert(
                    "FragmentPath".into(),
                    "/lib/systemd/system/passgo-server.service".into(),
                );
            }
            "checksum" => fs::write(target.join("passgo"), "tampered").unwrap(),
            "unit" => {
                fs::write(target.join("vps/passgo-server.service"), "foreign service").unwrap();
                files::manifest(&target).unwrap();
            }
            _ => unreachable!(),
        }
        let unit = files::text(&fixture.manager.unit, 8192).unwrap();
        fixture.events.lock().unwrap().clear();
        assert!(fixture.manager.rollback(true).is_err(), "{case}");
        assert_eq!(files::text(&fixture.manager.unit, 8192).unwrap(), unit);
        assert_eq!(
            files::pointer(&fixture.manager.base.join("current")).unwrap(),
            Some("b".repeat(40))
        );
        assert_eq!(
            files::pointer(&fixture.manager.base.join("previous")).unwrap(),
            Some("a".repeat(40))
        );
        assert!(
            fixture
                .events
                .lock()
                .unwrap()
                .iter()
                .all(|event| event.starts_with("systemctl show "))
        );
    }
}

#[test]
fn program_rollback_reports_unknown_on_reload_failure() {
    let fixture = Fixture::new();
    fixture.manager.install(&fixture.package('a')).unwrap();
    fixture.manager.install(&fixture.package('b')).unwrap();
    fixture.fail_reload.store(true, Ordering::SeqCst);
    let error = fixture.manager.rollback(true).unwrap_err().to_string();
    assert!(error.contains("rollback result UNKNOWN"));
    assert_eq!(
        files::pointer(&fixture.manager.base.join("current")).unwrap(),
        Some("a".repeat(40))
    );
    assert_eq!(
        files::text(&fixture.manager.unit, 8192).unwrap(),
        service::UNIT_BODY
    );
}

#[test]
fn program_rollback_reports_unknown_on_partial_pointer_write() {
    let mut fixture = Fixture::new();
    fixture.manager.install(&fixture.package('a')).unwrap();
    fixture.manager.install(&fixture.package('b')).unwrap();
    let previous = fixture.manager.base.join("previous");
    let runner = std::mem::replace(
        &mut fixture.manager.platform.runner,
        Box::new(|_, _| unreachable!()),
    );
    fixture.manager.platform.runner = Box::new(move |command, seconds| {
        let result = runner(command, seconds);
        if command.get_program() == "systemctl"
            && command.get_args().next().is_some_and(|arg| arg == "show")
            && previous.is_file()
        {
            fs::remove_file(&previous).unwrap();
            fs::create_dir(&previous).unwrap();
        }
        result
    });
    let error = fixture.manager.rollback(true).unwrap_err().to_string();
    assert!(error.contains("rollback result UNKNOWN"));
    assert_eq!(
        files::pointer(&fixture.manager.base.join("current")).unwrap(),
        Some("a".repeat(40))
    );
    assert_eq!(
        files::text(&fixture.manager.unit, 8192).unwrap(),
        service::UNIT_BODY
    );
}
#[test]
fn invalid_config_and_stale_draft_cannot_replace_active_profile() {
    let fixture = Fixture::new();
    fixture.manager.install(&fixture.package('a')).unwrap();
    let profile = fixture.profile();
    Manager::check(&profile).unwrap();
    let draft = fixture.manager.draft(false).unwrap();
    fs::write(draft.join("server.toml"), b"invalid draft").unwrap();
    assert!(fixture.manager.save().is_err());
    assert!(draft.exists());
    assert_eq!(fixture.manager.active().unwrap(), Some(profile.clone()));
    files::atomic(
        &fixture.manager.config.join("draft-base"),
        b"other revision",
        0o600,
    )
    .unwrap();
    assert!(fixture.manager.save().is_err());
    assert_eq!(fixture.manager.active().unwrap(), Some(profile));
}
#[test]
fn private_backup_integrity_and_uninstall_preserve_credentials() {
    let fixture = Fixture::new();
    fixture.manager.install(&fixture.package('a')).unwrap();
    let profile = fixture.profile();
    let backup = fixture.root.path().join("private-backup");
    fixture.manager.backup(&backup).unwrap();
    files::verify(&backup).unwrap();
    assert_eq!(
        files::read(&backup.join("device-token.hex"), 128).unwrap(),
        files::read(&profile.join("device-token.hex"), 128).unwrap()
    );
    fs::remove_file(backup.join("server.pem")).unwrap();
    assert!(fixture.manager.restore(&backup).is_err());
    fixture.manager.uninstall().unwrap();
    assert!(!fixture.manager.shortcut.exists());
    assert!(!fixture.manager.unit.exists());
    assert!(profile.join("server-key.pem").exists());
    assert!(fixture.manager.binary().unwrap().exists());
    assert!(
        !fixture
            .events
            .lock()
            .unwrap()
            .iter()
            .any(|s| s.contains("userdel"))
    );
}

#[test]
fn common_settings_keep_identity_and_active_profile_until_confirmed_commit() {
    let fixture = Fixture::new();
    fixture.manager.install(&fixture.package('a')).unwrap();
    let active = fixture.profile();
    let old_file = files::read(&active.join("server.toml"), 1024 * 1024).unwrap();
    let old_token = files::read(&active.join("device-token.hex"), 128).unwrap();
    let draft = fixture.manager.draft(false).unwrap();
    let mut config: passgo_core::config::ServerConfig =
        toml::from_str(&String::from_utf8(old_file.clone()).unwrap()).unwrap();
    let device_ids: Vec<_> = config
        .devices
        .iter()
        .map(|d| (d.id.clone(), d.token_sha256.clone()))
        .collect();
    config.listen = passgo_core::config::listener_group(&[24443, 8443], true).unwrap();
    config.upload_bytes_per_second = 2 * 1024 * 1024;
    super::settings::write_candidate(&draft.join("server.toml"), &config).unwrap();
    let candidate: passgo_core::config::ServerConfig =
        toml::from_str(&files::text(&draft.join("server.toml"), 1024 * 1024).unwrap()).unwrap();
    assert_eq!(
        candidate
            .devices
            .iter()
            .map(|d| (d.id.clone(), d.token_sha256.clone()))
            .collect::<Vec<_>>(),
        device_ids
    );
    assert_eq!(candidate.listen.len(), 4);
    assert_eq!(fixture.manager.active().unwrap(), Some(active.clone()));
    assert_eq!(
        files::read(&active.join("server.toml"), 1024 * 1024).unwrap(),
        old_file
    );
    assert_eq!(
        files::read(&draft.join("device-token.hex"), 128).unwrap(),
        old_token
    );
    // A failed validation cannot publish even this candidate or destroy its draft.
    assert!(fixture.manager.save().is_err());
    assert_eq!(fixture.manager.active().unwrap(), Some(active));
    assert!(draft.exists());
}
#[test]
fn actual_process_and_tcp_udp_listener_identity() {
    let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
    let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
    let pid = std::process::id();
    let before = service::identity(pid).unwrap();
    let sockets = service::listeners(pid).unwrap();
    assert!(sockets.contains(&(true, tcp.local_addr().unwrap())));
    assert!(sockets.contains(&(false, udp.local_addr().unwrap())));
    assert_eq!(before, service::identity(pid).unwrap());
}
