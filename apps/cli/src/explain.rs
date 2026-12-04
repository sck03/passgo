use std::path::Path;

pub fn run(
    path: &Path,
    host: String,
    port: u16,
    network: &str,
    dns_type: Option<String>,
) -> crate::Result<()> {
    let result = passgo_core::config::explain::evaluate(path, host, port, network, dns_type)?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}
