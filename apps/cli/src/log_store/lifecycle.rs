//! Safe process diagnostics: never format arbitrary errors, paths or config values.
use super::{Role, Writer};

pub(crate) struct Lifecycle {
    writer: Option<Writer>,
    stage: std::sync::Mutex<&'static str>,
}
impl Lifecycle {
    pub(crate) fn new(role: Role) -> Self {
        let log = Self {
            writer: Writer::new(role).ok(),
            stage: std::sync::Mutex::new("process"),
        };
        log.stage("process");
        log
    }
    pub(crate) fn writer(&self) -> Option<Writer> {
        self.writer.clone()
    }
    pub(crate) async fn maintenance(&self, enabled: bool) {
        if let Some(writer) = &self.writer {
            writer.maintenance(enabled).await;
        }
    }
    pub(crate) fn stage(&self, stage: &'static str) {
        if let Ok(mut current) = self.stage.lock() {
            *current = stage;
        }
        self.emit("info", format!("STARTUP_STAGE stage={stage}"));
    }
    pub(crate) fn emit(&self, level: &str, message: String) {
        if let Some(writer) = &self.writer {
            writer.emit(level, message);
        } else {
            eprintln!("PASSGO_LOG_UNAVAILABLE {message}");
        }
    }
    pub(crate) fn failure(&self, error: &(dyn std::error::Error + 'static)) {
        let stage = self.stage.lock().map_or("unknown", |stage| *stage);
        self.emit(
            "error",
            format!("STARTUP_FAILED stage={stage} {}", detail(error)),
        );
    }
    pub(crate) fn finish(self) {
        if let Some(writer) = self.writer {
            writer.finish_sync();
        }
    }
}

pub(crate) fn detail(error: &(dyn std::error::Error + 'static)) -> String {
    if let Some(task) = error.downcast_ref::<crate::daemon::TaskFailure>() {
        return format!("task={} {}", task.stage, detail(task.cause.as_ref()));
    }
    if let Some(error) = error.downcast_ref::<std::io::Error>() {
        return format!(
            "reason=io kind={:?} os_code={}",
            error.kind(),
            error.raw_os_error().unwrap_or(0)
        );
    }
    if let Some(error) = error.downcast_ref::<passgo_core::Error>() {
        use passgo_core::Error;
        return match error {
            Error::Io(io) | Error::Dial(io) | Error::Transport(passgo_transport::Error::Io(io)) => {
                detail(io)
            }
            Error::Config(reason) => format!("reason=config detail={reason}"),
            Error::ConfigField { key, reason } => {
                // Keys can contain user-chosen node names. Only expose schema components.
                let field = key
                    .split('.')
                    .next()
                    .filter(|part| {
                        matches!(
                            *part,
                            "listen"
                                | "dns"
                                | "tun"
                                | "nodes"
                                | "resources"
                                | "control"
                                | "protocols"
                                | "rules"
                                | "devices"
                                | "certificate"
                                | "private_key"
                                | "subscription"
                        )
                    })
                    .unwrap_or("configuration");
                format!("reason=config_field field={field} detail={reason}")
            }
            Error::Rules(_) => "reason=rules_invalid".into(),
            Error::Transport(passgo_transport::Error::Tls) => {
                "reason=tls_certificate_or_key_invalid".into()
            }
            Error::Cancelled => "reason=cancelled".into(),
            _ => "reason=core_failure".into(),
        };
    }
    error
        .source()
        .map_or_else(|| "reason=operation_failed".into(), detail)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unknown_errors_never_disclose_values_and_io_keeps_actionable_cause() {
        let secret: Box<dyn std::error::Error> =
            "https://user:password@private.invalid/token".into();
        assert_eq!(detail(secret.as_ref()), "reason=operation_failed");
        let io = std::io::Error::from(std::io::ErrorKind::AddrInUse);
        assert!(detail(&io).contains("AddrInUse"));
    }
}
