//! Request, response and event types of the local API.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// API version; bump on incompatible changes.
pub const API_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PeerTarget {
    /// A device seen via discovery or already trusted.
    Device { device_id: String },
    /// A manual `host:port` (or `ip:port`) address.
    Address { addr: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Request {
    Status,
    ListDevices,
    /// Start pairing; returns the pairing code. Completion arrives as an event.
    Pair {
        target: PeerTarget,
    },
    /// Confirm or reject a pairing after comparing codes.
    PairDecision {
        pair_id: String,
        accept: bool,
    },
    Revoke {
        device_id: String,
    },
    /// Mark a paired device as the user's own (all permissions, no prompts).
    SetOwnDevice {
        device_id: String,
        enabled: bool,
    },
    SetAutoAccept {
        device_id: String,
        enabled: bool,
    },
    /// Local name for a paired device; `None` or blank goes back to the
    /// name the device reports.
    SetAlias {
        device_id: String,
        #[serde(default)]
        alias: Option<String>,
    },
    SetCapabilities {
        device_id: String,
        capabilities: Vec<String>,
    },
    /// Measure round-trip time to a trusted device.
    Ping {
        device_id: String,
    },
    Send {
        device_id: String,
        paths: Vec<PathBuf>,
    },
    ListTransfers {
        limit: u32,
    },
    TransferDecision {
        transfer_id: String,
        accept: bool,
    },
    PauseTransfer {
        transfer_id: String,
    },
    ResumeTransfer {
        transfer_id: String,
    },
    CancelTransfer {
        transfer_id: String,
    },
    /// Pending pairing and transfer prompts awaiting a local decision.
    ListPrompts,
    Audit {
        limit: u32,
    },
    UpdateSettings {
        settings: SettingsUpdate,
    },
    /// Input sharing (KVM) state.
    KvmStatus,
    /// Change input sharing settings; `None` fields are left as they are.
    KvmConfigure {
        #[serde(default)]
        enabled: Option<bool>,
        /// Put a paired device beyond an edge (`left|right|top|bottom`).
        #[serde(default)]
        place: Option<KvmPlacement>,
        /// Remove a device from the layout.
        #[serde(default)]
        unplace: Option<String>,
        #[serde(default)]
        clipboard: Option<bool>,
        /// Pointer settings applied on other devices.
        #[serde(default)]
        pointer: Option<PointerSettings>,
    },
    /// Remote desktop state (sessions hosted and viewed, pending requests).
    RemoteStatus,
    /// Answer a [`Event::RemoteRequested`] prompt.
    RemoteDecision {
        request_id: String,
        accept: bool,
    },
    /// End a session this device hosts or views with `device_id`.
    RemoteDisconnect {
        device_id: String,
    },
    AudioStatus,
    /// Play (or stop playing) a device's sound on this computer.
    AudioListen {
        device_id: String,
        on: bool,
    },
    /// Offer a link (http/https) to a paired device.
    SendLink {
        device_id: String,
        url: String,
        #[serde(default)]
        title: Option<String>,
    },
    /// Links received from other devices.
    Links,
    /// Forget a received link.
    DismissLink {
        id: String,
    },
    /// Change remote desktop settings; `None` fields are left as they are.
    RemoteConfigure {
        #[serde(default)]
        ask: Option<bool>,
        #[serde(default)]
        max_fps: Option<u32>,
        #[serde(default)]
        bitrate_kbps: Option<u32>,
    },
    /// Open the link last copied on this computer (its clipboard text, if
    /// it is a web address) on another device: moves a browser tab.
    SendCopiedLink {
        device_id: String,
    },
    /// Put text on another device's clipboard (text dropped on the dock).
    SendText {
        device_id: String,
        text: String,
    },
    /// Forget which screens were chosen in the system's screen-sharing
    /// dialog (Linux): the next session asks again.
    RemoteResetScreens,
    /// Start receiving [`Event`]s on this connection.
    Subscribe,
    Shutdown,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SettingsUpdate {
    pub device_name: Option<String>,
    pub download_dir: Option<PathBuf>,
    pub max_bytes_per_sec: Option<u64>,
    /// Incoming per-file limit in bytes; `0` removes the limit.
    #[serde(default)]
    pub max_file_size: Option<u64>,
    /// Incoming per-transfer limit in bytes; `0` removes the limit.
    #[serde(default)]
    pub max_transfer_size: Option<u64>,
    /// Replaces the list of refused file extensions.
    #[serde(default)]
    pub blocked_extensions: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ResponseData {
    Done,
    Links {
        links: Vec<LinkInfo>,
    },
    Audio(AudioInfo),
    Status(StatusInfo),
    Devices {
        devices: Vec<DeviceEntry>,
    },
    PairStarted(PairPrompt),
    Pong {
        rtt_ms: f64,
    },
    TransferStarted {
        transfer_id: String,
    },
    Transfers {
        transfers: Vec<TransferInfo>,
    },
    Prompts {
        pairs: Vec<PairPrompt>,
        transfers: Vec<TransferPrompt>,
    },
    Audit {
        events: Vec<AuditEntry>,
    },
    Kvm(KvmInfo),
    Remote(RemoteInfo),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KvmPlacement {
    pub device_id: String,
    pub edge: String,
    /// Stretch of the edge (fractions 0..1); whole edge when omitted.
    #[serde(default)]
    pub start: Option<f32>,
    #[serde(default)]
    pub end: Option<f32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct PointerSettings {
    #[serde(default)]
    pub speed: Option<f32>,
    #[serde(default)]
    pub scroll_speed: Option<f32>,
    #[serde(default)]
    pub invert_scroll: Option<bool>,
}

/// Sound sharing state.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AudioInfo {
    /// `pipewire`, `wasapi`, `test-tone` or `unsupported`.
    pub backend: String,
    pub supported: bool,
    /// Devices whose sound plays here.
    pub listening: Vec<AudioPeer>,
    /// Devices hearing this computer's sound.
    pub serving: Vec<AudioPeer>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AudioPeer {
    pub device_id: String,
    pub name: String,
    /// `connecting`, `playing`, `streaming` or a problem.
    pub state: String,
    /// Listening side: audio waiting to be played.
    pub buffered_ms: f32,
}

/// A link received from another device. Never opened automatically.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkInfo {
    pub id: String,
    pub device_id: String,
    pub name: String,
    pub url: String,
    pub title: String,
    /// Seconds since the Unix epoch.
    pub received_at: u64,
}

/// A monitor in desktop pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ScreenRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KvmNeighborInfo {
    pub device_id: String,
    pub name: String,
    pub edge: String,
    #[serde(default)]
    pub start: f32,
    #[serde(default = "one")]
    pub end: f32,
    /// The device's monitors, once a link to it has been up.
    #[serde(default)]
    pub displays: Vec<ScreenRect>,
    /// A link to the device is up and it accepted input from this one.
    pub ready: bool,
    /// Why the link is not up, if known (offline, permission missing, ...).
    pub problem: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct KvmInfo {
    pub enabled: bool,
    /// Input backend in use (`linux-portal`, `windows`, `mock`, `unsupported`).
    pub backend: String,
    pub supported: bool,
    /// `off`, `starting`, `armed`, `controlling`, `error`.
    pub state: String,
    /// Device currently controlled by this one.
    pub controlling: Option<String>,
    /// Devices currently controlling this one.
    pub controlled_by: Vec<String>,
    pub neighbors: Vec<KvmNeighborInfo>,
    pub clipboard: bool,
    /// Last problem or a waiting OS permission dialog, for the user.
    pub message: Option<String>,
    /// Round trip from sending input to the peer having injected it.
    pub rtt_p50_ms: Option<f64>,
    pub rtt_p95_ms: Option<f64>,
    pub rtt_samples: u32,
    /// This device's monitors.
    #[serde(default)]
    pub displays: Vec<ScreenRect>,
    #[serde(default = "one")]
    pub pointer_speed: f32,
    #[serde(default = "one")]
    pub scroll_speed: f32,
    #[serde(default)]
    pub invert_scroll: bool,
    /// Devices the clipboard is synced with right now (a link is up and
    /// both sides allow it).
    #[serde(default)]
    pub clipboard_peers: Vec<String>,
    /// Last clipboard sent or received, for the user (never the content).
    #[serde(default)]
    pub clipboard_last: Option<ClipboardActivity>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClipboardActivity {
    /// `sent`, `received` or `refused`.
    pub direction: String,
    /// The other device (none when sent to every linked device).
    pub device_id: Option<String>,
    /// What it was, e.g. "text (12 bytes)", "image (40 KiB)", "2 file(s)".
    pub what: String,
    /// Unix seconds.
    pub at: i64,
}

fn one() -> f32 {
    1.0
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteSessionInfo {
    pub device_id: String,
    pub name: String,
    /// The viewer may use the mouse and keyboard.
    pub control: bool,
    pub since_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemotePrompt {
    pub request_id: String,
    pub device_id: String,
    pub name: String,
    pub control: bool,
    pub expires_in_secs: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RemoteInfo {
    /// Screen capture backend (`windows-gdi`, `test-pattern`, `unsupported`, ...).
    pub backend: String,
    /// This device can share its screen.
    pub supported: bool,
    /// Ask before every incoming session.
    pub ask: bool,
    pub max_fps: u32,
    pub bitrate_kbps: u32,
    /// Devices watching (or controlling) this screen now.
    pub hosting: Vec<RemoteSessionInfo>,
    /// Devices this one is watching now.
    pub viewing: Vec<RemoteSessionInfo>,
    pub pending: Vec<RemotePrompt>,
    pub message: Option<String>,
}

/// Turns a local connection into a dedicated session stream (after the
/// token check). The connection then carries Noosync protocol envelopes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AttachRequest {
    /// View (and optionally control) a paired device's screen.
    RemoteView {
        device_id: String,
        control: bool,
        #[serde(default)]
        max_fps: Option<u32>,
        #[serde(default)]
        bitrate_kbps: Option<u32>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatusInfo {
    pub api_version: u32,
    pub version: String,
    pub device_id: String,
    pub device_name: String,
    pub platform: String,
    pub port: u16,
    pub download_dir: PathBuf,
    pub discovery_enabled: bool,
    pub uptime_secs: u64,
    pub active_connections: usize,
    pub max_bytes_per_sec: u64,
    #[serde(default)]
    pub max_file_size: u64,
    #[serde(default)]
    pub max_transfer_size: u64,
    #[serde(default)]
    pub blocked_extensions: Vec<String>,
    /// Organisation policy in force on this computer, if any.
    #[serde(default)]
    pub policy: Option<PolicyInfo>,
}

/// An administrator's policy file and what it locks (see `noosync_core::Policy`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyInfo {
    pub path: PathBuf,
    pub organization: String,
    /// Human-readable list of active rules.
    pub rules: Vec<String>,
    pub deny_capabilities: Vec<String>,
    pub require_transfer_approval: bool,
    pub forbid_own_device: bool,
    pub download_dir_locked: bool,
    pub kvm_locked: bool,
    /// Remote sessions hosted here always ask.
    #[serde(default)]
    pub remote_ask_locked: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeviceEntry {
    pub device_id: String,
    pub name: String,
    pub trusted: bool,
    /// Currently visible on the LAN via discovery.
    pub discovered: bool,
    /// An authenticated QUIC connection is open.
    pub connected: bool,
    pub addresses: Vec<String>,
    pub platform: String,
    pub version: String,
    pub capabilities: Vec<String>,
    pub auto_accept: bool,
    /// The user's own device: everything allowed, never asked.
    #[serde(default)]
    pub own_device: bool,
    pub last_seen: Option<i64>,
    pub rtt_ms: Option<f64>,
    /// The user's local name for the device (then `name` shows it).
    #[serde(default)]
    pub alias: Option<String>,
    /// The name the device reports, when an alias replaces it in `name`.
    #[serde(default)]
    pub reported_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairPrompt {
    pub pair_id: String,
    pub device_id: String,
    pub device_name: String,
    /// Six-digit code that must match on both devices.
    pub code: String,
    pub initiated_locally: bool,
    pub remote_addr: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferPrompt {
    pub transfer_id: String,
    pub device_id: String,
    pub device_name: String,
    pub file_count: u64,
    pub total_bytes: u64,
    /// First few entry paths, for display.
    pub preview: Vec<String>,
    pub destination: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransferInfo {
    pub id: String,
    /// `outgoing` or `incoming`.
    pub direction: String,
    pub peer: String,
    pub peer_name: String,
    /// `awaiting_consent`, `active`, `retrying`, `paused`, `completed`,
    /// `failed`, `declined` or `cancelled`.
    pub status: String,
    pub total_bytes: u64,
    pub done_bytes: u64,
    pub file_count: u64,
    pub created_at: i64,
    pub updated_at: i64,
    pub error: Option<String>,
    pub location: String,
    /// Recent throughput in bytes per second (0 when idle).
    pub bytes_per_sec: f64,
}

impl TransferInfo {
    pub fn is_finished(&self) -> bool {
        matches!(
            self.status.as_str(),
            "completed" | "failed" | "declined" | "cancelled"
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEntry {
    pub ts: i64,
    pub device: Option<String>,
    pub event: String,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    /// Device list changed (discovery, trust or connection state).
    DevicesChanged,
    /// Another device offered a link.
    LinkReceived(LinkInfo),
    AudioChanged(AudioInfo),
    PairRequested(PairPrompt),
    PairFinished {
        pair_id: String,
        device_id: String,
        success: bool,
        message: String,
    },
    TransferRequested(TransferPrompt),
    TransferUpdated(TransferInfo),
    KvmChanged(KvmInfo),
    /// Another device asks to view (or control) this screen.
    RemoteRequested(RemotePrompt),
    RemoteChanged(RemoteInfo),
    /// The subscriber was too slow and missed events; refresh state.
    Lagged,
}

/// Messages sent by clients.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "msg", rename_all = "snake_case")]
pub enum ClientMessage {
    Hello {
        token: String,
        api_version: u32,
    },
    Request {
        id: u64,
        request: Request,
    },
    /// First message of a dedicated session connection (instead of `Hello`).
    Attach {
        token: String,
        api_version: u32,
        request: AttachRequest,
    },
}

/// Messages sent by the agent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "msg", rename_all = "snake_case")]
pub enum ServerMessage {
    Welcome {
        api_version: u32,
    },
    Response {
        id: u64,
        #[serde(flatten)]
        result: ApiResult,
    },
    Event {
        event: Event,
    },
    Error {
        message: String,
    },
}

/// A reply on the wire, built and serialized once: its size is not worth
/// boxing.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiResult {
    Ok(ResponseData),
    Err(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_replies_serialize() {
        // Internally tagged enums cannot hold a bare sequence; keep lists in
        // struct variants.
        let r = ServerMessage::Response {
            id: 1,
            result: ApiResult::Ok(ResponseData::Links { links: Vec::new() }),
        };
        assert!(serde_json::to_vec(&r).is_ok());
    }

    #[test]
    fn json_shape_is_stable() {
        let m = ClientMessage::Request {
            id: 3,
            request: Request::Pair {
                target: PeerTarget::Address {
                    addr: "10.0.0.2:47820".into(),
                },
            },
        };
        let s = serde_json::to_string(&m).unwrap();
        assert_eq!(
            s,
            r#"{"msg":"request","id":3,"request":{"cmd":"pair","target":{"kind":"address","addr":"10.0.0.2:47820"}}}"#
        );
        let r = ServerMessage::Response {
            id: 3,
            result: ApiResult::Err("nope".into()),
        };
        let s = serde_json::to_string(&r).unwrap();
        assert_eq!(s, r#"{"msg":"response","id":3,"err":"nope"}"#);
        assert_eq!(serde_json::from_str::<ServerMessage>(&s).unwrap(), r);
    }
}
