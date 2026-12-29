//! Bounded import helpers. No protocol, route matcher or persistent runtime here.
use super::*;

static FETCHING: AtomicBool = AtomicBool::new(false);
pub(super) fn fetching() -> bool {
    FETCHING.load(Ordering::Acquire)
}
struct FetchGuard;
impl Drop for FetchGuard {
    fn drop(&mut self) {
        FETCHING.store(false, Ordering::Release);
    }
}

/// Download inert profile bytes after explicit URL confirmation. No file is written.
/// # Safety
/// Input and output must be valid, nonoverlapping buffers for the supplied lengths.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pg_fetch_profile(
    url: *const u8,
    len: usize,
    out: *mut u8,
    capacity: usize,
) -> isize {
    guarded(|| {
        if out.is_null() || capacity != 1048576 {
            return TOO_SMALL;
        }
        let Some(url) =
            (unsafe { bytes(url, len, 4096) }).and_then(|b| std::str::from_utf8(b).ok())
        else {
            return ERROR;
        };
        if FETCHING.swap(true, Ordering::AcqRel) {
            return BUSY;
        }
        let _guard = FetchGuard;
        let current = match lifecycle::for_fetch() {
            Ok(current) => current,
            Err(code) => return code,
        };
        let result = if let Some(engine) = current {
            engine.runtime.block_on(async { tokio::select! {
                _ = engine.cancel.cancelled() => Err(passgo_core::Error::Config("PLATFORM_STOPPED")),
                result = passgo_core::subscription::bootstrap(url) => result,
            } })
        } else {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return ERROR;
            };
            runtime.block_on(passgo_core::subscription::bootstrap(url))
        };
        result
            .and_then(|data| passgo_core::config::document::with_source(&data, url))
            .map_or(ERROR, |text| unsafe {
                copy(text.as_bytes(), out, capacity)
            })
    })
}

/// Decode one unambiguous HTTPS QR from a bounded grayscale image. No network access.
/// # Safety
/// Input and output must be valid, nonoverlapping buffers for the supplied lengths.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pg_decode_qr(
    data: *const u8,
    len: usize,
    width: usize,
    height: usize,
    out: *mut u8,
    capacity: usize,
) -> isize {
    guarded(|| {
        if out.is_null()
            || capacity != 4096
            || width == 0
            || height == 0
            || width > 2048
            || height > 2048
            || width.checked_mul(height) != Some(len)
        {
            return ERROR;
        }
        let Some(data) = (unsafe { bytes(data, len, 1048576) }) else {
            return ERROR;
        };
        let mut decoder = quircs::Quirc::default();
        let mut result: Option<String> = None;
        for code in decoder.identify(width, height, data).flatten() {
            let Ok(decoded) = code.decode() else {
                continue;
            };
            let Ok(text) = std::str::from_utf8(&decoded.payload) else {
                continue;
            };
            if passgo_core::subscription::source(text).is_err() {
                continue;
            }
            if result.as_ref().is_some_and(|old| old != text) {
                return ERROR;
            }
            result = Some(text.into());
        }
        result.map_or(0, |text| unsafe { copy(text.as_bytes(), out, capacity) })
    })
}
