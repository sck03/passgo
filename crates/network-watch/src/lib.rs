//! Read-only host network notifications. Carries no routes, addresses or identifiers to core.
use std::{io, time::Duration};
#[cfg(any(target_os = "linux", test))]
mod linux_address;
#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod platform;
#[cfg(windows)]
#[allow(unsafe_code)]
#[path = "windows.rs"]
mod platform;
#[cfg(not(any(windows, target_os = "linux")))]
mod platform {
    use std::io;
    pub struct Source;
    impl Source {
        pub fn new() -> io::Result<Self> {
            Err(io::ErrorKind::Unsupported.into())
        }
        pub async fn next(&mut self) -> io::Result<()> {
            Err(io::ErrorKind::Unsupported.into())
        }
    }
}
pub struct NetworkWatcher(platform::Source);
impl NetworkWatcher {
    pub fn new() -> io::Result<Self> {
        platform::Source::new().map(Self)
    }
    pub async fn changed(&mut self) -> io::Result<()> {
        self.0.next().await?;
        // Fixed deadline even under continuous churn. No idle timer or active probes.
        let deadline = tokio::time::sleep(Duration::from_millis(300));
        tokio::pin!(deadline);
        loop {
            tokio::select! { biased;
                _ = &mut deadline => return Ok(()),
                result = self.0.next() => result?,
            }
        }
    }
}
#[cfg(all(test, any(windows, target_os = "linux")))]
mod tests {
    #[tokio::test]
    async fn subscribe_and_drop_twice_without_modifying_interfaces() {
        for _ in 0..2 {
            drop(super::NetworkWatcher::new().expect("read-only subscription"));
        }
    }
}
