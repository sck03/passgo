use super::Result;
use clap::Subcommand;
use passgo_core::route::{catalogs, feed, release, ruleset, update};
use std::path::PathBuf;
#[derive(Subcommand)]
pub enum Rules {
    /// Convert editable source data to deterministic PassGo .pgr format.
    Compile {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long, default_value = "toml")]
        format: String,
    },
    /// Validate integrity and print rule counts and upstream provenance.
    Inspect {
        input: PathBuf,
        #[arg(long)]
        category: Option<String>,
        #[arg(long)]
        list: bool,
    },
    /// Export a compiled pack to editable TOML.
    Export {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        category: Option<String>,
    },
    /// Download the published pair; optionally compile approved upstream sources.
    Update {
        #[arg(long)]
        cache_dir: PathBuf,
        /// Reproduce the bundled data at locked revisions and source hashes.
        #[arg(long)]
        pinned: bool,
        /// Compile upstream data locally instead of downloading the published pair.
        #[arg(long)]
        upstream: bool,
        /// SOCKS5h URL for remote DNS; omitting this explicitly uses HTTPS directly.
        #[arg(long)]
        proxy: Option<String>,
    },
}
pub async fn run(action: Rules) -> Result<()> {
    match action {
        Rules::Compile {
            input,
            output,
            format,
        } => {
            let doc = ruleset::import(&ruleset::read(&input)?, format.parse()?)?;
            let bytes = doc.compile()?;
            update::publish(&output, &bytes)?;
            println!("{} entries, {} bytes", doc.len(), bytes.len());
        }
        Rules::Inspect {
            input,
            category,
            list,
        } => {
            let bytes = catalogs::read(&input)?;
            let doc = if bytes.starts_with(b"PGC1") {
                let catalog = ruleset::catalog::Catalog::decode(bytes.clone())?;
                if let Some(name) = category {
                    catalog.document(&name)?
                } else {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(
                            &serde_json::json!({"bytes":bytes.len(),"kind":catalog.kind,"categories":catalog.names().count(),"names":if list {catalog.names().collect::<Vec<_>>()}else{vec![]},"metadata":catalog.metadata()})
                        )?
                    );
                    return Ok(());
                }
            } else {
                ruleset::Document::parse(&bytes)?
            };
            let started = std::time::Instant::now();
            let index = ruleset::RuleSet::from_document(doc.clone())?;
            let load_ms = started.elapsed().as_secs_f64() * 1000.0;
            println!(
                "{}",
                serde_json::to_string_pretty(
                    &serde_json::json!({"domains":doc.domains.len(),"suffixes":doc.suffixes.len(),"cidrs":doc.cidrs.len(),"bytes":bytes.len(),"index_bytes":index.index_bytes(),"load_ms":load_ms,"metadata":doc.metadata})
                )?
            );
        }
        Rules::Export {
            input,
            output,
            category,
        } => {
            let bytes = catalogs::read(&input)?;
            let doc = if bytes.starts_with(b"PGC1") {
                ruleset::catalog::Catalog::decode(bytes)?
                    .document(&category.ok_or("--category is required for a catalog")?)?
            } else {
                ruleset::Document::parse(&bytes)?
            };
            std::fs::write(output, toml::to_string_pretty(&doc)?)?;
        }
        Rules::Update {
            cache_dir,
            pinned,
            upstream,
            proxy,
        } => {
            let log = super::daemon::event_log::DownloadLog::new();
            let prepared = if pinned || upstream {
                let (sites, ip) = feed::fetch_packs(pinned, proxy.as_deref()).await?;
                catalogs::prepare(&cache_dir, &sites, &ip)?
            } else {
                let published = release::fetch_packs_with_progress(
                    proxy.as_deref(),
                    Some(log.observer.clone()),
                )
                .await;
                log.finish().await;
                let published = published?;
                catalogs::prepare(&cache_dir, &published.sites, &published.ip)?.with_publication(
                    published
                        .publication
                        .ok_or("official publication required")?,
                )?
            };
            let packs = prepared.commit()?;
            let (sites, ip) = packs.source_counts();
            println!("updated sites.pgr ({sites} categories) and ip.pgr ({ip} categories)");
        }
    }
    Ok(())
}
