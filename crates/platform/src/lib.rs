//! Narrow C ABI for an OS-owned VPN lifecycle. No routing or protocol state in frontends.
//! The caller owns all buffers. Handles are generation IDs, never Rust pointers.
use passgo_control::{Command, Request, Response, VERSION};
use passgo_core::{client::Client, config::ClientConfig};
use std::{
    collections::HashMap,
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{runtime::Runtime, sync::mpsc};
use tokio_util::sync::CancellationToken;
mod packets;
pub use packets::{pg_input_batch, pg_output_batch};

const MAX_MESSAGE: usize = 65536;
const ERROR: isize = -1;
const BUSY: isize = -2;
const TOO_SMALL: isize = -3;
/// Read the immutable protocol catalogue without a core handle or runtime.
/// # Safety
/// The caller owns a writable buffer of capacity bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pg_protocol_catalog(out: *mut u8, capacity: usize) -> isize {
    guarded(|| {
        static CATALOG: std::sync::LazyLock<Vec<u8>> = std::sync::LazyLock::new(|| {
            serde_json::to_vec(&passgo_control::protocol_catalog())
                .expect("static protocol catalogue")
        });
        unsafe { copy(&CATALOG, out, capacity) }
    })
}
/// Pure classification; it neither accesses a core handle nor creates a runtime.
/// # Safety
/// The name buffer must be valid for len bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pg_control_kind(name: *const u8, len: usize) -> isize {
    guarded(|| {
        let Some(name) =
            (unsafe { bytes(name, len, 64) }).and_then(|b| std::str::from_utf8(b).ok())
        else {
            return ERROR;
        };
        passgo_control::operation_kind(name) as isize
    })
}
/// Return an empty diagnostic on a valid reply, otherwise a shared fixed message.
/// # Safety
/// All buffers must be valid, nonoverlapping and live throughout this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pg_control_validate(
    request: *const u8,
    request_len: usize,
    reply: *const u8,
    reply_len: usize,
    out: *mut u8,
    capacity: usize,
) -> isize {
    guarded(|| {
        let request = (unsafe { bytes(request, request_len, MAX_MESSAGE) })
            .and_then(|b| serde_json::from_slice::<Request>(b).ok());
        let reply = (unsafe { bytes(reply, reply_len, MAX_MESSAGE) })
            .and_then(|b| serde_json::from_slice::<Response>(b).ok());
        let message = match (request, reply) {
            (Some(request), Some(reply)) if request.version == VERSION => {
                reply.validate_for(&request.command).err().unwrap_or("")
            }
            _ => "控制回执不完整，请只读核对",
        };
        unsafe { copy(message.as_bytes(), out, capacity) }
    })
}
mod lifecycle;
use lifecycle::{Lease, engine, stop};
mod diagnostics;
mod profile;

/// Begin an independent startup attempt before reading platform credentials.
#[unsafe(no_mangle)]
pub extern "C" fn pg_lifecycle_begin() -> u64 {
    catch_unwind(diagnostics::begin).unwrap_or(0)
}

/// Record only a catalogue event and an optional numeric OS error. No free text.
#[unsafe(no_mangle)]
pub extern "C" fn pg_lifecycle_record(attempt: u64, code: u32, os_code: i32) -> isize {
    guarded(|| {
        if diagnostics::record(attempt, code, os_code) {
            0
        } else {
            ERROR
        }
    })
}

/// Read bounded diagnostics even when startup failed or the engine has stopped.
/// # Safety
/// out must be writable for capacity bytes. Capacity must be 32768.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pg_lifecycle_diagnostics(out: *mut u8, capacity: usize) -> isize {
    guarded(|| {
        if capacity != diagnostics::CAPACITY {
            return TOO_SMALL;
        }
        unsafe { copy(&diagnostics::snapshot(), out, capacity) }
    })
}

