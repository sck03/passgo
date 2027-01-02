//! Also exercised by the Android, Apple and LuCI clients.
use passgo_control::{Command, FlowPage, FlowView, HealthView, Response, Snapshot};
use serde_json::Value;

#[test]
fn endpoint_page_contract() {
    let vectors: Value =
        serde_json::from_str(include_str!("fixtures/flow-pages.json")).expect("fixtures");
    let base: HealthView = serde_json::from_value(vectors["base"].clone()).expect("base");
    let command = Command::FlowPage {
        expected_instance: base.instance.clone(),
        expected_generation: base.generation,
        after: vectors["requested"].as_u64(),
    };
    for case in vectors["cases"].as_array().expect("cases") {
        let mut snapshot = Snapshot {
            instance: base.instance.clone(),
            generation: base.generation,
            network_generation: base.network_generation,
            sequence: base.sequence,
            running: base.running,
            ..Snapshot::default()
        };
        let mut health = vectors["base"].clone();
        for (key, value) in case["health"].as_object().expect("changes") {
            health[key] = value.clone();
        }
        let page = FlowPage {
            health: serde_json::from_value(health).expect("health"),
            flows: case["ids"]
                .as_array()
                .expect("rows")
                .iter()
                .map(|id| FlowView {
                    id: id.as_u64().expect("id"),
                    endpoints: (case["redacted"] == false).then(Default::default),
                    ..FlowView::default()
                })
                .collect(),
            after: case["after"].as_u64(),
            next: case["next"].as_u64(),
        };
        let valid = Response::page(page.clone()).validate_for(&command).is_ok()
            && page.apply_to(&mut snapshot);
        assert_eq!(valid, case["valid"], "{}", case["name"]);
        if !valid {
            assert!(snapshot.flows.is_empty());
            assert_eq!(snapshot.sequence, base.sequence);
        }
    }
}
