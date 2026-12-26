//! One child and two bounded pipe workers per complete offline transfer.
use passgo_control::profile::{Action, Request, Response, VERSION, framing};
use std::{
    os::windows::process::CommandExt,
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

pub(super) struct Session {
    child: Child,
    requests: Option<mpsc::SyncSender<Vec<u8>>>,
    responses: Option<mpsc::Receiver<Result<Vec<u8>, &'static str>>>,
    workers: Vec<JoinHandle<()>>,
}
impl Session {
    pub fn start(path: &Path) -> Result<Self, String> {
        let exe = std::env::current_exe()
            .map_err(|_| "无法定位编辑工作进程")?
            .with_file_name("passgo.exe");
        let mut child = Command::new(exe)
            .args(["edit-profile", "--session", "--config"])
            .arg(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(0x08000000)
            .spawn()
            .map_err(|_| "无法启动同目录编辑工作进程")?;
        let mut stdin = child.stdin.take().ok_or("编辑输入未连接")?;
        let mut stdout = child.stdout.take().ok_or("编辑输出未连接")?;
        let (requests, pending) = mpsc::sync_channel::<Vec<u8>>(1);
        let (replies, responses) = mpsc::sync_channel(1);
        let failures = replies.clone();
        let writer = std::thread::spawn(move || {
            while let Ok(bytes) = pending.recv() {
                if framing::write(&mut stdin, &bytes).is_err() {
                    let _ = failures.send(Err("编辑请求未确认；请只读核对，勿重复保存"));
                    break;
                }
            }
        });
        let reader = std::thread::spawn(move || {
            loop {
                let message = match framing::read(&mut stdout) {
                    Ok(Some(bytes)) => Ok(bytes),
                    _ => Err("编辑通道关闭或响应截断；请只读核对，勿重复保存"),
                };
                let terminal = message.is_err();
                if replies.send(message).is_err() || terminal {
                    break;
                }
            }
        });
        Ok(Self {
            child,
            requests: Some(requests),
            responses: Some(responses),
            workers: vec![writer, reader],
        })
    }
    pub fn exchange(
        &mut self,
        action: Action,
        deadline: Instant,
        cancel: &AtomicBool,
    ) -> Result<Response, String> {
        if Instant::now() >= deadline {
            return Err("配置读取期限已到，请只读核对；请求未执行".into());
        }
        if cancel.load(Ordering::Acquire) {
            return Err("编辑等待已取消；请核对已保存文件，勿重复保存".into());
        }
        let bytes = serde_json::to_vec(&Request {
            version: VERSION,
            action,
        })
        .map_err(|_| "配置请求编码失败")?;
        if bytes.len() > passgo_control::profile::MAX_MESSAGE {
            return Err("配置请求过大".into());
        }
        self.requests
            .as_ref()
            .ok_or("编辑通道已关闭")?
            .try_send(bytes)
            .map_err(|_| "编辑请求队列繁忙")?;
        loop {
            if cancel.load(Ordering::Acquire) {
                return Err("编辑等待已取消；请核对已保存文件，勿重复保存".into());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err("配置操作未确认或读取超时；请只读核对，勿重复保存".into());
            }
            match self
                .responses
                .as_ref()
                .ok_or("编辑通道已关闭")?
                .recv_timeout(remaining.min(Duration::from_millis(25)))
            {
                Ok(result) => {
                    let response: Response =
                        serde_json::from_slice(&result.map_err(str::to_owned)?)
                            .map_err(|_| "配置响应无效")?;
                    if response.version != VERSION {
                        return Err("配置接口版本不兼容".into());
                    }
                    return Ok(response);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => return Err("编辑通道关闭；请只读核对，勿重复保存".into()),
            }
        }
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        self.requests.take();
        self.responses.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}
