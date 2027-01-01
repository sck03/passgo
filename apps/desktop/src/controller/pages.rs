use passgo_control::{Command, Response, Snapshot};

pub(super) struct Cursor {
    instance: String,
    generation: u64,
    network_generation: u64,
    running: bool,
    after: Option<u64>,
}
impl Cursor {
    pub(super) fn from_snapshot(snapshot: &Snapshot) -> Self {
        Self {
            instance: snapshot.instance.clone(),
            generation: snapshot.generation,
            network_generation: snapshot.network_generation,
            running: snapshot.running,
            after: snapshot.flows_after,
        }
    }
    fn matches(&self, snapshot: &Snapshot) -> bool {
        self.instance == snapshot.instance
            && self.generation == snapshot.generation
            && self.network_generation == snapshot.network_generation
            && self.running == snapshot.running
    }
}

/// Keep a visible endpoint page while refreshing its complete configuration.
pub(super) async fn snapshot(endpoint: &str, cursor: Option<Cursor>) -> Result<Response, String> {
    let mut response = super::request(endpoint, Command::Snapshot).await?;
    if response.error.is_some() {
        return Ok(response);
    }
    let snapshot = response
        .snapshot
        .as_mut()
        .ok_or("完整状态回执缺失，请重新读取")?;
    let after = cursor
        .filter(|cursor| cursor.matches(snapshot))
        .and_then(|cursor| cursor.after);
    let command = Command::FlowPage {
        expected_instance: snapshot.instance.clone(),
        expected_generation: snapshot.generation,
        after,
    };
    let reply = super::request(endpoint, command).await?;
    if let Some(error) = reply.error {
        return Err(error);
    }
    let page = reply.flow_page.ok_or("连接分页回执缺失，请重新读取")?;
    if !page.apply_to(snapshot) {
        return Err("连接分页所属实例或配置已变化，请重新读取".into());
    }
    Ok(response)
}
