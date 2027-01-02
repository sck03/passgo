use passgo_control::{Command, Request, Response, VERSION, ipc};
use std::{sync::mpsc, time::Duration};
pub mod outbox;
pub(crate) mod owned;
mod pages;
mod reads;
use reads::periodic as passive_read;

pub enum Work {
    Backup(std::path::PathBuf, std::path::PathBuf, u64),
    Scan(std::path::PathBuf, FileContext),
    Control(Command),
    Reconcile,
    Launch(String),
    Wake,
    Profile(
        std::path::PathBuf,
        Box<passgo_control::profile::Action>,
        u64,
        Option<owned::Owner>,
    ),
    Import(std::path::PathBuf, crate::profile::ImportSource, u64),
    Logs(u64),
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PageUpdate {
    None,
    Confirmed,
    Stale,
    Reset,
}
pub struct Reply {
    pub page: PageUpdate,
    pub reconcile: bool,
    pub operation: bool,
    pub measurement: bool,
    pub passive: bool,
    pub result: Result<Response, String>,
}
pub enum Event {
    Overflow,
    Core(Box<Reply>),
    Scan(FileContext, Option<String>),
    Profile(
        std::path::PathBuf,
        Box<Result<passgo_control::profile::Response, String>>,
        u64,
    ),
    Logs(u64, Result<serde_json::Value, String>),
}
enum FileWork {
    Backup(std::path::PathBuf, std::path::PathBuf, u64),
    Scan(std::path::PathBuf, FileContext),
    Profile(
        std::path::PathBuf,
        Box<passgo_control::profile::Action>,
        u64,
        Option<owned::Session>,
    ),
    Import(std::path::PathBuf, crate::profile::ImportSource, u64),
    Logs(u64),
}
struct StopFiles(std::sync::Arc<std::sync::atomic::AtomicBool>);
impl Drop for StopFiles {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::Release);
    }
}
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Read,
    Operation,
    Measurement,
    Reconcile,
}
pub struct Handle {
    pub commands: tokio::sync::mpsc::Sender<Work>,
    pub visible: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub flow_visible: std::sync::Arc<std::sync::atomic::AtomicBool>,
}
#[derive(Clone)]
pub struct FileContext {
    pub path: std::path::PathBuf,
    pub ticket: u64,
    pub epoch: u64,
}
impl FileContext {
    pub fn current(&self, path: &std::path::Path, ticket: u64) -> bool {
        self.path == path && self.ticket == ticket
    }
}
impl Handle {
    pub fn send(&self, work: Work) -> Result<(), String> {
        self.commands
            .try_send(work)
            .map_err(|_| "请求队列繁忙，本次未执行".into())
    }
}
pub fn start(endpoint: String) -> (Handle, outbox::Receiver) {
    let (commands, rx) = tokio::sync::mpsc::channel(8);
    let (tx, events) = outbox::channel();
    let visible = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let flow_visible = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    run_with_page(endpoint, rx, tx, visible.clone(), flow_visible.clone());
    (
        Handle {
            commands,
            visible,
            flow_visible,
        },
        events,
    )
}

