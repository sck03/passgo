//! Graceful age rotation affects new requests, never existing socket ownership.
use std::time::Duration;
const MAX_AGE: Duration = Duration::from_secs(30 * 60);
pub(super) fn eligible(age: Duration, explicit_dns: bool) -> bool {
    age < MAX_AGE && (!explicit_dns || age < Duration::from_secs(60))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn expired_connections_stop_accepting_new_requests_without_shortening_dns_identity() {
        assert!(eligible(MAX_AGE - Duration::from_nanos(1), false));
        assert!(!eligible(MAX_AGE, false));
        assert!(eligible(Duration::from_secs(59), true));
        assert!(!eligible(Duration::from_secs(60), true));
    }
}
