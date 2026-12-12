//! LAN discovery over mDNS / DNS-SD (`_noosync._udp.local.`).
//!
//! Discovery is **informational only**: a discovery record is unauthenticated
//! and anyone on the LAN can forge one. Callers must connect with the
//! advertised device ID as the *expected* peer identity, so a forged record
//! can at worst point to a host that then fails TLS identity verification.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;

use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use noosync_identity::DeviceId;
use tokio::sync::mpsc;

pub const SERVICE_TYPE: &str = "_noosync._udp.local.";

#[derive(Debug, thiserror::Error)]
pub enum DiscoveryError {
    #[error("mDNS error: {0}")]
    Mdns(#[from] mdns_sd::Error),
    #[error("could not start discovery thread: {0}")]
    Thread(#[from] std::io::Error),
}

/// What this device advertises.
#[derive(Debug, Clone)]
pub struct Advertisement {
    pub device_id: DeviceId,
    pub name: String,
    pub port: u16,
    pub version: String,
    pub platform: String,
}

/// A peer seen on the network (unauthenticated claims).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Announcement {
    pub device_id: DeviceId,
    pub name: String,
    pub addresses: Vec<IpAddr>,
    pub port: u16,
    pub version: String,
    pub platform: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscoveryEvent {
    Found(Announcement),
    Lost(DeviceId),
}

/// Running advertisement + browser. Dropping it shuts mDNS down.
pub struct Discovery {
    daemon: ServiceDaemon,
    fullname: String,
    _thread: Arc<std::thread::JoinHandle<()>>,
}

impl std::fmt::Debug for Discovery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Discovery")
            .field("fullname", &self.fullname)
            .finish()
    }
}

impl Discovery {
    /// Advertise `ad` and report other Noosync devices to `events`.
    pub fn start(
        ad: &Advertisement,
        events: mpsc::Sender<DiscoveryEvent>,
    ) -> Result<Self, DiscoveryError> {
        let daemon = ServiceDaemon::new()?;
        let instance = ad.device_id.to_string();
        let host = format!("noosync-{}.local.", instance[..16].to_ascii_lowercase());
        let name: String = ad.name.chars().take(100).collect();
        let props = [
            ("id", instance.as_str()),
            ("name", name.as_str()),
            ("ver", ad.version.as_str()),
            ("os", ad.platform.as_str()),
        ];
        let info = ServiceInfo::new(SERVICE_TYPE, &instance, &host, "", ad.port, &props[..])?
            .enable_addr_auto();
        let fullname = info.get_fullname().to_string();
        daemon.register(info)?;
        let receiver = daemon.browse(SERVICE_TYPE)?;
        let own = ad.device_id;
        let thread = std::thread::Builder::new()
            .name("noosync-mdns".into())
            .spawn(move || browse_loop(&receiver, &events, own))?;
        tracing::info!(%fullname, port = ad.port, "mDNS advertisement registered");
        Ok(Self {
            daemon,
            fullname,
            _thread: Arc::new(thread),
        })
    }

    /// Withdraw the advertisement (sends goodbye packets) and stop.
    pub fn shutdown(&self) {
        if let Ok(rx) = self.daemon.unregister(&self.fullname) {
            let _ = rx.recv_timeout(std::time::Duration::from_secs(1));
        }
        if let Ok(rx) = self.daemon.shutdown() {
            let _ = rx.recv_timeout(std::time::Duration::from_secs(1));
        }
    }
}