#[cfg(test)]
pub fn run(
    endpoint: String,
    rx: tokio::sync::mpsc::Receiver<Work>,
    tx: outbox::Sender,
    visibility: std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    run_with_page(
        endpoint,
        rx,
        tx,
        visibility,
        std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    );
}
fn run_with_page(
    endpoint: String,
    mut rx: tokio::sync::mpsc::Receiver<Work>,
    tx: outbox::Sender,
    visibility: std::sync::Arc<std::sync::atomic::AtomicBool>,
    flow_visible: std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    let stopped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (files, pending_files) = mpsc::sync_channel::<FileWork>(1);
    let file_tx = tx.clone();
    let file_stop = stopped.clone();
    std::thread::spawn(move || {
        let mut session = None;
        while let Ok(work) = pending_files.recv() {
            if file_stop.load(std::sync::atomic::Ordering::Acquire) {
                break;
            }
            let event = match work {
                FileWork::Backup(path, output, ticket) => Event::Profile(
                    path.clone(),
                    Box::new(crate::profile::backup(
                        &mut session,
                        &path,
                        &output,
                        &file_stop,
                    )),
                    ticket,
                ),
                FileWork::Scan(path, context) => Event::Scan(context, crate::profile::scan(&path)),
                FileWork::Profile(path, action, ticket, owner) => Event::Profile(
                    path.clone(),
                    Box::new(crate::profile::exchange(
                        &mut session,
                        &path,
                        *action,
                        &file_stop,
                        owner.as_ref(),
                    )),
                    ticket,
                ),
                FileWork::Import(path, source, ticket) => Event::Profile(
                    path.clone(),
                    Box::new(crate::profile::import(
                        &mut session,
                        &path,
                        source,
                        &file_stop,
                    )),
                    ticket,
                ),
                FileWork::Logs(ticket) => Event::Logs(ticket, crate::profile::logs(&file_stop)),
            };
            notify(&file_tx, event);
        }
    });
    std::thread::spawn(move || {
        let _stop_files = StopFiles(stopped);
        let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            return;
        };
        rt.block_on(async move {
            // At most one read, mutation and measurement. A slow probe cannot
            // block a stop or refresh; mutations retain their original CAS.
            let mut jobs = tokio::task::JoinSet::new();
            let mut busy = [false; 4];
            let mut revision = 0u64;
            let mut refresh = true;
            let mut pending_reads = reads::Reads::default();
            let mut flow_page=None;
            let mut last_snapshot: Option<passgo_control::Snapshot> = None;
            let mut idle_stamp: Option<(String, u64, u64, u64, bool)> = None;
            let mut last_full = std::time::Instant::now();
            let period = Duration::from_secs(2);
            let mut interval = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                if refresh && !busy[Kind::Read as usize] {
                    refresh = false;
                    busy[Kind::Read as usize] = true;
                    let endpoint = endpoint.clone();
                    let explicit = pending_reads.next();
                    let passive = explicit.is_none();
                    let show_flows = flow_visible.load(std::sync::atomic::Ordering::Acquire);
                    let current = idle_stamp.is_some() && last_full.elapsed() < Duration::from_secs(6);
                    let command = explicit.unwrap_or_else(|| {
                        if !current { Command::Snapshot }
                        else if show_flows { flow_page.clone().unwrap_or(Command::Snapshot) }
                        else { Command::Health }
                    });
                    let cursor = last_snapshot.as_ref().map(pages::Cursor::from_snapshot);
                    jobs.spawn(async move {
                        let (page, result) = pages::fetch(&endpoint, command, show_flows, cursor).await;
                        (Kind::Read, revision, passive, page, result)
                    });
                }
                let work = tokio::select! {
                    work = rx.recv() => match work { Some(work) => work, None => break },
                    _ = interval.tick(), if visibility.load(std::sync::atomic::Ordering::Acquire) => {
                        refresh = true;
                        continue;
                    }
                    result = jobs.join_next(), if !jobs.is_empty() => {
                        if let Some(Ok((kind, observed, passive, mut page, mut result))) = result {
                            busy[kind as usize] = false;
                            if kind==Kind::Read && pending_reads.pending() {refresh=true;}
                            if kind == Kind::Operation {
                                revision = revision.wrapping_add(1);
                                idle_stamp = None;
                                refresh = true;
                            }
                            // A read begun before a completed mutation may describe
                            // the old daemon instance. Reconcile instead of publishing it.
                            if !matches!(kind, Kind::Read | Kind::Reconcile) || observed == revision {
                                let visible = flow_visible.load(std::sync::atomic::Ordering::Acquire);
                                if let Ok(response) = &mut result {
                                    let paged = response.flow_page.is_some();
                                    if let Some(data) = response.flow_page.take() {
                                        if let Some(snapshot) = &mut last_snapshot && data.apply_to(snapshot) {
                                            response.snapshot = Some(snapshot.clone());
                                        } else {
                                            idle_stamp = None;
                                            flow_page = None;
                                            refresh = true;
                                            publish_page(&tx, Err("连接上下文已变化，正在重新读取".into()), kind, passive, PageUpdate::Reset);
                                            continue;
                                        }
                                    }
                                    if let Some(health) = &response.health && passive {
                                        let stamp = (health.instance.clone(), health.generation, health.network_generation, health.sequence, health.running);
                                        if last_snapshot.is_none() || idle_stamp.as_ref() != Some(&stamp) {
                                            idle_stamp = None;
                                            refresh = true;
                                        } else { publish(&tx, result, kind, true); }
                                        continue;
                                    }
                                    if let Some(snapshot) = &mut response.snapshot {
                                        if visible && page != PageUpdate::Confirmed {
                                            // A mutation is a receipt, not an endpoint read.
                                            // Retain details only within the same scope, disable
                                            // row actions, then request the confirmed page.
                                            pages::retain(snapshot, last_snapshot.as_ref());
                                            if page == PageUpdate::None {
                                                refresh = true;
                                                page = PageUpdate::Stale;
                                            }
                                        }
                                        if last_snapshot.as_ref().is_some_and(|old| old.instance == snapshot.instance && old.sequence > snapshot.sequence) {
                                            idle_stamp = None;
                                            flow_page = None;
                                            refresh = true;
                                            if !passive { publish(&tx, Err("已有更新的核心状态，请核对操作结果".into()), kind, false); }
                                            continue;
                                        }
                                        if !paged { last_full = std::time::Instant::now(); }
                                        flow_page = visible.then(|| Command::FlowPage {
                                            expected_instance: snapshot.instance.clone(),
                                            expected_generation: snapshot.generation,
                                            after: snapshot.flows_after,
                                        });
                                        idle_stamp = Some((snapshot.instance.clone(), snapshot.generation, snapshot.network_generation, snapshot.sequence, snapshot.running));
                                        last_snapshot = Some(snapshot.clone());
                                    } else {
                                        idle_stamp = None;
                                        flow_page = None;
                                        if matches!(response.error.as_deref(), Some("INSTANCE_CONFLICT" | "CONFLICT")) {
                                            page = PageUpdate::Reset;
                                            refresh = true;
                                        }
                                    }
                                } else {
                                    idle_stamp = None;
                                    flow_page = None;
                                }
                                if page == PageUpdate::Reset { last_snapshot = None; }
                                publish_page(&tx, result, kind, passive, page);
                            } else {
                                if !passive { publish(&tx, Err("读取期间配置或实例已变化，请重新读取".into()), kind, false); }
                                refresh = true;
                            }
                        } else {
                            jobs.abort_all();
                            while jobs.join_next().await.is_some() {}
                            for kind in [Kind::Operation, Kind::Measurement] {
                                if busy[kind as usize] { publish(&tx, Err("控制任务中断，请核对状态".into()), kind, false); }
                            }
                            busy = [false; 4];
                            refresh = true;
                        }
                        continue;
                    }
                };
                let (command, kind) = match work {
                    Work::Backup(path, output, ticket) => { if files.try_send(FileWork::Backup(path.clone(), output, ticket)).is_err() { notify(&tx, Event::Profile(path, Box::new(Err("文件任务繁忙，本次未执行".into())), ticket)); } continue; },
                    Work::Scan(path, context) => {
                        if files.try_send(FileWork::Scan(path, context.clone())).is_err() { notify(&tx, Event::Scan(context, None)); }
                        continue;
                    }
                    Work::Wake => { idle_stamp = None; refresh = visibility.load(std::sync::atomic::Ordering::Acquire); continue; }
                    Work::Profile(path, action, ticket, owner) => {
                        let session = owner.map(|owner| owned::Session { endpoint: endpoint.clone(), runtime: tokio::runtime::Handle::current(), owner });
                        if files.try_send(FileWork::Profile(path.clone(), action, ticket, session)).is_err() {
                            notify(&tx, Event::Profile(path, Box::new(Err("文件任务繁忙，本次未执行".into())), ticket));
                        }
                        continue;
                    }
                    Work::Import(path,source,ticket)=>{if files.try_send(FileWork::Import(path.clone(),source,ticket)).is_err(){notify(&tx,Event::Profile(path,Box::new(Err("文件任务繁忙，本次未执行".into())),ticket));}continue;}
                    Work::Logs(ticket)=>{if files.try_send(FileWork::Logs(ticket)).is_err(){notify(&tx,Event::Logs(ticket,Err("文件任务繁忙，本次未执行".into())));}continue;}
                    Work::Launch(path) => {
                        if busy[Kind::Operation as usize] { publish(&tx, Err("控制任务繁忙".into()), Kind::Operation, false); continue; }
                        busy[Kind::Operation as usize] = true;
                        let endpoint = endpoint.clone();
                        jobs.spawn(async move { (Kind::Operation, revision, false, PageUpdate::None, launch(&endpoint, &path).await) });
                        continue;
                    }
                    Work::Reconcile => (Command::Snapshot, Kind::Reconcile),
                    Work::Control(command) => {
                        let kind = if command.read_only() { Kind::Read } else if matches!(command, Command::TestNode { .. }) { Kind::Measurement } else { Kind::Operation };
                        (command, kind)
                    }
                };
                if busy[kind as usize] {
                    if kind == Kind::Reconcile { continue; }
                    if kind == Kind::Read {
                        if let Err(error) = pending_reads.defer(command) { publish(&tx, Err(error.into()), kind, false); }
                        refresh = true;
                    }
                    else { publish(&tx, Err("控制任务繁忙".into()), kind, false); }
                    continue;
                }
                busy[kind as usize] = true;
                let endpoint = endpoint.clone();
                let passive = kind == Kind::Read && passive_read(&command);
                let visible = flow_visible.load(std::sync::atomic::Ordering::Acquire);
                let cursor = last_snapshot.as_ref().map(pages::Cursor::from_snapshot);
                jobs.spawn(async move {
                    let (page, result) = pages::fetch(&endpoint, command, visible, cursor).await;
                    (kind, revision, passive, page, result)
                });
            }
        });
    });
}
async fn launch(endpoint: &str, path: &str) -> Result<Response, String> {
    let source = std::path::PathBuf::from(path);
    let inspected = tokio::task::spawn_blocking(move || {
        crate::profile::exchange(
            &mut None,
            &source,
            passgo_control::profile::Action::Inspect {},
            &std::sync::atomic::AtomicBool::new(false),
            None,
        )
    })
    .await
    .map_err(|_| "无法检查所选配置")??;
    let configured = inspected
        .profile
        .as_ref()
        .and_then(|view| view.control.as_deref());
    if inspected.error.is_some() || configured != Some(endpoint) {
        return Err("所选配置的控制地址与界面不一致，请先核对设置；核心未启动".into());
    }
    let mut child = crate::process::command()?
        .args(["client", "--config", path, "--reload"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|error| {
            format!(
                "无法启动核心：{:?}。请检查同目录核心程序与执行权限。",
                error.kind()
            )
        })?;
    let process_id = child.id();
    tokio::time::timeout(Duration::from_secs(6), async {
        loop {
            if child
                .try_wait()
                .map_err(|_| "无法核对后台进程状态")?
                .is_some()
            {
                return Err(launch_failure(process_id).await);
            }
            if let Ok(response) = request(endpoint, Command::Snapshot).await
                && launched(&response, process_id)
            {
                return Ok(response);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .map_err(|_| "未能核对所启动的核心实例；请刷新状态并查看本机启动日志，勿重复启动".to_owned())?
}
async fn launch_failure(process_id: u32) -> String {
    let diagnostic = tokio::task::spawn_blocking(move || {
        let value = crate::profile::logs(&std::sync::atomic::AtomicBool::new(false)).ok()?;
        let owner = format!("passgo-core[{process_id}]: STARTUP_FAILED ");
        value
            .get("text")?
            .as_str()?
            .lines()
            .rev()
            .find_map(|line| line.split_once(&owner).map(|(_, detail)| detail.to_owned()))
    })
    .await
    .ok()
    .flatten();
    diagnostic.map_or_else(
        || "所选配置未能启动；请到日志页读取本机启动日志，或刷新已有核心".into(),
        |detail| {
            format!(
                "{}。完整阶段和技术详情请查看日志页。",
                passgo_control::diagnostics::summary(&format!("STARTUP_FAILED {detail}"))
            )
        },
    )
}
fn launched(response: &Response, process_id: u32) -> bool {
    response.error.is_none()
        && response
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| process_id != 0 && snapshot.process_id == process_id)
}
async fn request(endpoint: &str, command: Command) -> Result<Response, String> {
    let observed = command.clone();
    let response = ipc::request(
        endpoint,
        Request {
            version: VERSION,
            command,
        },
    )
    .await
    .map_err(|error| {
        if error.kind() == std::io::ErrorKind::TimedOut {
            "未收到核心确认，操作结果未知，请刷新状态后核对".to_owned()
        } else {
            "无法连接后台核心".to_owned()
        }
    })?;
    response.validate_for(&observed).map_err(str::to_owned)?;
    if response.error.as_deref() == Some("TIMEOUT") {
        return Err("未收到核心确认，操作结果未知，请刷新状态后核对".into());
    }
    Ok(response)
}
fn publish(tx: &outbox::Sender, result: Result<Response, String>, kind: Kind, passive: bool) {
    publish_page(tx, result, kind, passive, PageUpdate::None);
}
fn publish_page(
    tx: &outbox::Sender,
    result: Result<Response, String>,
    kind: Kind,
    passive: bool,
    page: PageUpdate,
) {
    notify(
        tx,
        Event::Core(Box::new(Reply {
            page,
            reconcile: kind == Kind::Reconcile,
            operation: kind == Kind::Operation,
            measurement: kind == Kind::Measurement,
            passive,
            result,
        })),
    );
}
fn notify(tx: &outbox::Sender, event: Event) {
    tx.send(event);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, atomic::AtomicBool};
    #[test]
    fn file_receipts_require_the_original_path_and_current_ticket() {
        let source = std::path::PathBuf::from("original.yaml");
        let receipt = FileContext {
            path: source.clone(),
            ticket: 7,
            epoch: 3,
        };
        assert!(receipt.current(&source, 7));
        assert!(!receipt.current(&source, 8));
        assert!(!receipt.current(std::path::Path::new("candidate.yaml"), 7));
    }
    fn endpoint(tag: &str) -> String {
        #[cfg(windows)]
        {
            format!(r"\\.\pipe\passgo-{tag}-{}", std::process::id())
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.local/tmp");
            std::fs::create_dir_all(&base).expect("test parent directory");
            let root = base
                .canonicalize()
                .expect("test parent path")
                .join(format!("gp-{}-{tag}", std::process::id()));
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&root)
                .expect("private test endpoint directory");
            root.join("control.sock").to_string_lossy().into_owned()
        }
    }
    #[test]
    fn launch_confirmation_requires_the_child_process_identity() {
        let mut reply = Response::ok(passgo_control::Snapshot {
            process_id: 17,
            instance: "fixture".into(),
            ..Default::default()
        });
        assert!(launched(&reply, 17));
        assert!(!launched(&reply, 19));
        assert!(!launched(&reply, 0));
        reply.error = Some("CONFLICT".into());
        assert!(!launched(&reply, 17));
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn explicit_reads_wait_in_order_behind_an_inflight_snapshot() {
        let endpoint = endpoint("fifo");
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let observed = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (entered_notify, gate, seen) = (entered.clone(), release.clone(), observed.clone());
        let handler: ipc::Handler = Arc::new(move |request| {
            let (entered_notify, gate, seen) = (entered_notify.clone(), gate.clone(), seen.clone());
            Box::pin(async move {
                match request.command {
                    Command::Snapshot => {
                        entered_notify.notify_one();
                        gate.notified().await;
                    }
                    Command::Diagnostics { .. } => {
                        seen.lock().expect("observations").push("diagnostics")
                    }
                    Command::FlowPage { .. } => {
                        seen.lock().expect("observations").push("flow_page")
                    }
                    _ => {}
                }
                let snapshot = passgo_control::Snapshot {
                    instance: "fixture".into(),
                    generation: 1,
                    ..Default::default()
                };
                if let Command::FlowPage { after, .. } = request.command {
                    Response::page(passgo_control::FlowPage {
                        health: passgo_control::HealthView {
                            instance: "fixture".into(),
                            generation: 1,
                            network_generation: 0,
                            running: false,
                            sequence: 0,
                            active_flows: 0,
                            application_upload_bytes: 0,
                            application_download_bytes: 0,
                            application_upload_rate: None,
                            application_download_rate: None,
                            saved_file_matches: None,
                        },
                        flows: Vec::new(),
                        after,
                        next: None,
                    })
                } else {
                    Response::ok(snapshot)
                }
            })
        });
        let serving = endpoint.clone();
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let server =
            tokio::spawn(async move { ipc::serve_with_ready(&serving, handler, ready_tx).await });
        ready_rx.await.expect("control listener ready");
        let (commands, rx) = tokio::sync::mpsc::channel(8);
        let (tx, events) = outbox::channel();
        run(endpoint, rx, tx, Arc::new(AtomicBool::new(false)));
        tokio::time::timeout(Duration::from_secs(2), entered.notified())
            .await
            .expect("snapshot entered");
        for command in [
            Command::Diagnostics {
                expected_instance: "fixture".into(),
                expected_generation: 1,
            },
            Command::FlowPage {
                expected_instance: "fixture".into(),
                expected_generation: 1,
                after: Some(3),
            },
        ] {
            commands
                .send(Work::Control(command))
                .await
                .expect("explicit read queued");
        }
        tokio::time::timeout(Duration::from_secs(2), async {
            while commands.capacity() != 8 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("both reads consumed while snapshot remains blocked");
        release.notify_one();
        tokio::task::spawn_blocking(move || {
            let mut explicit = 0;
            while explicit < 2 {
                if let Event::Core(reply) = events
                    .recv_timeout(Duration::from_secs(2))
                    .expect("read receipt")
                {
                    assert!(reply.result.is_ok());
                    explicit += usize::from(!reply.passive);
                }
            }
        })
        .await
        .expect("receipts");
        assert_eq!(
            *observed.lock().expect("observations"),
            ["diagnostics", "flow_page"]
        );
        drop(commands);
        server.abort();
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stale_flow_page_reconciles_after_a_daemon_instance_change_without_ui_help() {
        use std::sync::atomic::Ordering;
        let endpoint = endpoint("page");
        let replaced = Arc::new(AtomicBool::new(false));
        let refreshed = Arc::new(tokio::sync::Notify::new());
        let changed = replaced.clone();
        let notified = refreshed.clone();
        let handler: ipc::Handler = Arc::new(move |request| {
            let changed = changed.clone();
            let notified = notified.clone();
            Box::pin(async move {
                if matches!(request.command, Command::FlowPage { .. }) {
                    changed.store(true, Ordering::Release);
                    return Response::error("INSTANCE_CONFLICT");
                }
                let new = changed.load(Ordering::Acquire);
                if new {
                    notified.notify_one();
                }
                Response::ok(passgo_control::Snapshot {
                    instance: if new { "new" } else { "old" }.into(),
                    generation: 1,
                    flows_after: (!new).then_some(7),
                    ..Default::default()
                })
            })
        });
        let serving = endpoint.clone();
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let server =
            tokio::spawn(async move { ipc::serve_with_ready(&serving, handler, ready_tx).await });
        ready_rx.await.expect("control listener ready");
        let (commands, rx) = tokio::sync::mpsc::channel(8);
        let (tx, events) = outbox::channel();
        run(endpoint, rx, tx, Arc::new(AtomicBool::new(false)));
        let events = tokio::task::spawn_blocking(move || {
            assert!(matches!(events.recv_timeout(Duration::from_secs(2)).expect("initial snapshot"), Event::Core(reply) if reply.result.as_ref().ok().and_then(|r| r.snapshot.as_ref()).is_some_and(|s| s.instance == "old")));
            events
        }).await.expect("initial read");
        commands
            .send(Work::Control(Command::FlowPage {
                expected_instance: "old".into(),
                expected_generation: 1,
                after: Some(7),
            }))
            .await
            .expect("page request");
        tokio::time::timeout(Duration::from_secs(2), refreshed.notified())
            .await
            .expect("automatic snapshot reconciliation");
        drop(events);
        drop(commands);
        server.abort();
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn visible_page_keeps_its_cursor_and_endpoints_during_full_refresh() {
        use std::sync::atomic::{AtomicU64, Ordering};
        let endpoint = endpoint("full-page");
        let full_reads = Arc::new(AtomicU64::new(0));
        let network = Arc::new(AtomicU64::new(1));
        let (reads, scope) = (full_reads.clone(), network.clone());
        let handler: ipc::Handler = Arc::new(move |request| {
            let (reads, scope) = (reads.clone(), scope.clone());
            Box::pin(async move {
                let network = scope.load(Ordering::Acquire);
                match request.command {
                    Command::Snapshot => {
                        let count = reads.fetch_add(1, Ordering::AcqRel) + 1;
                        Response::ok(passgo_control::Snapshot {
                            instance: "fixture".into(),
                            generation: 1,
                            network_generation: network,
                            running: true,
                            sequence: network * 100 + count,
                            nodes: Arc::from([format!("catalog-{count}")]),
                            flows_total: 8,
                            flows: vec![passgo_control::FlowView {
                                id: 1,
                                ..Default::default()
                            }],
                            ..Default::default()
                        })
                    }
                    Command::FlowPage {
                        expected_generation,
                        after,
                        ..
                    } => {
                        assert_eq!(expected_generation, 1);
                        let ids: Vec<u64> = if after.is_some() {
                            vec![8]
                        } else {
                            (1..=7).collect()
                        };
                        Response::page(passgo_control::FlowPage {
                            health: passgo_control::HealthView {
                                instance: "fixture".into(),
                                generation: 1,
                                network_generation: network,
                                running: true,
                                sequence: network * 100 + reads.load(Ordering::Acquire),
                                active_flows: 8,
                                application_upload_bytes: 0,
                                application_download_bytes: 0,
                                application_upload_rate: None,
                                application_download_rate: None,
                                saved_file_matches: None,
                            },
                            flows: ids
                                .into_iter()
                                .map(|id| passgo_control::FlowView {
                                    id,
                                    endpoints: Some(Default::default()),
                                    ..Default::default()
                                })
                                .collect(),
                            after,
                            next: after.is_none().then_some(7),
                        })
                    }
                    _ => panic!("unexpected visible-page read"),
                }
            })
        });
        let serving = endpoint.clone();
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let server =
            tokio::spawn(async move { ipc::serve_with_ready(&serving, handler, ready_tx).await });
        ready_rx.await.expect("control listener");
        let (commands, rx) = tokio::sync::mpsc::channel(8);
        let (tx, events) = outbox::channel();
        run_with_page(
            endpoint,
            rx,
            tx,
            Arc::new(AtomicBool::new(true)),
            Arc::new(AtomicBool::new(true)),
        );
        let events = tokio::task::spawn_blocking(move || {
            loop {
                if let Event::Core(reply) = events
                    .recv_timeout(Duration::from_secs(3))
                    .expect("initial page")
                    && let Some(snapshot) = reply.result.expect("confirmed read").snapshot
                {
                    assert!(snapshot.flows.iter().all(|flow| flow.endpoints.is_some()));
                    break;
                }
            }
            events
        })
        .await
        .expect("initial page reader");
        commands
            .send(Work::Control(Command::FlowPage {
                expected_instance: "fixture".into(),
                expected_generation: 1,
                after: Some(7),
            }))
            .await
            .expect("next page");
        let events = tokio::task::spawn_blocking(move || {
            loop {
                if let Event::Core(reply) = events
                    .recv_timeout(Duration::from_secs(3))
                    .expect("next-page reply")
                {
                    let explicit = !reply.passive;
                    if let Some(snapshot) = reply.result.expect("confirmed read").snapshot
                        && explicit
                    {
                        assert_eq!(snapshot.flows_after, Some(7));
                        assert_eq!(snapshot.flows[0].id, 8);
                        break;
                    }
                }
            }
            events
        })
        .await
        .expect("next page reader");
        let events = tokio::task::spawn_blocking(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(12);
            loop {
                assert!(
                    std::time::Instant::now() < deadline,
                    "full refresh was not observed"
                );
                if let Event::Core(reply) = events
                    .recv_timeout(Duration::from_secs(3))
                    .expect("periodic reply")
                    && let Some(snapshot) = reply.result.expect("confirmed read").snapshot
                {
                    assert_eq!(
                        snapshot.flows_after,
                        Some(7),
                        "full refresh reset the cursor"
                    );
                    assert_eq!(snapshot.flows.len(), 1);
                    assert_eq!(snapshot.flows[0].id, 8);
                    assert!(snapshot.flows[0].endpoints.is_some());
                    if snapshot.nodes[0] != "catalog-1" {
                        break;
                    }
                }
            }
            events
        })
        .await
        .expect("full refresh preserved the page");
        network.store(2, Ordering::Release);
        commands
            .send(Work::Wake)
            .await
            .expect("network reconciliation");
        tokio::task::spawn_blocking(move || {
            loop {
                if let Event::Core(reply) = events
                    .recv_timeout(Duration::from_secs(3))
                    .expect("network reply")
                    && let Some(snapshot) = reply.result.expect("confirmed read").snapshot
                    && snapshot.network_generation == 2
                {
                    assert!(
                        snapshot.flows_after.is_none(),
                        "changed network retained an old cursor"
                    );
                    assert_eq!(snapshot.flows[0].id, 1);
                    assert!(snapshot.flows[0].endpoints.is_some());
                    break;
                }
            }
        })
        .await
        .expect("new network reset to its confirmed first page");
        drop(commands);
        server.abort();
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn slow_measurement_does_not_block_refresh_or_stop() {
        let endpoint = endpoint("schedule");
        let entered = Arc::new(tokio::sync::Notify::new());
        let started = entered.clone();
        let handler: ipc::Handler = Arc::new(move |request| {
            let entered = entered.clone();
            Box::pin(async move {
                if matches!(request.command, Command::TestNode { .. }) {
                    entered.notify_one();
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
                if matches!(request.command, Command::Health) {
                    return Response {
                        version: VERSION,
                        flow_page: None,
                        snapshot: None,
                        error: None,
                        probe: None,
                        health: Some(passgo_control::HealthView {
                            instance: "fixture".into(),
                            generation: 1,
                            running: false,
                            sequence: 1,
                            network_generation: 1,
                            active_flows: 0,
                            application_upload_bytes: 0,
                            application_download_bytes: 0,
                            application_upload_rate: None,
                            application_download_rate: None,
                            saved_file_matches: None,
                        }),
                    };
                }
                Response::ok(passgo_control::Snapshot {
                    instance: "fixture".into(),
                    generation: 1,
                    ..Default::default()
                })
            })
        });
        let serving_endpoint = endpoint.clone();
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            ipc::serve_with_ready(&serving_endpoint, handler, ready_tx).await
        });
        ready_rx.await.expect("control listener ready");
        let (commands, rx) = tokio::sync::mpsc::channel(8);
        let (tx, events) = outbox::channel();
        run(endpoint, rx, tx, Arc::new(AtomicBool::new(true)));
        commands
            .send(Work::Control(Command::TestNode {
                expected_instance: "fixture".into(),
                expected_generation: 1,
                name: "node".into(),
                protocol: "quota".into(),
            }))
            .await
            .expect("probe");
        tokio::time::timeout(Duration::from_secs(2), started.notified())
            .await
            .expect("probe began");
        commands
            .send(Work::Control(Command::Snapshot))
            .await
            .expect("refresh");
        commands
            .send(Work::Control(Command::Stop {
                expected_instance: "fixture".into(),
                expected_generation: 1,
            }))
            .await
            .expect("stop");
        let results = tokio::task::spawn_blocking(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(1);
            let mut read = false;
            let mut stopped = false;
            while !read || !stopped {
                let event = events
                    .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
                    .expect("read and stop before measurement");
                if let Event::Core(reply) = event {
                    assert!(!reply.measurement);
                    assert!(reply.result.is_ok());
                    if reply.operation {
                        stopped = true;
                    } else {
                        read = true;
                    }
                }
            }
        });
        results.await.expect("bounded worker result");
        drop(commands);
        server.abort();
    }
}
