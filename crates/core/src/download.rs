//! Bounded retries and progress for read-only management GETs, never proxy replay.
use std::{sync::Arc, time::Duration};
use tokio::time::Instant;

#[cfg(test)]
#[path = "download_tests.rs"]
mod tests;

pub const MAX_ATTEMPTS: u8 = 3;
#[derive(Clone, Copy)]
pub enum Stage {
    Started,
    Progress,
    Retry,
    Complete,
    Failed,
}
#[derive(Clone, Copy)]
pub struct Progress {
    pub resource: &'static str,
    pub stage: Stage,
    pub attempt: u8,
    pub received: usize,
    pub total: Option<usize>,
    pub cause: &'static str,
}
impl Progress {
    pub fn log_record(&self) -> String {
        let stage = match self.stage {
            Stage::Started => "STARTED",
            Stage::Progress => "PROGRESS",
            Stage::Retry => "RETRY",
            Stage::Complete => "COMPLETE",
            Stage::Failed => "FAILED",
        };
        format!(
            "DOWNLOAD_{stage} resource={} attempt={} attempts={MAX_ATTEMPTS} received={} total={} cause={}",
            self.resource,
            self.attempt,
            self.received,
            self.total
                .map_or_else(|| "unknown".into(), |total| total.to_string()),
            self.cause
        )
    }
}
pub type Observer = Arc<dyn Fn(Progress) + Send + Sync>;
#[derive(Clone, Copy, Debug)]
pub(crate) enum Failure {
    Request,
    Refused,
    Timeout,
    Interrupted,
    TooLarge,
    Incomplete,
}
impl Failure {
    fn code(self) -> &'static str {
        match self {
            Self::Request => "REQUEST",
            Self::Refused => "REFUSED",
            Self::Timeout => "TIMEOUT",
            Self::Interrupted => "INTERRUPTED",
            Self::TooLarge => "TOO_LARGE",
            Self::Incomplete => "INCOMPLETE",
        }
    }
}
struct AttemptFailure {
    reason: Failure,
    retry: bool,
    delay: Duration,
}
impl AttemptFailure {
    fn terminal(reason: Failure) -> Self {
        Self {
            reason,
            retry: false,
            delay: Duration::ZERO,
        }
    }
}
fn request_failure(error: reqwest::Error, retry_connect: bool) -> AttemptFailure {
    // SOCKS refusal cannot distinguish DENIED or an ambiguous proxy OPEN, so
    // those connect failures are terminal. A verified HTTP GET body can restart.
    let connect = error.is_connect();
    let retry = if connect {
        if !retry_connect {
            false
        } else {
            let mut source: Option<&(dyn std::error::Error + 'static)> = Some(&error);
            let mut transient = error.is_timeout();
            for _ in 0..8 {
                let Some(current) = source else {
                    break;
                };
                if let Some(io) = current.downcast_ref::<std::io::Error>() {
                    transient |= matches!(
                        io.kind(),
                        std::io::ErrorKind::ConnectionRefused
                            | std::io::ErrorKind::ConnectionReset
                            | std::io::ErrorKind::ConnectionAborted
                            | std::io::ErrorKind::TimedOut
                            | std::io::ErrorKind::UnexpectedEof
                            | std::io::ErrorKind::BrokenPipe
                    );
                    if matches!(
                        io.kind(),
                        std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::InvalidData
                    ) {
                        transient = false;
                        break;
                    }
                }
                source = current.source();
            }
            transient
        }
    } else {
        error.is_timeout() || error.is_body()
    };
    AttemptFailure {
        reason: if error.is_timeout() {
            Failure::Timeout
        } else {
            Failure::Request
        },
        retry,
        delay: Duration::ZERO,
    }
}
pub(crate) async fn get(
    http: &reqwest::Client,
    url: reqwest::Url,
    limit: usize,
    timeout: Duration,
    retry_connect: bool,
    observer: Option<Observer>,
    resource: &'static str,
) -> Result<Vec<u8>, Failure> {
    let deadline = Instant::now() + timeout;
    let mut progress = Progress {
        resource,
        stage: Stage::Started,
        attempt: 1,
        received: 0,
        total: None,
        cause: "NONE",
    };
    let report = |progress: Progress| {
        if let Some(observer) = &observer {
            observer(progress);
        }
    };
    for attempt in 1..=MAX_ATTEMPTS {
        progress.attempt = attempt;
        progress.received = 0;
        progress.total = None;
        progress.stage = Stage::Started;
        progress.cause = "NONE";
        report(progress);
        let work = async {
            let mut response = http
                .get(url.clone())
                .send()
                .await
                .map_err(|error| request_failure(error, retry_connect))?;
            let status = response.status();
            if status != reqwest::StatusCode::OK {
                let retry = status.is_server_error() || matches!(status.as_u16(), 408 | 429);
                let delay = response
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.parse::<u64>().ok())
                    .map(|seconds| Duration::from_secs(seconds.min(10)))
                    .unwrap_or_default();
                return Err(AttemptFailure {
                    reason: if status.is_success() || status.is_redirection() {
                        Failure::Incomplete
                    } else {
                        Failure::Refused
                    },
                    retry,
                    delay,
                });
            }
            if response
                .content_length()
                .is_some_and(|length| length > limit as u64)
            {
                return Err(AttemptFailure::terminal(Failure::TooLarge));
            }
            progress.total = response
                .content_length()
                .and_then(|total| usize::try_from(total).ok());
            progress.stage = Stage::Progress;
            report(progress);
            let mut next_report = Instant::now() + Duration::from_secs(5);
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|error| AttemptFailure {
                reason: if error.is_timeout() {
                    Failure::Timeout
                } else {
                    Failure::Interrupted
                },
                // reqwest chunk() wraps truncated HTTP bodies as Decode errors;
                // this is body I/O, before configuration or digest validation.
                retry: error.is_timeout() || error.is_body() || error.is_decode(),
                delay: Duration::ZERO,
            })? {
                if chunk.len() > limit.saturating_sub(bytes.len()) {
                    return Err(AttemptFailure::terminal(Failure::TooLarge));
                }
                bytes.extend_from_slice(&chunk);
                progress.received = bytes.len();
                if Instant::now() >= next_report {
                    report(progress);
                    next_report = Instant::now() + Duration::from_secs(5);
                }
            }
            Ok(bytes)
        };
        let result = tokio::time::timeout_at(deadline, work)
            .await
            .unwrap_or_else(|_| Err(AttemptFailure::terminal(Failure::Timeout)));
        match result {
            Ok(bytes) => {
                progress.stage = Stage::Complete;
                progress.received = bytes.len();
                progress.total = Some(bytes.len());
                report(progress);
                return Ok(bytes);
            }
            Err(failure) => {
                progress.cause = failure.reason.code();
                let delay = failure.delay.max(Duration::from_secs(u64::from(attempt)));
                if !failure.retry || attempt == MAX_ATTEMPTS || Instant::now() + delay >= deadline {
                    progress.stage = Stage::Failed;
                    report(progress);
                    return Err(failure.reason);
                }
                progress.stage = Stage::Retry;
                report(progress);
                tokio::time::sleep_until(Instant::now() + delay).await;
            }
        }
    }
    Err(Failure::Request)
}
