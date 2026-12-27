//! Bounded CLI editing, downloads and product log reads. No proxy runtime.
use crate::profile_session::Session;
use passgo_control::profile::{self, Action, Response};
use std::{
    fs::File,
    io::{BufReader, Read, Write},
    path::{Path, PathBuf},
    process::Stdio,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
pub type Cache = Option<(PathBuf, Session)>;
fn session<'a>(cache: &'a mut Cache, path: &Path) -> Result<&'a mut Session, String> {
    if cache.as_ref().is_none_or(|(current, _)| current != path) {
        *cache = Some((path.to_owned(), Session::start(path)?));
    }
    cache
        .as_mut()
        .map(|(_, session)| session)
        .ok_or_else(|| "编辑会话未初始化".into())
}
pub fn exchange(
    cache: &mut Cache,
    path: &Path,
    action: Action,
    cancel: &AtomicBool,
) -> Result<Response, String> {
    let deadline = Instant::now() + Duration::from_secs(60);
    let session = session(cache, path)?;
    let result =
        profile::transfer::exchange(action, |action| session.exchange(action, deadline, cancel));
    // A late frame after timeout must never become the next operation's receipt.
    if result.is_err() {
        *cache = None;
    }
    result
}
pub fn import(
    cache: &mut Cache,
    path: &Path,
    text: &str,
    cancel: &AtomicBool,
) -> Result<Response, String> {
    let result = import_inner(cache, path, text, cancel);
    if result.is_err() {
        *cache = None;
    }
    result
}
fn import_inner(
    cache: &mut Cache,
    path: &Path,
    text: &str,
    cancel: &AtomicBool,
) -> Result<Response, String> {
    if text.is_empty() || text.len() > 1048576 {
        return Err("完整配置须为1..1048576字节".into());
    }
    let session = session(cache, path)?;
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut offset = 0;
    let mut upload = None;
    loop {
        let mut end = (offset + 8192).min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        let response = session.exchange(
            Action::ImportChunk {
                upload: upload.clone(),
                offset,
                total: text.len(),
                text: text[offset..end].into(),
            },
            deadline,
            cancel,
        )?;
        if response.error.is_some() || end == text.len() {
            return Ok(response);
        }
        upload = response
            .explanation
            .as_ref()
            .and_then(|v| v["upload"].as_str())
            .map(str::to_owned);
        if upload.is_none() {
            return Err("配置上传回执缺失，未提交".into());
        }
        offset = end;
    }
}
pub fn download(url: &str, path: &Path, cancel: &AtomicBool) -> Result<(), String> {
    let mut child = crate::process::command()?
        .args(["fetch-profile", "--output"])
        .arg(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "无法启动下载工具")?;
    let sent = child
        .stdin
        .take()
        .is_some_and(|mut input| input.write_all(url.as_bytes()).is_ok());
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return if sent && status.success() {
                    Ok(())
                } else {
                    Err("下载失败，请核对HTTPS链接、证书和新文件名".into())
                };
            }
            Ok(None) if Instant::now() < deadline && !cancel.load(Ordering::Acquire) => {
                std::thread::sleep(Duration::from_millis(25))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("本次下载等待结束；请核对候选文件，勿重复提交未知写入".into());
            }
        }
    }
}
pub fn backup(
    cache: &mut Cache,
    path: &Path,
    output: &Path,
    cancel: &AtomicBool,
) -> Result<Response, String> {
    let deadline = Instant::now() + Duration::from_secs(60);
    let session = session(cache, path)?;
    let result =
        profile::transfer::export(&mut |action| session.exchange(action, deadline, cancel));
    if result.is_err() {
        *cache = None;
    }
    let mut response = result?;
    if response.error.is_some() {
        return Ok(response);
    }
    let text = response
        .explanation
        .as_ref()
        .and_then(|v| v["text"].as_str())
        .ok_or("私密备份缺少正文")?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(output)
        .map_err(|_| "请选择不存在的新备份文件")?;
    file.write_all(text.as_bytes())
        .and_then(|_| file.sync_all())
        .map_err(|_| "备份写入未确认，请核对新文件")?;
    response.explanation = None;
    response.notice = "私密备份已写入新文件，包含节点认证信息；请妥善保管".into();
    Ok(response)
}
pub fn logs(cancel: &AtomicBool) -> Result<serde_json::Value, String> {
    let mut child = crate::process::command()?
        .args(["logs", "--role", "client", "read"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "无法读取核心日志")?;
    let mut stdout = child.stdout.take().ok_or("日志通道未连接")?;
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = stdout
            .by_ref()
            .take(1048577)
            .read_to_end(&mut bytes)
            .map_err(|_| "日志读取失败")
            .and({
                if bytes.len() <= 1048576 {
                    Ok(bytes)
                } else {
                    Err("日志响应超过边界")
                }
            });
        let _ = sender.send(result);
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    let result = loop {
        if cancel.load(Ordering::Acquire) || Instant::now() >= deadline {
            break Err("日志等待已结束".to_owned());
        }
        match receiver.recv_timeout(Duration::from_millis(25)) {
            Ok(result) => break result.map_err(str::to_owned),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(_) => break Err("日志通道关闭".into()),
        }
    };
    // EOF alone does not prove the child exited; keep the same absolute deadline.
    let success = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None)
                if result.is_ok()
                    && !cancel.load(Ordering::Acquire)
                    && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(25))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };
    let _ = reader.join();
    let bytes = result?;
    if !success {
        return Err("日志工具未成功返回".into());
    }
    serde_json::from_slice(&bytes).map_err(|_| "日志响应无效".into())
}
pub fn scan(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    if file.metadata().ok()?.len() > 8 * 1024 * 1024 {
        return None;
    }
    let mut decoder = png::Decoder::new(BufReader::new(file));
    decoder.set_limits(png::Limits {
        bytes: 16 * 1024 * 1024,
    });
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let (w, h) = reader.info().size();
    if w == 0 || h == 0 || w > 2048 || h > 2048 {
        return None;
    }
    let mut bytes = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut bytes).ok()?;
    let channels = info.color_type.samples();
    let gray = bytes
        .get(..info.buffer_size())?
        .chunks_exact(channels)
        .map(|c| {
            if channels < 3 {
                c[0]
            } else {
                ((u32::from(c[0]) * 77 + u32::from(c[1]) * 150 + u32::from(c[2]) * 29) >> 8) as u8
            }
        })
        .collect::<Vec<_>>();
    let mut qr = quircs::Quirc::default();
    let mut urls = qr
        .identify(info.width as usize, info.height as usize, &gray)
        .filter_map(|code| String::from_utf8(code.ok()?.decode().ok()?.payload).ok())
        .filter(|url| {
            url.len() <= 4096 && url.starts_with("https://") && !url.chars().any(char::is_control)
        });
    let first = urls.next()?;
    urls.next().is_none().then_some(first)
}
