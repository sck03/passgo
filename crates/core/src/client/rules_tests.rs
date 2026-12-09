#![allow(clippy::unwrap_used)]
use super::*;
use passgo_rules::{
    Document, Metadata,
    catalog::{self, Group, Kind},
};
fn fixture() -> (Arc<Client>, std::path::PathBuf) {
    let config=toml::from_str("listen=['127.0.0.1:0']\n[routing]\nprofile='proxy-all'\n[[nodes]]\nname='local'\nhost='127.0.0.1'\nport=443\nserver_name='localhost'\ntoken_env='TOKEN'").unwrap();
    let client = Client::with_credentials(config, Arc::new(|_| Some("11".repeat(32)))).unwrap();
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.local/tests")
        .join(format!("rule-transaction-{:016x}", rand::random::<u64>()));
    (client, path)
}
fn prepare(
    client: &Client,
    path: &std::path::Path,
    suffix: &str,
) -> (catalogs::Prepared, route::Routing) {
    let pack = |kind, text: &str| {
        catalog::compile(
            kind,
            Metadata::default(),
            std::collections::BTreeMap::from([(
                "sample".into(),
                Group {
                    document: Document::parse(text.as_bytes()).unwrap(),
                    includes: vec![],
                },
            )]),
        )
        .unwrap()
    };
    let sites = pack(Kind::Sites, &format!("version=1\nsuffixes=['{suffix}']"));
    let ip = pack(Kind::Ip, "version=1\ncidrs=['192.0.2.0/24']");
    let prepared = catalogs::prepare(path, &sites, &ip).unwrap();
    let mut routing = client.state().config.routing.clone();
    routing.install(prepared.packs.clone(), &[], None).unwrap();
    (prepared, routing)
}
#[tokio::test]
async fn dropped_waiter_does_not_split_disk_and_live_publication() {
    let (client, path) = fixture();
    let generation = client.state().generation;
    let (prepared, routing) = prepare(&client, &path, "first.example");
    let id = prepared.packs.id.clone();
    let lock = client.control_lock.lock().await;
    let owner = client.clone();
    let waiter =
        tokio::spawn(async move { owner.owned_rule_commit(generation, prepared, routing).await });
    tokio::task::yield_now().await;
    waiter.abort();
    let _ = waiter.await;
    drop(lock);
    tokio::time::timeout(Duration::from_secs(2), async {
        while client.state().generation == generation {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(catalogs::Packs::load_current(&path).unwrap().id, id);
    assert_eq!(client.state().generation, generation + 1);
    assert!(client.state().config.routing.has("sites:sample"));
}
#[tokio::test]
async fn stale_generation_and_stopped_core_leave_current_pointer_unchanged() {
    let (client, path) = fixture();
    let generation = client.state().generation;
    let (prepared, routing) = prepare(&client, &path, "first.example");
    client
        .owned_rule_commit(generation, prepared, routing)
        .await
        .unwrap();
    let id = catalogs::Packs::load_current(&path).unwrap().id.clone();
    let (prepared, routing) = prepare(&client, &path, "second.example");
    assert!(
        client
            .owned_rule_commit(generation, prepared, routing)
            .await
            .is_err()
    );
    assert_eq!(catalogs::Packs::load_current(&path).unwrap().id, id);
    let (prepared, routing) = prepare(&client, &path, "third.example");
    client.state.write().unwrap().running = false;
    assert!(
        client
            .owned_rule_commit(generation + 1, prepared, routing)
            .await
            .is_err()
    );
    assert_eq!(catalogs::Packs::load_current(&path).unwrap().id, id);
}
