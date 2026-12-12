//! Links shared between devices ("send this tab to my other computer").
//!
//! A link is only shown to the receiving user; nothing is opened
//! automatically. Sending needs the `TRANSFER` permission on the receiver,
//! like files. Only `http`/`https` URLs without control characters are
//! accepted, at most 4 KiB, and the newest 50 are kept in memory.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use noosync_identity::DeviceId;
use noosync_ipc::{Event, LinkInfo};
use noosync_network::{RecvStream, SendStream};
use noosync_protocol::pb::{self, envelope::Body};
use noosync_protocol::{read_envelope, write_envelope};

use crate::{AgentError, Inner};

const MAX_URL: usize = 4096;
const MAX_TITLE: usize = 300;
const KEEP: usize = 50;

#[derive(Default)]
pub struct LinkStore {
    links: Mutex<VecDeque<LinkInfo>>,
}

impl LinkStore {
    pub fn list(&self) -> Vec<LinkInfo> {
        self.links
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    pub fn dismiss(&self, id: &str) {
        self.links
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|l| l.id != id);
    }

    fn push(&self, l: LinkInfo) {
        let mut q = self.links.lock().unwrap_or_else(|e| e.into_inner());
        q.push_front(l);
        q.truncate(KEEP);
    }
}

/// `Some(clean url)` if `url` is an acceptable http(s) link.
pub fn validate_url(url: &str) -> Option<String> {
    let url = url.trim();
    let lower = url.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))?;
    let ok = !url.is_empty()
        && url.len() <= MAX_URL
        && !rest.is_empty()
        && !rest.starts_with('/')
        && !url.chars().any(|c| c.is_control() || c.is_whitespace());
    ok.then(|| url.to_string())
}

fn clean_title(t: &str) -> String {
    t.chars()
        .filter(|c| !c.is_control())
        .take(MAX_TITLE)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Peer side: a `LinkShare` arrived (the caller checked `TRANSFER`).
pub async fn receive(
    inner: Arc<Inner>,
    peer: DeviceId,
    mut send: SendStream,
    l: pb::LinkShare,
) -> Result<(), AgentError> {
    let Some(url) = validate_url(&l.url) else {
        write_envelope(
            &mut send,
            &pb::Envelope::error(pb::ErrorCode::BadRequest, "only http(s) links are accepted"),
        )
        .await?;
        let _ = send.finish();
        return Ok(());
    };
    let name = inner
        .trust
        .get(peer)
        .ok()
        .flatten()
        .map_or_else(|| peer.short(), |d| d.name);
    let id = noosync_core::util::random_bytes::<8>()
        .map(|b| b.iter().map(|x| format!("{x:02x}")).collect::<String>())
        .unwrap_or_else(|_| format!("{}", inner.now_us()));
    let info = LinkInfo {
        id,
        device_id: peer.to_string(),
        name,
        url,
        title: clean_title(&l.title),
        received_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
    };
    let _ = inner.trust.audit(Some(peer), "link_received", &info.url);
    // From the user's own device a link opens right away ("move a tab").
    // Only validated http(s) URLs get here; nothing else is ever opened.
    if inner.trust.is_own(peer).unwrap_or(false) && inner.cfg().links.auto_open_own {
        // Already open: nothing left to offer.
        open_in_browser(&info.url);
    } else {
        inner.links.push(info.clone());
        inner.emit(Event::LinkReceived(info));
    }
    write_envelope(&mut send, &pb::Envelope::new(Body::LinkAck(pb::LinkAck {}))).await?;
    let _ = send.finish();
    Ok(())
}

/// Local side: offer `url` to `peer`.
pub async fn send(
    inner: &Arc<Inner>,
    peer: DeviceId,
    url: &str,
    title: Option<String>,
) -> Result<(), AgentError> {
    if !inner.trust.is_trusted(peer)? {
        return Err(AgentError::NotPaired(peer.short()));
    }
    let url = validate_url(url)
        .ok_or_else(|| AgentError::Invalid("only http:// and https:// links can be sent".into()))?;
    let conn = crate::connections::connect_to(inner, peer).await?;
    let (mut s, mut r): (SendStream, RecvStream) = conn.open_bi().await?;
    write_envelope(
        &mut s,
        &pb::Envelope::new(Body::LinkShare(pb::LinkShare {
            url: url.clone(),
            title: clean_title(title.as_deref().unwrap_or_default()),
        })),
    )
    .await?;
    let _ = s.finish();
    let env = tokio::time::timeout(Duration::from_secs(10), read_envelope(&mut r))
        .await
        .map_err(|_| AgentError::Timeout("link"))??;
    match env.body {
        Some(Body::LinkAck(_)) => {
            let _ = inner.trust.audit(Some(peer), "link_sent", &url);
            Ok(())
        }
        Some(Body::Error(e)) => Err(AgentError::Peer {
            code: pb::ErrorCode::try_from(e.code).unwrap_or(pb::ErrorCode::Unspecified),
            message: e.message,
        }),
        _ => Err(AgentError::Invalid("bad reply to link".into())),
    }
}

/// Open a validated http(s) URL in the default browser of this session.
fn open_in_browser(url: &str) {
    #[cfg(windows)]
    let r = std::process::Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", url])
        .spawn();
    #[cfg(target_os = "macos")]
    let r = std::process::Command::new("open").arg(url).spawn();
    #[cfg(not(any(windows, target_os = "macos")))]
    let r = std::process::Command::new("xdg-open").arg(url).spawn();
    match r {
        Ok(mut child) => {
            // Reap it without blocking the agent.
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(e) => tracing::warn!("could not open the link: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_http_links_pass() {
        assert_eq!(
            validate_url(" https://example.com/a?b=1 ").as_deref(),
            Some("https://example.com/a?b=1")
        );
        assert!(validate_url("HTTP://Example.com").is_some());
        for bad in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "https://",
            "https:///x",
            "https://exa mple.com",
            "https://example.com/\u{7}",
            "ms-settings:privacy",
            "",
        ] {
            assert!(validate_url(bad).is_none(), "{bad:?}");
        }
        assert!(validate_url(&format!("https://e.com/{}", "a".repeat(5000))).is_none());
    }

    #[test]
    fn titles_are_cleaned() {
        assert_eq!(clean_title("  Tab\u{0} title\n "), "Tab title");
        assert_eq!(clean_title(&"x".repeat(400)).len(), MAX_TITLE);
    }
}