/// Validate or commit a bounded complete profile. Empty expected revision previews.
/// # Safety
/// All buffers must be valid, nonoverlapping and live throughout this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pg_import_profile(
    path: *const u8,
    path_len: usize,
    data: *const u8,
    len: usize,
    expected: *const u8,
    expected_len: usize,
    candidate: *const u8,
    candidate_len: usize,
    out: *mut u8,
    capacity: usize,
) -> isize {
    guarded(|| {
        if out.is_null() || capacity != MAX_MESSAGE {
            return TOO_SMALL;
        }
        let Some(path) =
            (unsafe { bytes(path, path_len, 4096) }).and_then(|b| std::str::from_utf8(b).ok())
        else {
            return ERROR;
        };
        let Some(data) = (unsafe { bytes(data, len, 1048576) }) else {
            return ERROR;
        };
        let result = if expected_len == 0 {
            passgo_core::config::import::preview(Path::new(path), data)
        } else {
            let Some(expected) = (unsafe { bytes(expected, expected_len, 64) })
                .and_then(|b| std::str::from_utf8(b).ok())
            else {
                return ERROR;
            };
            let Some(candidate) = (unsafe { bytes(candidate, candidate_len, 64) })
                .and_then(|b| std::str::from_utf8(b).ok())
            else {
                return ERROR;
            };
            passgo_core::config::import::commit(Path::new(path), data, expected, candidate)
        };
        let value = match result {
            Ok(value) => value,
            Err(error) => serde_json::json!({"error":match error {
                passgo_core::Error::Config(code) => code, _ => "PROFILE_IMPORT_FAILED"
            }}),
        };
        let Ok(response) = serde_json::to_vec(&value) else {
            return ERROR;
        };
        unsafe { copy(&response, out, capacity) }
    })
}

/// Offline profile access. Mutations take the same file-owner lock as pg_start.
/// No runtime or sockets are created. Output is bounded to MAX_MESSAGE.
/// # Safety
/// Buffers must be valid, nonoverlapping and live throughout this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pg_profile(
    path: *const u8,
    path_len: usize,
    request: *const u8,
    len: usize,
    out: *mut u8,
    capacity: usize,
) -> isize {
    guarded(|| {
        if out.is_null() || capacity != MAX_MESSAGE {
            return TOO_SMALL;
        }
        let Some(path) =
            (unsafe { bytes(path, path_len, 4096) }).and_then(|b| std::str::from_utf8(b).ok())
        else {
            return ERROR;
        };
        let Some(request) = (unsafe { bytes(request, len, MAX_MESSAGE) }) else {
            return ERROR;
        };
        let response = passgo_core::config::editor::request(Path::new(path), request);
        unsafe { copy(&response, out, capacity) }
    })
}

struct Engine {
    attempt: u64,
    runtime: Runtime,
    client: Arc<Client>,
    cancel: CancellationToken,
    input: mpsc::Sender<Vec<u8>>,
    output: tokio::sync::Mutex<passgo_net::PacketOutput>,
    mtu: usize,
    settings: Vec<u8>,
    // Last field: only free the slot once the runtime and all resources have dropped.
    lease: Lease,
}
impl Drop for Engine {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.client.cancellation().cancel();
    }
}
fn guarded(f: impl FnOnce() -> isize) -> isize {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(ERROR)
}
// SAFETY: only called after the ABI entry point validates a caller-owned buffer.
unsafe fn bytes<'a>(data: *const u8, len: usize, max: usize) -> Option<&'a [u8]> {
    if data.is_null() || len == 0 || len > max {
        return None;
    }
    Some(unsafe { std::slice::from_raw_parts(data, len) })
}
unsafe fn copy(data: &[u8], out: *mut u8, capacity: usize) -> isize {
    // Each ABI validates its own capacity before calling this buffer primitive.
    if out.is_null() {
        return ERROR;
    }
    if data.len() > capacity {
        return TOO_SMALL;
    }
    unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), out, data.len()) };
    data.len() as isize
}

