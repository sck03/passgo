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
        if let Command::FlowPage {
            expected_instance,
            expected_generation,
            after,
        } = command
        {
            let page = self
                .flow_page
                .as_ref()
                .ok_or("连接分页回执不完整，请只读核对")?;
            if page.health.instance != *expected_instance
                || page.health.generation != *expected_generation
            {
                return Err("实例或版本已变化，请只读核对");
            }
            if page.after != *after
                || page.flows.len() > crate::FLOW_ENDPOINT_PAGE_SIZE
                || page.flows.len() > page.health.active_flows
                || page.flows.windows(2).any(|pair| pair[0].id >= pair[1].id)
                || page
                    .flows
                    .iter()
                    .any(|flow| flow.id <= after.unwrap_or(0) || flow.endpoints.is_none())
                || page
                    .next
                    .is_some_and(|next| page.flows.last().is_none_or(|flow| next != flow.id))
            {
                return Err("连接分页游标无效，请只读核对");
            }
            return Ok(());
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
    fn page() -> crate::FlowPage {
        crate::FlowPage {
            health: crate::HealthView {
                instance: "fixture".into(),
                generation: 2,
                network_generation: 1,
                sequence: 5,
                running: true,
                active_flows: 3,
                application_upload_bytes: 17,
                application_download_bytes: 23,
                application_upload_rate: Some(5),
                application_download_rate: Some(7),
                saved_file_matches: None,
            },
            flows: vec![crate::FlowView {
                id: 8,
                node: "A".into(),
                endpoints: Some(Default::default()),
                ..Default::default()
            }],
            after: Some(7),
            next: Some(8),
        }
    }
    #[test]
    fn flow_page_requires_its_own_reply_and_validates_the_complete_cursor() {
        let command = Command::FlowPage {
            expected_instance: "fixture".into(),
            expected_generation: 2,
            after: Some(7),
        };
        let mut response = Response::page(page());
        assert!(response.validate_for(&command).is_ok());
        response.flow_page.as_mut().expect("page").after = None;
        assert!(response.validate_for(&command).is_err());
        response = Response::page(page());
        response.flow_page.as_mut().expect("page").flows[0].id = 7;
        assert!(response.validate_for(&command).is_err());
        response = Response::page(page());
        response.flow_page.as_mut().expect("page").health.generation = 3;
        assert!(response.validate_for(&command).is_err());
        assert!(
            Response::ok(crate::Snapshot::default())
                .validate_for(&command)
                .is_err()
        );
    }
    #[test]
    fn flow_page_merge_preserves_configuration_and_rejects_changed_networks() {
        let mut snapshot = crate::Snapshot {
            instance: "fixture".into(),
            generation: 2,
            network_generation: 1,
            sequence: 4,
            running: true,
            nodes: std::sync::Arc::from(["A".into()]),
            node_strategy: "manual".into(),
            routing_profile: "proxy-all".into(),
            ..Default::default()
        };
        let before = snapshot.clone();
        let mut stale = page();
        stale.health.network_generation = 2;
        assert!(!stale.apply_to(&mut snapshot));
        assert!(snapshot == before);
        assert!(page().apply_to(&mut snapshot));
        assert_eq!(snapshot.nodes, before.nodes);
        assert_eq!(snapshot.node_strategy, before.node_strategy);
        assert_eq!(snapshot.routing_profile, before.routing_profile);
        assert_eq!(snapshot.sequence, 5);
        assert_eq!(snapshot.flows_after, Some(7));
        assert_eq!(snapshot.application_download_bytes, 23);
        assert_eq!(snapshot.application_download_rate, Some(7));
        let mut health = page().health;
        assert_eq!(health.refresh(&mut snapshot), Some(false));
        health.application_download_rate = Some(0);
        assert_eq!(health.refresh(&mut snapshot), Some(true));
        assert_eq!(snapshot.application_download_rate, Some(0));
        health.application_upload_rate = None;
        health.application_download_rate = None;
        health.sequence += 1;
        assert_eq!(health.refresh(&mut snapshot), None);
        assert_eq!(snapshot.application_upload_rate, Some(5));
        health.sequence -= 1;
        assert_eq!(health.refresh(&mut snapshot), Some(true));
        assert_eq!(snapshot.application_upload_rate, None);
        assert_eq!(snapshot.flows_after, Some(7));
    }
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
