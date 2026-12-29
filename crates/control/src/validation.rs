//! Pure native scheduling and reply checks. Backend authorization remains independent.
use crate::{Command, Response, VERSION};
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum OperationKind {
    Mutation = 0,
    Read = 1,
    Measurement = 2,
}
/// Unknown names stay in the mutation lane; the versioned decoder rejects them.
pub fn operation_kind(name: &str) -> OperationKind {
    match name {
        "health" | "verify_saved_config" | "snapshot" | "watch" | "diagnostics" | "flow_page" => {
            OperationKind::Read
        }
        "test_node" => OperationKind::Measurement,
        _ => OperationKind::Mutation,
    }
}
impl Response {
    pub fn validate_for(&self, command: &Command) -> Result<(), &'static str> {
        if self.version != VERSION {
            return Err("控制接口版本不兼容");
        }
        if self.error.is_some() {
            return Ok(());
        }
        if matches!(command, Command::Health | Command::VerifySavedConfig) {
            return if self.health.as_ref().is_some_and(|h| !h.instance.is_empty()) {
                Ok(())
            } else {
                Err("控制回执不完整，请只读核对")
            };
        }
        let snapshot = self
            .snapshot
            .as_ref()
            .filter(|s| !s.instance.is_empty())
            .ok_or("控制回执不完整，请只读核对")?;
        if let Command::RestartFile {
            expected_instance,
            source_revision,
            ..
        } = command
        {
            return if snapshot.instance != *expected_instance
                && snapshot.running
                && snapshot.active_revision == *source_revision
            {
                Ok(())
            } else {
                Err("新实例或加载的文件版本未确认，请只读核对")
            };
        }
        if let Some((instance, generation)) = command.precondition()
            && (snapshot.instance != instance || snapshot.generation < generation)
        {
            return Err("实例或版本已变化，请只读核对");
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_classification_matches_typed_reads_and_reply_checks_reject_stale_state() {
        let commands = [
            Command::Snapshot,
            Command::Health,
            Command::VerifySavedConfig,
            Command::FlowPage {
                expected_instance: "instance".into(),
                expected_generation: 2,
                after: None,
            },
            Command::Diagnostics {
                expected_instance: "instance".into(),
                expected_generation: 2,
            },
        ];
        for command in commands {
            let value = serde_json::to_value(&command).expect("command");
            assert_eq!(
                operation_kind(value["type"].as_str().expect("type")) == OperationKind::Read,
                command.read_only()
            );
        }
        assert!(operation_kind("test_node") == OperationKind::Measurement);
        assert!(operation_kind("clear_dns_cache") == OperationKind::Mutation);
        let command = Command::ReleaseMemory {
            expected_instance: "instance".into(),
            expected_generation: 2,
        };
        let mut response = Response::ok(crate::Snapshot {
            instance: "instance".into(),
            generation: 2,
            ..Default::default()
        });
        assert!(response.validate_for(&command).is_ok());
        response.snapshot.as_mut().expect("snapshot").generation = 1;
        assert!(response.validate_for(&command).is_err());
        response.snapshot.as_mut().expect("snapshot").generation = 2;
        response.snapshot.as_mut().expect("snapshot").instance = "other".into();
        assert!(response.validate_for(&command).is_err());
        response.version = VERSION + 1;
        assert!(response.validate_for(&command).is_err());
    }
}