/// Start exactly one runtime in this process. Returns a positive handle or -1/-2.
/// Credentials are a bounded JSON object mapping token_env names to 64 hex digits.
/// # Safety
/// Both input pointers must be readable for their respective lengths for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pg_start(
    attempt: u64,
    path: *const u8,
    path_len: usize,
    credentials: *const u8,
    credentials_len: usize,
) -> i64 {
    let result = catch_unwind(AssertUnwindSafe(|| {
        if !diagnostics::valid(attempt) {
            return ERROR;
        }
        let Some(path) =
            (unsafe { bytes(path, path_len, 4096) }).and_then(|b| std::str::from_utf8(b).ok())
        else {
            diagnostics::record(attempt, 3, 0);
            return ERROR;
        };
        let Some(secrets) = (unsafe { bytes(credentials, credentials_len, 16384) }) else {
            diagnostics::record(attempt, 2, 0);
            return ERROR;
        };
        let Ok(tokens) = serde_json::from_slice::<HashMap<String, String>>(secrets) else {
            diagnostics::record(attempt, 2, 0);
            return ERROR;
        };
        if tokens.len() > 16
            || tokens.iter().any(|(name, token)| {
                name.len() > 128
                    || token.len() != 64
                    || !token.bytes().all(|b| b.is_ascii_hexdigit())
            })
        {
            diagnostics::record(attempt, 2, 0);
            return ERROR;
        }
        let lease = match Lease::reserve() {
            Ok(lease) => lease,
            Err(code) => {
                diagnostics::record(attempt, 4, 0);
                return code;
            }
        };
        diagnostics::record(attempt, 5, 0);
        let config = match ClientConfig::load(Path::new(path)) {
            Ok(config) => config,
            Err(error) => {
                diagnostics::failure(attempt, 6, &error);
                return ERROR;
            }
        };
        let Some(tun) = &config.tun else {
            diagnostics::record(attempt, 7, 0);
            return ERROR;
        };
        // Always capture both families. An unconfigured family must never escape the VPN.
        let Some(ipv6) = tun.ipv6 else {
            diagnostics::record(attempt, 8, 0);
            return ERROR;
        };
        if !tun.dns_hijack || config.dns.is_none() {
            diagnostics::record(attempt, 9, 0);
            return ERROR;
        }
        let Ok((dns4, dns6)) = tun.dns_peers() else {
            diagnostics::record(attempt, 10, 0);
            return ERROR;
        };
        let mtu = tun.mtu as usize;
        let Ok(settings) = serde_json::to_vec(&serde_json::json!({
            "version": 1, "mtu": mtu,
            "ipv4": tun.ipv4.addr().to_string(), "ipv4_prefix": tun.ipv4.prefix_len(),
            "ipv6": ipv6.addr().to_string(), "ipv6_prefix": ipv6.prefix_len(),
            "dns4": dns4.to_string(), "dns6": dns6.to_string()
        })) else {
            diagnostics::record(attempt, 21, 0);
            return ERROR;
        };
        diagnostics::record(attempt, 11, 0);
        let runtime = match tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(8)
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(error) => {
                diagnostics::record(attempt, 12, error.raw_os_error().unwrap_or(0));
                return ERROR;
            }
        };
        diagnostics::record(attempt, 13, 0);
        let client = {
            let _entered = runtime.enter();
            match Client::from_file_with_credentials(
                Path::new(path),
                Arc::new(move |name| tokens.get(name).cloned()),
            ) {
                Ok(client) => client,
                Err(error) => {
                    diagnostics::failure(attempt, 14, &error);
                    return ERROR;
                }
            }
        };
        // pg_profile may race a start in the same process. The daemon now owns
        // the file; reject if platform settings were derived from an older read.
        let owned = client.config();
        if owned.tun != config.tun
            || owned.listen != config.listen
            || owned.dns.as_ref().map(|d| d.listen) != config.dns.as_ref().map(|d| d.listen)
        {
            diagnostics::record(attempt, 15, 0);
            return ERROR;
        }
        let Ok((port, runner)) = passgo_net::packet_port(client.clone(), mtu) else {
            diagnostics::record(attempt, 16, 0);
            return ERROR;
        };
        let cancel = CancellationToken::new();
        // Updaters use the same loopback SOCKS path, routing and budget on every OS.
        // Bind all endpoints before publishing a handle; a partial startup is an error.
        diagnostics::record(attempt, 17, 0);
        let listeners = runtime.block_on(async {
            let mut listeners = Vec::new();
            for address in &config.listen {
                listeners.push(tokio::net::TcpListener::bind(address).await?);
            }
            Ok::<_, std::io::Error>(listeners)
        });
        let listeners = match listeners {
            Ok(listeners) => listeners,
            Err(error) => {
                diagnostics::record(attempt, 18, error.raw_os_error().unwrap_or(0));
                return ERROR;
            }
        };
        for listener in listeners {
            let c = client.clone();
            let stop = cancel.clone();
            runtime.spawn(async move {
                let result = passgo_core::socks::serve(listener, c.clone(), stop.clone()).await;
                if !stop.is_cancelled() {
                    if let Err(error) = result {
                        diagnostics::failure(attempt, 27, &error);
                    } else {
                        diagnostics::record(attempt, 27, 0);
                    }
                }
                stop.cancel();
                c.cancellation().cancel();
            });
        }
        let c = client.clone();
        let stop = cancel.clone();
        runtime.spawn(async move {
            let result = runner.run(true, stop.clone()).await;
            if !stop.is_cancelled() {
                if let Err(error) = result {
                    diagnostics::failure(attempt, 26, &passgo_core::Error::Io(error));
                } else {
                    diagnostics::record(attempt, 26, 0);
                }
            }
            stop.cancel();
            let _ = c
                .command(Command::Stop {
                    expected_instance: c.snapshot().instance,
                    expected_generation: c.snapshot().generation,
                })
                .await;
        });
        let c = client.clone();
        let stop = cancel.clone();
        runtime.spawn(async move {
            c.run_rule_updates(stop).await;
        });
        let c = client.clone();
        let stop = cancel.clone();
        runtime.spawn(async move {
            c.run_subscription_updates(stop).await;
        });
        let id = lifecycle::publish(Engine {
            attempt,
            runtime,
            client,
            cancel,
            input: port.input,
            output: tokio::sync::Mutex::new(port.output),
            mtu,
            settings,
            lease,
        });
        diagnostics::record(attempt, if id > 0 { 19 } else { 14 }, 0);
        id
    }));
    result.unwrap_or_else(|_| {
        guarded(|| {
            diagnostics::record(attempt, 34, 0);
            ERROR
        })
    }) as i64
}

