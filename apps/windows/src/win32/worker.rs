use passgo_control::{Command, Request, Response, VERSION, ipc};
use std::{os::windows::process::CommandExt, sync::mpsc, time::Duration};
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

pub enum Work {
    Download(String, std::path::PathBuf),
    Scan(std::path::PathBuf),
    Control(Command),
    Launch(String),
    Wake,
}
pub struct Reply {
    pub operation: bool,
    pub result: Result<Response, String>,
}
pub enum Event {
    Core(Box<Reply>),
    Download(Result<std::path::PathBuf, String>),
    Scan(Option<String>),
}

pub fn start(
    endpoint: String,
    window: usize,
    rx: mpsc::Receiver<Work>,
    tx: mpsc::SyncSender<Event>,
    visibility: std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    std::thread::spawn(move || {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            return;
        };
        let mut first = true;
        loop {
            let visible = visibility.load(std::sync::atomic::Ordering::Acquire);
            let work = if first {
                first = false;
                Ok(Work::Control(Command::Snapshot))
            } else if visible {
                rx.recv_timeout(Duration::from_secs(2))
            } else {
                rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected)
            };
            let (command, operation) = match work {
                Ok(Work::Download(url, path)) => {
                    let result = super::profiles::download(&url, &path).map(|_| path);
                    notify(window, &tx, Event::Download(result));
                    continue;
                }
                Ok(Work::Scan(path)) => {
                    notify(window, &tx, Event::Scan(super::profiles::scan(&path)));
                    continue;
                }
                Ok(Work::Wake) => {
                    if !visibility.load(std::sync::atomic::Ordering::Acquire) {
                        continue;
                    }
                    (Command::Snapshot, false)
                }
                Ok(Work::Control(command)) => {
                    let operation = !matches!(command, Command::Snapshot | Command::Watch { .. });
                    (command, operation)
                }
                Ok(Work::Launch(path)) => {
                    let launched = std::env::current_exe().and_then(|exe| {
                        let parent = exe.parent().ok_or(std::io::ErrorKind::NotFound)?;
                        std::process::Command::new(parent.join("passgo.exe"))
                            .args(["client", "--config", &path, "--reload"])
                            .creation_flags(0x08000000)
                            .spawn()
                    });
                    if launched.is_err() {
                        publish(
                            window,
                            &tx,
                            Err("无法启动核心，请检查配置及同目录的 passgo.exe".into()),
                            true,
                        );
                        continue;
                    }
                    // The first IPC request may precede the new daemon's listener.
                    let ready = rt
                        .block_on(async {
                            tokio::time::timeout(Duration::from_secs(6), async {
                                loop {
                                    if let Ok(response) = ipc::request(
                                        &endpoint,
                                        Request {
                                            version: VERSION,
                                            command: Command::Snapshot,
                                        },
                                    )
                                    .await
                                    {
                                        break response;
                                    }
                                    tokio::time::sleep(Duration::from_millis(100)).await;
                                }
                            })
                            .await
                        })
                        .map_err(|_| "核心启动后未能连接，请检查配置".into());
                    publish(window, &tx, ready, true);
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => (Command::Snapshot, false),
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            };
            let result = request(&rt, &endpoint, command);
            let refresh = operation && result.is_err();
            publish(window, &tx, result, operation);
            if refresh {
                // Reconcile even while hidden. Only read state; a mutation may
                // already have committed despite losing its acknowledgement.
                let result = request(&rt, &endpoint, Command::Snapshot);
                publish(window, &tx, result, false);
            }
        }
    });
}
fn request(
    rt: &tokio::runtime::Runtime,
    endpoint: &str,
    command: Command,
) -> Result<Response, String> {
    let response = rt
        .block_on(ipc::request(
            endpoint,
            Request {
                version: VERSION,
                command,
            },
        ))
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::TimedOut {
                "未收到核心确认，操作结果未知，请刷新状态后核对".to_owned()
            } else {
                "无法连接后台核心".to_owned()
            }
        })?;
    if response.error.as_deref() == Some("TIMEOUT") {
        return Err("未收到核心确认，操作结果未知，请刷新状态后核对".into());
    }
    Ok(response)
}
fn publish(
    window: usize,
    tx: &mpsc::SyncSender<Event>,
    result: Result<Response, String>,
    operation: bool,
) {
    notify(
        window,
        tx,
        Event::Core(Box::new(Reply { operation, result })),
    );
}
fn notify(window: usize, tx: &mpsc::SyncSender<Event>, event: Event) {
    if tx.send(event).is_ok() {
        // A message wakes the UI only when work completes; HWND carries no Rust pointers.
        unsafe {
            PostMessageW(window as _, super::UPDATE, 0, 0);
        }
    }
}
