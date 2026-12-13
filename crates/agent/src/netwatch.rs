//! Notices when this computer wakes from sleep or its network changes, and
//! gets connections going again without waiting for timeouts.
//!
//! * Sleep is detected from the wall clock: the check runs every few seconds,
//!   so a much larger gap between two checks means the process was frozen.
//! * A network change is a change in this computer's reachable addresses
//!   (Wi-Fi switched, cable plugged, VPN up or down).
//!
//! After waking, every cached peer connection is closed (they are dead or
//! about to be; transfers resume by themselves). After either event, LAN
//! discovery is restarted so other devices learn the new addresses, and
//! input-sharing links waiting to reconnect retry immediately.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use crate::Inner;

const CHECK_EVERY: Duration = Duration::from_secs(3);
/// A gap this much longer than expected counts as a sleep.
const SLEEP_GAP: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Change {
    Woke,
    Network,
}

/// What changed between two checks.
pub(crate) fn classify(
    gap: Duration,
    old_addrs: &[String],
    new_addrs: &[String],
) -> Option<Change> {
    if gap > CHECK_EVERY + SLEEP_GAP {
        Some(Change::Woke)
    } else if old_addrs != new_addrs {
        Some(Change::Network)
    } else {
        None
    }
}

pub(crate) async fn run(inner: Arc<Inner>) {
    let mut addrs = inner.reachable_addresses();
    let mut last = SystemTime::now();
    let mut tick = tokio::time::interval(CHECK_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            _ = inner.shutdown.notified() => return,
        }
        let now = SystemTime::now();
        // A clock set backwards gives an error here: treat it as no gap.
        let gap = now.duration_since(last).unwrap_or_default();
        last = now;
        let new_addrs = inner.reachable_addresses();
        let change = classify(gap, &addrs, &new_addrs);
        addrs = new_addrs;
        match change {
            None => continue,
            Some(Change::Woke) => {
                tracing::info!(asleep_secs = gap.as_secs(), "woke from sleep; reconnecting");
                let conns: Vec<_> = inner
                    .connections
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .drain()
                    .map(|(_, c)| c)
                    .collect();
                for c in conns {
                    c.close(b"resumed");
                }
            }
            Some(Change::Network) => {
                tracing::info!(addresses = ?addrs, "network changed");
            }
        }
        if inner.cfg().discovery_enabled
            && let Err(e) = inner.start_discovery()
        {
            tracing::warn!("restarting discovery failed: {e}");
        }
        inner.kvm.retry_links_now();
        inner.emit(noosync_ipc::Event::DevicesChanged);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_sleep_and_network_changes() {
        let a = vec!["192.168.1.2:1".to_string()];
        let b = vec!["10.0.0.2:1".to_string()];
        assert_eq!(classify(CHECK_EVERY, &a, &a), None);
        assert_eq!(classify(CHECK_EVERY, &a, &b), Some(Change::Network));
        assert_eq!(
            classify(Duration::from_secs(120), &a, &b),
            Some(Change::Woke),
            "a sleep wins over the address change it caused"
        );
        // A slow check (busy machine) is not a sleep.
        assert_eq!(classify(Duration::from_secs(10), &a, &a), None);
    }
}
