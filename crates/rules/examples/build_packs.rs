use passgo_rules::{
    Document, Format, Metadata, Origin,
    catalog::{self, Group, Kind},
    import, upstream,
};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::PathBuf};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().collect();
    let root = PathBuf::from(&args[1]);
    let cn = PathBuf::from(&args[2]);
    let out = PathBuf::from(&args[3]);
    let lock: serde_json::Value =
        serde_json::from_slice(&std::fs::read(out.join("catalog-sources.lock.json"))?)?;
    let origin = |key: &str, filename: &str, data: &[u8]| Origin {
        url: if filename == "archive" {
            format!(
                "https://codeload.github.com/{}/tar.gz/{}",
                lock[key]["repo"].as_str().expect("repo"),
                lock[key]["revision"].as_str().expect("revision")
            )
        } else {
            format!(
                "https://raw.githubusercontent.com/{}/{}/{}",
                lock[key]["repo"].as_str().expect("repo"),
                lock[key]["revision"].as_str().expect("revision"),
                filename
            )
        },
        revision: lock[key]["revision"].as_str().expect("revision").into(),
        sha256: hex::encode(Sha256::digest(data)),
        license: lock[key]["license"].as_str().expect("license").into(),
    };
    let site_archive = std::fs::read(root.join("domain-list-community.tar.gz"))?;
    let ip_archive = std::fs::read(root.join("country-ip-blocks.tar.gz"))?;
    let cn_bytes = std::fs::read(cn)?;
    let sites = upstream::sites(
        &upstream::archive(&site_archive, "data/")?,
        import(&cn_bytes, Format::Dnsmasq)?,
        Metadata {
            name: "sites".into(),
            sources: vec![
                origin("sites", "archive", &site_archive),
                origin("cn", "accelerated-domains.china.conf", &cn_bytes),
            ],
        },
    )?;
    let mut groups = upstream::countries(&upstream::archive(&ip_archive, "country/")?)?;
    let mut metadata = Metadata {
        name: "ip".into(),
        sources: vec![origin("countries", "archive", &ip_archive)],
    };
    for (name, asn) in [("apple", 714), ("microsoft", 8075), ("tencent", 45090)] {
        let bytes = std::fs::read(root.join(format!("as{asn}.json")))?;
        metadata
            .sources
            .push(origin("asn", &format!("as/{asn}/aggregated.json"), &bytes));
        groups.insert(
            format!("asn-{asn}"),
            Group {
                document: upstream::asn(&bytes, asn)?,
                includes: vec![],
            },
        );
        groups.insert(
            name.into(),
            Group {
                document: Document::default(),
                includes: vec![format!("asn-{asn}")],
            },
        );
    }
    let ip = catalog::compile(Kind::Ip, metadata, groups)?;
    std::fs::write(out.join("sites.pgr"), &sites)?;
    std::fs::write(out.join("ip.pgr"), &ip)?;
    let books = BTreeMap::from([("sites", sites), ("ip", ip)]);
    for (name, bytes) in books {
        let book = catalog::Catalog::decode(bytes)?;
        println!(
            "{name}: {} categories, {} bytes",
            book.names().count(),
            book.encoded_bytes()
        );
    }
    Ok(())
}
