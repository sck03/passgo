#![allow(clippy::unwrap_used)]
use passgo_core::dns::FakeIp;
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
}