impl Drop for Discovery {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Deduplicate and order advertised addresses for connection attempts.
///
/// IPv6 link-local addresses are dropped because they are unusable without
/// an interface scope. Private/global IPv4 comes first, then IPv6, then
/// loopback (useful only for several agents on one host).
pub fn usable_addresses(addrs: impl IntoIterator<Item = IpAddr>) -> Vec<IpAddr> {
    let mut out: Vec<IpAddr> = addrs
        .into_iter()
        .filter(|a| match a {
            IpAddr::V6(v6) => (v6.segments()[0] & 0xffc0) != 0xfe80 && !v6.is_unspecified(),
            IpAddr::V4(v4) => !v4.is_unspecified() && !v4.is_link_local(),
        })
        .collect();
    out.sort_by_key(|a| (a.is_loopback(), !a.is_ipv4(), *a));
    out.dedup();
    out
}

fn device_from_fullname(fullname: &str) -> Option<DeviceId> {
    fullname.split('.').next()?.parse().ok()
}

fn browse_loop(
    receiver: &mdns_sd::Receiver<ServiceEvent>,
    events: &mpsc::Sender<DiscoveryEvent>,
    own: DeviceId,
) {
    // Remember which instances we reported so removals map to device IDs.
    let mut known: HashMap<String, DeviceId> = HashMap::new();
    while let Ok(event) = receiver.recv() {
        let out = match event {
            ServiceEvent::ServiceResolved(info) => {
                let Some(id) = device_from_fullname(info.get_fullname()) else {
                    continue;
                };
                // The TXT id must agree with the instance name.
                if info.get_property_val_str("id") != Some(id.to_string().as_str()) || id == own {
                    continue;
                }
                let addresses = usable_addresses(
                    info.get_addresses()
                        .iter()
                        .map(mdns_sd::ScopedIp::to_ip_addr),
                );
                known.insert(info.get_fullname().to_string(), id);
                DiscoveryEvent::Found(Announcement {
                    device_id: id,
                    name: info
                        .get_property_val_str("name")
                        .unwrap_or("unknown")
                        .to_string(),
                    addresses,
                    port: info.get_port(),
                    version: info.get_property_val_str("ver").unwrap_or("").to_string(),
                    platform: info.get_property_val_str("os").unwrap_or("").to_string(),
                })
            }
            ServiceEvent::ServiceRemoved(_, fullname) => match known.remove(&fullname) {
                Some(id) => DiscoveryEvent::Lost(id),
                None => continue,
            },
            _ => continue,
        };
        if events.blocking_send(out).is_err() {
            break;
        }
    }
    tracing::debug!("mDNS browse loop finished");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn address_filtering() {
        let addrs: Vec<IpAddr> = [
            "fe80::1",
            "fe80::1",
            "127.0.0.1",
            "192.168.1.5",
            "2001:db8::1",
            "169.254.1.1",
            "192.168.1.5",
            "10.0.0.2",
        ]
        .iter()
        .map(|s| s.parse().unwrap())
        .collect();
        let out: Vec<String> = usable_addresses(addrs)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(out, ["10.0.0.2", "192.168.1.5", "2001:db8::1", "127.0.0.1"]);
    }

    #[test]
    fn fullname_parsing() {
        let id = DeviceId::from_bytes([5; 32]);
        let full = format!("{id}.{SERVICE_TYPE}");
        assert_eq!(device_from_fullname(&full), Some(id));
        assert_eq!(device_from_fullname("bogus._noosync._udp.local."), None);
    }

    /// Requires a multicast-capable interface; run with `--ignored`.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a multicast-capable network"]
    async fn two_instances_find_each_other() {
        let (tx_a, mut rx_a) = mpsc::channel(16);
        let (tx_b, _rx_b) = mpsc::channel(16);
        let a = DeviceId::from_bytes([1; 32]);
        let b = DeviceId::from_bytes([2; 32]);
        let ad = |id, port| Advertisement {
            device_id: id,
            name: format!("test-{port}"),
            port,
            version: "0".into(),
            platform: "test".into(),
        };
        let _da = Discovery::start(&ad(a, 40001), tx_a).unwrap();
        let _db = Discovery::start(&ad(b, 40002), tx_b).unwrap();
        let found = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                if let Some(DiscoveryEvent::Found(ann)) = rx_a.recv().await {
                    if ann.device_id == b {
                        return ann;
                    }
                }
            }
        })
        .await
        .expect("peer not discovered within 10 s");
        assert_eq!(found.port, 40002);
        assert!(!found.addresses.is_empty());
    }
}
