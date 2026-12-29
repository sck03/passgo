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
    owner: Option<&crate::controller::owned::Session>,
) -> Result<Response, String> {
    let deadline = Instant::now() + Duration::from_secs(60);
    let session = session(cache, path)?;
    let upload = match &action {
        Action::CommitImport { upload, .. } => Some(upload.clone()),
        _ => None,
    };
    let mut exchange = |action| {
        profile::transfer::exchange(action, |action| session.exchange(action, deadline, cancel))
    };
    let output = match &action {
        Action::Save {
            output: Some(output),
            ..
        } => PathBuf::from(output),
        _ => path.to_owned(),
    };
    let mut result =
        if let Some(owner) = owner.filter(|owner| action.edits_in_place() && owner.owns(path)) {
            owner.save(path, action, &mut exchange)
        } else {
            exchange(action)
        };
    if let Some(upload) = upload
        && let Ok(receipt) = &mut result
        && receipt.profile.is_none()
    {
        // Confirmation consumes the desktop preview. Release just that upload on
        // explicit rejection so the next download need not wait for its expiry.
        if receipt.outcome == "not_committed" {
            if exchange(Action::AbortImport { upload }).is_err() {
                *cache = None;
            }
            return result;
        }
        if receipt.error.is_some() || receipt.outcome != "saved" {
            return result;
        }
        // Read back only the committed revision. Never replay a write.
        let revision = receipt
            .explanation
            .as_ref()
            .and_then(|v| v["revision"].as_str());
        receipt.profile = exchange(Action::Inspect {})
            .ok()
            .filter(|view| view.error.is_none())
            .and_then(|view| view.profile)
            .filter(|view| Some(view.revision.as_str()) == revision);
        if receipt.profile.is_none() {
            *cache = None;
            receipt.notice = "配置已保存，回读未确认，请重新读取文件".into();
            return result;
        }
    }
    if let Ok(receipt) = &mut result
        && let Some(view) = &mut receipt.profile
        && let Ok(canonical) = output.canonicalize()
    {
        view.profile_id = profile::identity(&canonical);
    }
    // A late frame after timeout must never become the next operation's receipt.
    if result.is_err() {
        *cache = None;
    }
    result
}
pub enum ImportSource {
    Subscription(String),
    Text(String),
}

pub fn import(
    cache: &mut Cache,
    path: &Path,
    source: ImportSource,
    cancel: &AtomicBool,
) -> Result<Response, String> {
    let result = match source {
        ImportSource::Subscription(url) => download(&url, path, cancel),
        ImportSource::Text(text) => import_inner(cache, path, &text, cancel),
    };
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
fn download(url: &str, path: &Path, cancel: &AtomicBool) -> Result<Response, String> {
    let mut command = crate::process::command()?;
    command.args(["fetch-profile-import", "--config"]).arg(path);
    // Private links, including optional certificate pins, stay off argv.
    let bytes = helper_output(
        command,
        Some(url.trim()),
        profile::MAX_MESSAGE,
        Duration::from_secs(130),
        cancel,
    )
    .map_err(|_| "订阅下载或预览失败，请核对完整配置链接、证书和保存位置")?;
    serde_json::from_slice::<Response>(&bytes)
        .ok()
        .filter(|response| response.version == profile::VERSION)
        .ok_or_else(|| "订阅预览回执无效".into())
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
    let mut command = crate::process::command()?;
    command.args(["logs", "--role", "client", "read"]);
    let bytes = helper_output(command, None, 1048576, Duration::from_secs(5), cancel)
        .map_err(|_| "未能读取核心日志")?;
    serde_json::from_slice(&bytes).map_err(|_| "日志响应无效".into())
}

fn helper_output(
    mut command: std::process::Command,
    input: Option<&str>,
    limit: usize,
    timeout: Duration,
    cancel: &AtomicBool,
) -> std::io::Result<Vec<u8>> {
    use std::io::{Error, ErrorKind};
    let deadline = Instant::now() + timeout;
    let mut child = command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdout = child.stdout.take().ok_or(ErrorKind::BrokenPipe)?;
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout
            .by_ref()
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > limit {
            return Err(ErrorKind::InvalidData.into());
        }
        Ok(bytes)
    });
    let status = (|| {
        if let Some(input) = input {
            child
                .stdin
                .take()
                .ok_or(ErrorKind::BrokenPipe)?
                .write_all(input.as_bytes())?;
        }
        loop {
            if let Some(status) = child.try_wait()? {
                return if status.success() {
                    Ok(())
                } else {
                    Err(Error::other("helper failed"))
                };
            }
            if cancel.load(Ordering::Acquire) || Instant::now() >= deadline {
                return Err(ErrorKind::TimedOut.into());
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    })();
    if status.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let output = reader
        .join()
        .map_err(|_| Error::other("helper reader stopped"))?;
    status?;
    output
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
