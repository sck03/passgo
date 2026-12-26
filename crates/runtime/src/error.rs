#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Protocol(#[from] passgo_protocol::Error),
    #[error("{0}")]
    Transport(#[from] passgo_transport::Error),
    #[error("{0}")]
    Rules(#[from] passgo_rules::Error),
    #[error("I/O failure: {0}")]
    Io(#[from] std::io::Error),
    #[error("target connection failed")]
    Dial(#[source] std::io::Error),
    #[error("configuration: {0}")]
    Config(&'static str),
    #[error("字段 {key}：{reason}")]
    ConfigField { key: String, reason: &'static str },
    #[error("cancelled")]
    Cancelled,
}
pub type Result<T> = std::result::Result<T, Error>;