/// Stop the OS tunnel before releasing its core. Stale handles have no effect.
/// BUSY means outstanding calls are draining; cleanup continues without another stop call.
#[unsafe(no_mangle)]
pub extern "C" fn pg_stop(id: u64) -> isize {
    guarded(|| {
        let attempt = lifecycle::attempt(id);
        if let Some(attempt) = attempt {
            diagnostics::record(attempt, 28, 0);
        }
        let result = stop(id, Duration::from_secs(2));
        if let Some(attempt) = attempt {
            diagnostics::record(
                attempt,
                match result {
                    0 => 29,
                    BUSY => 30,
                    _ => 31,
                },
                0,
            );
        }
        result
    })
}

/// # Safety
/// out must be writable for capacity bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pg_settings(id: u64, out: *mut u8, capacity: usize) -> isize {
    guarded(|| engine(id).map_or(ERROR, |e| unsafe { copy(&e.settings, out, capacity) }))
}

/// Executes the same versioned request used by CLI and Windows. No secrets returned.
/// # Safety
/// Input and output buffers must be valid, nonoverlapping, and live throughout the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pg_command(
    id: u64,
    request: *const u8,
    len: usize,
    out: *mut u8,
    capacity: usize,
) -> isize {
    guarded(|| {
        if out.is_null() || capacity != MAX_MESSAGE {
            return TOO_SMALL;
        }
        let Some(e) = engine(id) else {
            return ERROR;
        };
        let Some(request) = (unsafe { bytes(request, len, MAX_MESSAGE) })
            .and_then(|b| serde_json::from_slice::<Request>(b).ok())
        else {
            return ERROR;
        };
        if request.version != VERSION {
            return ERROR;
        }
        let response = match request.command {
            Command::Start { .. } | Command::Stop { .. } | Command::Apply { .. } | Command::ApplyFile { .. } => Response::error("USE_PLATFORM_LIFECYCLE"),
            command => e.runtime.block_on(async {
                tokio::select! { biased;
                    _ = e.cancel.cancelled() => Response::error("PLATFORM_STOPPED"),
                    result = tokio::time::timeout(Duration::from_secs(35), e.client.command(command)) => result.unwrap_or_else(|_| Response::error("TIMEOUT")),
                }
            }),
        };
        match serde_json::to_vec(&response) {
            Ok(data) => unsafe { copy(&data, out, capacity) },
            Err(_) => ERROR,
        }
    })
}

/// Notify a real OS path change. Does not advance the configuration generation.
#[unsafe(no_mangle)]
pub extern "C" fn pg_network_changed(id: u64) -> isize {
    guarded(|| {
        let Some(e) = engine(id) else {
            return ERROR;
        };
        e.runtime.block_on(async {
            tokio::select! { biased;
                _ = e.cancel.cancelled() => ERROR,
                result = e.client.network_changed() => if result.is_ok() { 0 } else { ERROR },
            }
        })
    })
}

#[cfg(test)]
mod tests;
/// Platform memory pressure reclaims only reconstructible caches.
#[unsafe(no_mangle)]
pub extern "C" fn pg_memory_pressure(id: u64, level: u8) -> isize {
    guarded(|| {
        let Some(e) = engine(id) else {
            return ERROR;
        };
        e.runtime.block_on(async {tokio::select! {biased;
            _=e.cancel.cancelled()=>ERROR,
            result=tokio::time::timeout(Duration::from_secs(2),e.client.memory_pressure(level))=>match result {
                Ok(Ok(()))=>0,Ok(Err(passgo_core::Error::Config("CONTROL_BUSY")))=>BUSY,_=>ERROR,
            },
        }})
    })
}
