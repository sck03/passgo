#![allow(clippy::unwrap_used)]
use passgo_core::dns::FakeIp;
#[test]
fn cache_clear_observes_profile_revision_and_running_owner() {
    use sha2::{Digest, Sha256};
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.local/tests")
        .join(format!("fakeip-clear-{:032x}", rand::random::<u128>()));
    std::fs::create_dir_all(&root).unwrap();
    let profile = root.join("client.toml");
    let text = format!(
        "listen=['127.0.0.1:1080']\n[[nodes]]\nname='test'\nhost='127.0.0.1'\nport=443\nserver_name='localhost'\ntoken='{}'\n[dns]\nlisten='127.0.0.1:18553'\ndirect_resolver='127.0.0.1:15553'\nproxy_resolver='127.0.0.1:15553'\nfake_ip=true\nfake_ip_store='fakeip.db'\n",
        "ab".repeat(32)
    );
    std::fs::write(&profile, &text).unwrap();
    let revision = hex::encode(Sha256::digest(text.as_bytes()));
    let clear = |revision: String| {
        serde_json::from_slice::<serde_json::Value>(&passgo_core::config::editor::request(
            &profile,
            &serde_json::to_vec(&passgo_control::profile::Request {
                version: 1,
                action: passgo_control::profile::Action::ClearFakeIpCache { revision },
            })
            .unwrap(),
        ))
        .unwrap()
    };
    let client = passgo_core::client::Client::from_file(&profile).unwrap();
    assert!(clear(revision.clone())["error"].is_string());
    drop(client);
    let previous = std::fs::read(root.join("fakeip.db")).unwrap();
    assert!(clear("stale".into())["error"].is_string());
    assert_eq!(std::fs::read(root.join("fakeip.db")).unwrap(), previous);
    let result = clear(revision);
    assert_eq!(result["outcome"], "saved");
    assert_eq!(result["explanation"]["cleared"], true);
    assert_eq!(std::fs::metadata(root.join("fakeip.db")).unwrap().len(), 0);
    for entry in std::fs::read_dir(&root).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_file() {
            std::fs::remove_file(entry.path()).unwrap();
        }
    }
    std::fs::remove_dir(root).unwrap();
}
#[test]
fn custom_ranges_are_bounded_and_cache_reset_requires_exclusive_ownership() {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.local/tests")
        .join(format!("fakeip-settings-{:032x}", rand::random::<u128>()));
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join("fakeip.db");
    let range = "198.18.10.0/24".parse().unwrap();
    let map = FakeIp::persistent_with_range(32768, &path, range).unwrap();
    let ip = map.allocate("first.example", false).unwrap();
    assert_eq!(ip.to_string(), "198.18.10.1");
    assert_eq!(map.status().capacity, 254);
    assert_eq!(map.reverse(ip).as_deref(), Some("first.example"));
    assert!(map.reverse("198.18.0.1".parse().unwrap()).is_none());
    assert!(FakeIp::synthetic("198.18.0.1".parse().unwrap()));
    assert!(FakeIp::clear_persistent(&path).is_err());
    drop(map);
    let previous = std::fs::read(&path).unwrap();
    assert!(
        FakeIp::persistent_with_range(32768, &path, "198.18.11.0/24".parse().unwrap()).is_err()
    );
    assert_eq!(std::fs::read(&path).unwrap(), previous);
    assert!(FakeIp::clear_persistent(&path).unwrap());
    let map =
        FakeIp::persistent_with_range(32768, &path, "198.18.11.0/24".parse().unwrap()).unwrap();
    assert_eq!(map.status().used, Some(0));
    drop(map);
    std::fs::write(&path, "unrelated database contents").unwrap();
    assert!(FakeIp::clear_persistent(&path).is_err());
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "unrelated database contents"
    );
    for invalid in ["10.0.0.0/16", "203.0.113.0/24", "198.18.0.0/25"] {
        assert!(FakeIp::with_range(32768, invalid.parse().unwrap()).is_err());
    }
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(root).unwrap();
}
#[test]
fn restart_preserves_ids_and_a_second_owner_cannot_open_the_journal() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.local/tests")
        .join(format!("fakeip-{:032x}.db", rand::random::<u128>()));
    let map = FakeIp::persistent(10, &path).unwrap();
    let a = map.allocate("first.example", false).unwrap();
    assert!(FakeIp::persistent(10, &path).is_err());
    drop(map);
    let map = FakeIp::persistent(10, &path).unwrap();
    assert_eq!(map.reverse(a).unwrap(), "first.example");
    assert_ne!(map.allocate("second.example", false).unwrap(), a);
    assert_eq!(map.allocate("first.example", false).unwrap(), a);
    drop(map);
    std::fs::write(&path, "1 first.example\n1 second.example\n").unwrap();
    assert!(FakeIp::persistent(10, &path).is_err());
    assert!(FakeIp::clear_persistent(&path).is_err());
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "1 first.example\n1 second.example\n"
    );
}
