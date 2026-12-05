#![allow(unsafe_code)]
use super::*;
use std::{
    fs::OpenOptions,
    io::{Read, Seek, Write},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    ptr::{null, null_mut},
    time::Duration,
};
use windows_sys::Win32::{Foundation::GlobalFree, Networking::WinInet::*};

const IDS: [u32; 4] = [
    INTERNET_PER_CONN_FLAGS,
    INTERNET_PER_CONN_PROXY_SERVER,
    INTERNET_PER_CONN_PROXY_BYPASS,
    INTERNET_PER_CONN_AUTOCONFIG_URL,
];
fn list(options: &mut [INTERNET_PER_CONN_OPTIONW; 4]) -> INTERNET_PER_CONN_OPTION_LISTW {
    INTERNET_PER_CONN_OPTION_LISTW {
        dwSize: std::mem::size_of::<INTERNET_PER_CONN_OPTION_LISTW>() as u32,
        pszConnection: null_mut(),
        dwOptionCount: 4,
        dwOptionError: 0,
        pOptions: options.as_mut_ptr(),
    }
}
fn get() -> io::Result<Settings> {
    let mut options = IDS.map(|dw_option| INTERNET_PER_CONN_OPTIONW {
        dwOption: dw_option,
        ..Default::default()
    });
    let mut list = list(&mut options);
    let mut size = list.dwSize;
    if unsafe {
        InternetQueryOptionW(
            null(),
            INTERNET_OPTION_PER_CONNECTION_OPTION,
            (&mut list as *mut INTERNET_PER_CONN_OPTION_LISTW).cast(),
            &mut size,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let mut strings = Vec::new();
    for option in &options[1..] {
        let ptr = unsafe { option.Value.pszValue };
        let result = if ptr.is_null() {
            Ok(String::new())
        } else {
            let mut length = 0;
            while length < 32768 && unsafe { *ptr.add(length) } != 0 {
                length += 1;
            }
            if length == 32768 {
                Err(io::ErrorKind::InvalidData.into())
            } else {
                String::from_utf16(unsafe { std::slice::from_raw_parts(ptr, length) })
                    .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))
            }
        };
        if !ptr.is_null() {
            unsafe {
                GlobalFree(ptr.cast());
            }
        }
        strings.push(result);
    }
    let mut values = strings.into_iter();
    Ok(Settings {
        flags: unsafe { options[0].Value.dwValue },
        server: values.next().expect("three values")?,
        bypass: values.next().expect("three values")?,
        pac: values.next().expect("three values")?,
    })
}
fn set(settings: &Settings) -> io::Result<()> {
    let mut strings = [&settings.server, &settings.bypass, &settings.pac]
        .map(|s| s.encode_utf16().chain(Some(0)).collect::<Vec<_>>());
    let mut options = IDS.map(|dw_option| INTERNET_PER_CONN_OPTIONW {
        dwOption: dw_option,
        ..Default::default()
    });
    options[0].Value.dwValue = settings.flags;
    for (option, text) in options[1..].iter_mut().zip(&mut strings) {
        option.Value.pszValue = text.as_mut_ptr();
    }
    let list = list(&mut options);
    if unsafe {
        InternetSetOptionW(
            null(),
            INTERNET_OPTION_PER_CONNECTION_OPTION,
            (&list as *const INTERNET_PER_CONN_OPTION_LISTW).cast(),
            list.dwSize,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    for option in [INTERNET_OPTION_SETTINGS_CHANGED, INTERNET_OPTION_REFRESH] {
        if unsafe { InternetSetOptionW(null(), option, null(), 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    if get()? != *settings {
        return Err(io::Error::other("system proxy confirmation failed"));
    }
    Ok(())
}
fn recover(file: &mut std::fs::File, lease: &Lease) -> io::Result<()> {
    if let Some(original) = lease.restore(&get()?) {
        set(original)?;
    }
    file.set_len(0)?;
    file.sync_all()
}
pub(super) fn run(port: u16) -> io::Result<()> {
    let base = std::env::var_os("LOCALAPPDATA").ok_or(io::ErrorKind::NotFound)?;
    let directory = std::path::PathBuf::from(base).join("PassGo");
    if !directory.is_absolute() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    // Refuse redirection through a junction or symbolic link at any ancestor.
    for ancestor in directory.ancestors().skip(1) {
        let metadata = std::fs::symlink_metadata(ancestor)?;
        if !metadata.is_dir() || metadata.file_attributes() & 0x400 != 0 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
    }
    std::fs::create_dir_all(&directory)?;
    if std::fs::symlink_metadata(&directory)?.file_attributes() & 0x400 != 0 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let path = directory.join("system-proxy.json");
    if std::fs::symlink_metadata(&path)
        .is_ok_and(|m| !m.is_file() || m.file_attributes() & 0x400 != 0)
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(0x00200000) // FILE_FLAG_OPEN_REPARSE_POINT
        .open(path)?;
    if file.metadata()?.file_attributes() & 0x400 != 0 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    file.try_lock()?;
    let mut previous = Vec::new();
    (&mut file).take(262145).read_to_end(&mut previous)?;
    if previous.len() > 262144 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    if !previous.is_empty() {
        let lease: Lease = serde_json::from_slice(&previous)?;
        lease.validate()?;
        recover(&mut file, &lease)?;
    }
    if port == 0 {
        return Ok(());
    }
    let lease = Lease {
        original: get()?,
        installed: Settings {
            flags: PROXY_TYPE_PROXY,
            server: format!("http=127.0.0.1:{port};https=127.0.0.1:{port}"),
            bypass: String::new(),
            pac: String::new(),
        },
    };
    lease.validate()?;
    let encoded = serde_json::to_vec(&lease)?;
    if encoded.len() > 262144 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    file.rewind()?;
    file.write_all(&encoded)?;
    file.sync_all()?;
    if let Err(error) = set(&lease.installed) {
        let _ = recover(&mut file, &lease);
        return Err(error);
    }
    // The pipe is owned by the daemon. Closing the GUI does not close it.
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let _ = std::io::stdin().read(&mut [0]);
        let _ = tx.send(());
    });
    let announced = writeln!(std::io::stdout(), "READY").and_then(|_| std::io::stdout().flush());
    if announced.is_ok() {
        loop {
            match rx.recv_timeout(Duration::from_secs(1)) {
                Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if !matches!(get(), Ok(current) if current == lease.installed) {
                        break;
                    }
                }
            }
        }
    }
    // A transient query/notification failure must not skip the restore attempt.
    for _ in 0..2 {
        if recover(&mut file, &lease).is_ok() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    recover(&mut file, &lease)
}
