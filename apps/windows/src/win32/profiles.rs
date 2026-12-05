//! Local profile dialogs and bounded QR import. QR contents only populate the URL editor.
use super::*;
use std::{
    fs::File,
    io::{BufReader, Write},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command as Process, Stdio},
};

pub(super) unsafe fn choose_file(owner: HWND, filter: &str, save: bool) -> Option<PathBuf> {
    unsafe {
        let mut path = [0u16; 32768];
        let filter = wide(filter);
        let extension = wide("toml");
        let mut dialog: OPENFILENAMEW = std::mem::zeroed();
        dialog.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        dialog.hwndOwner = owner;
        dialog.lpstrFilter = filter.as_ptr();
        dialog.lpstrFile = path.as_mut_ptr();
        dialog.nMaxFile = path.len() as u32;
        dialog.Flags = OFN_NOCHANGEDIR
            | if save {
                OFN_PATHMUSTEXIST
            } else {
                OFN_FILEMUSTEXIST
            };
        let ok = if save {
            dialog.lpstrDefExt = extension.as_ptr();
            GetSaveFileNameW(&mut dialog)
        } else {
            GetOpenFileNameW(&mut dialog)
        };
        (ok != 0).then(|| {
            PathBuf::from(OsString::from_wide(
                &path[..path.iter().position(|c| *c == 0).unwrap_or(path.len())],
            ))
        })
    }
}
pub(super) fn download(
    url: &str,
    path: &Path,
    stopped: &std::sync::atomic::AtomicBool,
) -> Result<(), String> {
    let helper = std::env::current_exe()
        .ok()
        .map(|p| p.with_file_name("passgo.exe"))
        .ok_or("找不到 passgo.exe")?;
    let mut child = Process::new(helper)
        .arg("fetch-profile")
        .arg("--output")
        .arg(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x08000000)
        .spawn()
        .map_err(|_| "无法启动订阅下载")?;
    let sent = child
        .stdin
        .take()
        .is_some_and(|mut input| input.write_all(url.as_bytes()).is_ok());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(40);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None)
                if std::time::Instant::now() < deadline
                    && !stopped.load(std::sync::atomic::Ordering::Acquire) =>
            {
                std::thread::sleep(std::time::Duration::from_millis(25))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("订阅下载超时，已终止本次下载；请检查候选文件后重试".into());
            }
        }
    };
    if !sent || !status.success() {
        return Err(
            "下载失败，请检查 HTTPS 地址、PassGo TOML 格式及输出文件名（须为新文件）".into(),
        );
    }
    Ok(())
}
pub(super) fn scan(path: &Path) -> Option<String> {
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
    let (w, h) = (info.width as usize, info.height as usize);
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
        .identify(w, h, &gray)
        .filter_map(|code| String::from_utf8(code.ok()?.decode().ok()?.payload).ok())
        .filter(|url| {
            url.len() <= 4096 && url.starts_with("https://") && !url.chars().any(char::is_control)
        });
    let first = urls.next()?;
    urls.next().is_none().then_some(first)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn png_subscription_qr_is_decoded_locally() {
        // QR modules for https://qr.example/feed, encoded independently with Segno.
        let modules: [u32; 25] = [
            0x1fc567f, 0x104c741, 0x174445d, 0x174e05d, 0x174675d, 0x1059241, 0x1fd557f, 0xc700,
            0x12d6ca0, 0x9bf941, 0xbd4153, 0x153af70, 0x166ab6b, 0xd960ed, 0x146e435, 0x83aed2,
            0x19751fc, 0x11f19, 0x1fc335b, 0x105151d, 0x174ddf9, 0x175ea3c, 0x174d935, 0x1044d88,
            0x1fdd7e3,
        ];
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.local/tests");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("qr-{}.png", std::process::id()));
        let size = 132;
        let mut pixels = vec![255; size * size];
        for y in 16..116 {
            for x in 16..116 {
                if modules[y / 4 - 4] & (1 << (28 - x / 4)) != 0 {
                    pixels[y * size + x] = 0;
                }
            }
        }
        let mut encoder = png::Encoder::new(File::create(&path).unwrap(), size as u32, size as u32);
        encoder.set_color(png::ColorType::Grayscale);
        encoder.set_depth(png::BitDepth::Eight);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&pixels)
            .unwrap();
        assert_eq!(scan(&path).as_deref(), Some("https://qr.example/feed"));
        std::fs::write(&path, b"not an image").unwrap();
        assert!(scan(&path).is_none());
        std::fs::remove_file(path).unwrap();
    }
}
