use super::PageUpdate;
use passgo_control::{Command, Response, Snapshot};

pub(super) struct Cursor {
    instance: String,
    generation: u64,
    network_generation: u64,
    running: bool,
    after: Option<u64>,
    sequence: u64,
}
impl Cursor {
    pub(super) fn from_snapshot(snapshot: &Snapshot) -> Self {
        Self {
            instance: snapshot.instance.clone(),
            generation: snapshot.generation,
            network_generation: snapshot.network_generation,
            running: snapshot.running,
            after: snapshot.flows_after,
            sequence: snapshot.sequence,
        }
    }
    fn matches(&self, snapshot: &Snapshot) -> bool {
        self.instance == snapshot.instance
            && self.generation == snapshot.generation
            && self.network_generation == snapshot.network_generation
            && self.running == snapshot.running
            && self.sequence <= snapshot.sequence
    }
}

pub(super) fn retain(next: &mut Snapshot, old: Option<&Snapshot>) {
    if let Some(old) = old.filter(|s| {
        Cursor::from_snapshot(s).matches(next)
            && s.flows.iter().all(|flow| flow.endpoints.is_some())
    }) {
        next.flows.clone_from(&old.flows);
        next.flows_after = old.flows_after;
        next.flows_next = old.flows_next;
    } else {
        next.flows.clear();
        next.flows_after = None;
        next.flows_next = None;
    }
}

/// The ordinary receipt stays usable even if the separate endpoint read fails.
pub(super) async fn fetch(
    endpoint: &str,
    command: Command,
    visible: bool,
    cursor: Option<Cursor>,
) -> (PageUpdate, Result<Response, String>) {
    let combine = visible && matches!(command, Command::Snapshot);
    let direct = matches!(command, Command::FlowPage { .. });
    let mut result = super::request(endpoint, command).await;
    let mut update = PageUpdate::None;
    if direct {
        update = if result.as_ref().is_ok_and(|r| r.flow_page.is_some()) {
            PageUpdate::Confirmed
        } else {
            PageUpdate::Stale
        };
    } else if combine
        && let Ok(response) = &mut result
        && let Some(snapshot) = &mut response.snapshot
    {
        let after = cursor.filter(|c| c.matches(snapshot)).and_then(|c| c.after);
        let command = Command::FlowPage {
            expected_instance: snapshot.instance.clone(),
            expected_generation: snapshot.generation,
            after,
        };
        update = match super::request(endpoint, command).await {
            Ok(reply)
                if matches!(
                    reply.error.as_deref(),
                    Some("INSTANCE_CONFLICT" | "CONFLICT")
                ) =>
            {
                PageUpdate::Reset
            }
            Ok(reply) => match reply.flow_page {
                Some(page) => {
                    if page.apply_to(snapshot) {
                        PageUpdate::Confirmed
                    } else {
                        PageUpdate::Reset
                    }
                }
                None => PageUpdate::Stale,
            },
            Err(_) => PageUpdate::Stale,
        };
        if update == PageUpdate::Reset {
            result = Err("连接所属实例、配置或网络已变化，请重新读取".into());
        }
    }
    (update, result)
}
