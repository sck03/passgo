use super::*;
#[test]
fn optional_actual_kernel_and_compiler_pair_matches() {
    let Ok(path) = std::env::var("PASSGO_TEST_KERNEL_PAIR") else {
        return;
    };
    let root = std::path::Path::new(&path);
    let input: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root.join("identity.json")).expect("private native identity"),
    )
    .expect("identity JSON");
    let owner = input["owner"].as_str().expect("owner");
    let tun = input["tun"].as_str().expect("tun");
    let specification = Specification::from_compiler(
        &std::fs::read(root.join("compiler.bin")).expect("native compiler trace"),
        owner,
        tun,
    )
    .expect("trusted compiler specification");
    let snapshot: NftSnapshot = serde_json::from_slice(
        &std::fs::read(root.join("snapshot.json")).expect("native kernel facts"),
    )
    .expect("native facts JSON");
    specification
        .inspect_pair(&snapshot, root)
        .expect("private comparison output");
    specification
        .check(&snapshot)
        .expect("native facts match compiler specification");
}
#[test]
fn truncated_and_duplicate_kernel_attributes_fail() {
    assert!(attrs::parse(&[3, 0, 1, 0]).is_err());
    let mut bytes = Vec::new();
    add_attr(&mut bytes, 1, &[0, 0, 0, 1]);
    add_attr(&mut bytes, 1, &[0, 0, 0, 2]);
    let attributes = attrs::parse(&bytes).expect("attributes");
    assert!(attrs::required(&attributes, 1).is_err());
}
#[test]
fn policy_and_route_checks_reject_extra_or_missing_rows() {
    let mut rule = vec![0; 12];
    rule[0] = 2;
    rule[7] = 1;
    for (kind, value) in [
        (6, 12010u32),
        (10, 0x39000000),
        (15, 20391),
        (16, 0xff000000),
    ] {
        add_attr(&mut rule, kind, &value.to_ne_bytes());
    }
    add_attr(&mut rule, 21, &[242]);
    assert!(check_rules(&[rule.clone()], 2).is_ok());
    assert!(check_rules(&[rule.clone(), rule.clone()], 2).is_err());
    assert!(check_rules(&[], 2).is_err());
    add_attr(&mut rule, 5, &1u32.to_ne_bytes());
    assert!(check_rules(&[rule], 2).is_err());
    let mut route = vec![0; 12];
    route[0] = 2;
    route[5] = 242;
    route[6] = 253;
    route[7] = 1;
    add_attr(&mut route, 15, &20391u32.to_ne_bytes());
    add_attr(&mut route, 4, &7u32.to_ne_bytes());
    assert!(check_routes(&[route.clone()], 2, 7).is_ok());
    assert!(check_routes(&[route.clone()], 2, 8).is_err());
    assert!(check_routes(&[route.clone(), route], 2, 7).is_err());
}
