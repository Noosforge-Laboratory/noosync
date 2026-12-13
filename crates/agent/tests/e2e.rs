//! End-to-end tests: two real agents talking QUIC over loopback.

// Test helpers outside `#[test]` functions panic on setup failure on purpose.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use noosync_agent::{Agent, AgentOptions};
use noosync_core::{Config, Paths};
use noosync_identity::Identity;
use noosync_ipc::{Event, PeerTarget, Request, ResponseData, SettingsUpdate, TransferInfo};
use noosync_network::{Endpoint, TransportOptions};
use noosync_protocol::pb::{self, envelope::Body};
use noosync_protocol::{read_envelope, write_envelope};
use tokio::sync::broadcast;

const WAIT: Duration = Duration::from_secs(60);

struct Node {
    agent: Agent,
    home: PathBuf,
}

async fn start(home: &Path, rate: u64) -> Node {
    start_with(home, |c| c.transfer.max_bytes_per_sec = rate).await
}

async fn start_with(home: &Path, tweak: impl FnOnce(&mut Config)) -> Node {
    let paths = Paths::under(home.to_path_buf());
    paths.ensure().unwrap();
    let mut cfg = Config::load_or_create(&paths).unwrap();
    cfg.transfer.max_retries = 3;
    tweak(&mut cfg);
    cfg.save(&paths.config_file()).unwrap();
    let mut opts = AgentOptions::new(paths);
    opts.port = Some(0);
    opts.discovery = Some(false);
    let agent = Agent::start(opts).await.unwrap();
    Node {
        agent,
        home: home.to_path_buf(),
    }
}

impl Node {
    fn addr(&self) -> String {
        format!("127.0.0.1:{}", self.agent.port())
    }
    fn id(&self) -> String {
        self.agent.device_id().to_string()
    }
    fn downloads(&self) -> PathBuf {
        self.home.join("downloads")
    }
    async fn req(&self, r: Request) -> ResponseData {
        self.agent.request(r).await.unwrap()
    }
    async fn transfer(&self, id: &str) -> Option<TransferInfo> {
        match self.req(Request::ListTransfers { limit: 100 }).await {
            ResponseData::Transfers { transfers } => transfers.into_iter().find(|t| t.id == id),
            other => panic!("{other:?}"),
        }
    }
    async fn wait_transfer(&self, id: &str, pred: impl Fn(&TransferInfo) -> bool) -> TransferInfo {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            if let Some(t) = self.transfer(id).await {
                if pred(&t) {
                    return t;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "timeout waiting on transfer; last state: {t:?}"
                );
            } else {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "transfer {id} never appeared"
                );
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    async fn trusted(&self, other: &Node) -> bool {
        match self.req(Request::ListDevices).await {
            ResponseData::Devices { devices } => devices
                .iter()
                .any(|d| d.device_id == other.id() && d.trusted),
            other => panic!("{other:?}"),
        }
    }
}

async fn next_event<F: Fn(&Event) -> bool>(rx: &mut broadcast::Receiver<Event>, f: F) -> Event {
    tokio::time::timeout(WAIT, async {
        loop {
            match rx.recv().await {
                Ok(e) if f(&e) => return e,
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(e) => panic!("{e}"),
            }
        }
    })
    .await
    .expect("event not received in time")
}

/// Pair `a` (initiator) with `b`; both users accept when `accept_b`.
async fn pair(a: &Node, b: &Node, accept_b: bool) -> bool {
    let mut ea = a.agent.subscribe();
    let mut eb = b.agent.subscribe();
    let started = match a
        .req(Request::Pair {
            target: PeerTarget::Address { addr: b.addr() },
        })
        .await
    {
        ResponseData::PairStarted(p) => p,
        other => panic!("{other:?}"),
    };
    let Event::PairRequested(on_b) =
        next_event(&mut eb, |e| matches!(e, Event::PairRequested(_))).await
    else {
        unreachable!()
    };
    // The users compare codes: they must match.
    assert_eq!(started.code, on_b.code);
    assert_eq!(on_b.device_id, a.id());
    assert_eq!(started.device_id, b.id());
    a.req(Request::PairDecision {
        pair_id: started.pair_id.clone(),
        accept: true,
    })
    .await;
    b.req(Request::PairDecision {
        pair_id: on_b.pair_id.clone(),
        accept: accept_b,
    })
    .await;
    let fa = next_event(&mut ea, |e| matches!(e, Event::PairFinished { .. })).await;
    let fb = next_event(&mut eb, |e| matches!(e, Event::PairFinished { .. })).await;
    let ok = |e: &Event| matches!(e, Event::PairFinished { success: true, .. });
    assert_eq!(ok(&fa), ok(&fb), "{fa:?} / {fb:?}");
    ok(&fa)
}

fn write_tree(root: &Path) -> Vec<(String, Vec<u8>)> {
    let files = vec![
        ("proj/readme.md".to_string(), b"# hello\n".to_vec()),
        ("proj/src/main.rs".to_string(), b"fn main() {}\n".to_vec()),
        ("proj/empty.txt".to_string(), Vec::new()),
        (
            "proj/data/blob.bin".to_string(),
            (0..5_000_000u32).map(|i| (i * 7 % 251) as u8).collect(),
        ),
    ];
    for (p, d) in &files {
        let path = root.join(p);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, d).unwrap();
    }
    std::fs::create_dir_all(root.join("proj/empty_dir")).unwrap();
    files
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pairing_requires_both_users() {
    let (da, db) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let a = start(da.path(), 0).await;
    let b = start(db.path(), 0).await;
    assert!(!pair(&a, &b, false).await);
    assert!(!a.trusted(&b).await && !b.trusted(&a).await);
    assert!(pair(&a, &b, true).await);
    assert!(a.trusted(&b).await && b.trusted(&a).await);
    // Paired devices can measure RTT.
    match a.req(Request::Ping { device_id: b.id() }).await {
        ResponseData::Pong { rtt_ms } => assert!(rtt_ms >= 0.0),
        other => panic!("{other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn folder_transfer_with_consent_and_verification() {
    let (da, db, src) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let a = start(da.path(), 0).await;
    let b = start(db.path(), 0).await;
    assert!(pair(&a, &b, true).await);
    let files = write_tree(src.path());
    let mut eb = b.agent.subscribe();
    let ResponseData::TransferStarted { transfer_id } = a
        .req(Request::Send {
            device_id: b.id(),
            paths: vec![src.path().join("proj")],
        })
        .await
    else {
        panic!()
    };
    let Event::TransferRequested(prompt) =
        next_event(&mut eb, |e| matches!(e, Event::TransferRequested(_))).await
    else {
        unreachable!()
    };
    assert_eq!(prompt.transfer_id, transfer_id);
    assert_eq!(prompt.file_count, 4);
    assert_eq!(prompt.total_bytes, 5_000_000 + 8 + 13);
    b.req(Request::TransferDecision {
        transfer_id: transfer_id.clone(),
        accept: true,
    })
    .await;
    let done_a = a
        .wait_transfer(&transfer_id, TransferInfo::is_finished)
        .await;
    let done_b = b
        .wait_transfer(&transfer_id, TransferInfo::is_finished)
        .await;
    assert_eq!(done_a.status, "completed", "{done_a:?}");
    assert_eq!(done_b.status, "completed", "{done_b:?}");
    assert_eq!(done_b.done_bytes, done_b.total_bytes);
    for (p, d) in &files {
        let got = std::fs::read(b.downloads().join(p)).unwrap();
        assert_eq!(blake3::hash(&got), blake3::hash(d), "{p}");
    }
    assert!(b.downloads().join("proj/empty_dir").is_dir());
    assert!(!b.downloads().join(".noosync-partial").exists());

    // Sending the same folder again does not overwrite: it lands in "proj (1)".
    b.req(Request::SetAutoAccept {
        device_id: a.id(),
        enabled: true,
    })
    .await;
    let ResponseData::TransferStarted { transfer_id } = a
        .req(Request::Send {
            device_id: b.id(),
            paths: vec![src.path().join("proj")],
        })
        .await
    else {
        panic!()
    };
    let t = a
        .wait_transfer(&transfer_id, TransferInfo::is_finished)
        .await;
    assert_eq!(t.status, "completed", "{t:?}");
    assert!(b.downloads().join("proj (1)/data/blob.bin").is_file());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn declined_transfer() {
    let (da, db, src) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let a = start(da.path(), 0).await;
    let b = start(db.path(), 0).await;
    assert!(pair(&a, &b, true).await);
    std::fs::write(src.path().join("x.txt"), b"x").unwrap();
    let mut eb = b.agent.subscribe();
    let ResponseData::TransferStarted { transfer_id } = a
        .req(Request::Send {
            device_id: b.id(),
            paths: vec![src.path().join("x.txt")],
        })
        .await
    else {
        panic!()
    };
    next_event(&mut eb, |e| matches!(e, Event::TransferRequested(_))).await;
    b.req(Request::TransferDecision {
        transfer_id: transfer_id.clone(),
        accept: false,
    })
    .await;
    let t = a
        .wait_transfer(&transfer_id, TransferInfo::is_finished)
        .await;
    assert_eq!(t.status, "declined", "{t:?}");
    assert!(!b.downloads().join("x.txt").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unpaired_and_revoked_devices_are_refused() {
    let (da, db, src) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let a = start(da.path(), 0).await;
    let b = start(db.path(), 0).await;

    // A raw client with an unknown identity cannot offer a transfer.
    let stranger = Endpoint::bind(
        &Identity::generate().unwrap(),
        0,
        &TransportOptions::default(),
    )
    .unwrap();
    let conn = stranger
        .connect(b.addr().parse().unwrap(), None)
        .await
        .unwrap();
    let (mut s, mut r) = conn.open_bi().await.unwrap();
    write_envelope(
        &mut s,
        &pb::Envelope::new(Body::TransferOffer(pb::TransferOffer {
            transfer_id: "0123456789abcdef0123456789abcdef".into(),
            sender: None,
            entries: vec![pb::ManifestEntry {
                path: "evil.sh".into(),
                kind: pb::EntryKind::File as i32,
                size: 1,
                modified_unix: 0,
            }],
            total_bytes: 1,
            purpose: String::new(),
        })),
    )
    .await
    .unwrap();
    match read_envelope(&mut r).await.unwrap().body {
        Some(Body::Error(e)) => assert_eq!(e.code, pb::ErrorCode::Unauthorized as i32),
        other => panic!("{other:?}"),
    }

    // Locally, sending to an unpaired device is refused.
    std::fs::write(src.path().join("f"), b"data").unwrap();
    let err = a
        .agent
        .request(Request::Send {
            device_id: b.id(),
            paths: vec![src.path().join("f")],
        })
        .await
        .unwrap_err();
    assert!(err.contains("not paired"), "{err}");

    // After revocation on the receiver, transfers fail (not retried forever).
    assert!(pair(&a, &b, true).await);
    b.req(Request::Revoke { device_id: a.id() }).await;
    let ResponseData::TransferStarted { transfer_id } = a
        .req(Request::Send {
            device_id: b.id(),
            paths: vec![src.path().join("f")],
        })
        .await
    else {
        panic!()
    };
    let t = a
        .wait_transfer(&transfer_id, TransferInfo::is_finished)
        .await;
    assert_eq!(t.status, "failed", "{t:?}");
    let err = t.error.clone().unwrap_or_default();
    assert!(err.contains("not paired"), "{err}");
    assert!(!b.downloads().join("f").exists());
}

fn big_file(dir: &Path, len: usize) -> (PathBuf, blake3::Hash) {
    let data: Vec<u8> = (0..len).map(|i| (i % 253) as u8 ^ 0x5a).collect();
    let p = dir.join("big.bin");
    std::fs::write(&p, &data).unwrap();
    (p, blake3::hash(&data))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resume_after_sender_restart() {
    let (da, db, src) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    // 2 MiB/s cap so the transfer is still running when we stop the sender.
    let a = start(da.path(), 2 * 1024 * 1024).await;
    let b = start(db.path(), 0).await;
    assert!(pair(&a, &b, true).await);
    b.req(Request::SetAutoAccept {
        device_id: a.id(),
        enabled: true,
    })
    .await;
    let (file, hash) = big_file(src.path(), 8 * 1024 * 1024);
    let ResponseData::TransferStarted { transfer_id } = a
        .req(Request::Send {
            device_id: b.id(),
            paths: vec![file],
        })
        .await
    else {
        panic!()
    };
    b.wait_transfer(&transfer_id, |t| t.done_bytes >= 2 * 1024 * 1024)
        .await;
    a.agent.shutdown().await;
    drop(a);
    let t = b
        .wait_transfer(&transfer_id, |t| {
            t.status == "paused" || t.status == "retrying"
        })
        .await;
    let received_before = t.done_bytes;
    assert!((2 * 1024 * 1024..8 * 1024 * 1024).contains(&received_before));

    // Restart the sender with the same state directory; it resumes by itself
    // (rate-limited again so we can observe the receiver's progress).
    let a2 = start(da.path(), 2 * 1024 * 1024).await;
    let mut lowest_after_restart = u64::MAX;
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let t = b.transfer(&transfer_id).await.unwrap();
        if t.status == "active" {
            lowest_after_restart = lowest_after_restart.min(t.done_bytes);
        }
        if t.status == "completed" {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "{t:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        lowest_after_restart >= received_before,
        "resume restarted from scratch: {lowest_after_restart} < {received_before}"
    );
    let t = a2
        .wait_transfer(&transfer_id, TransferInfo::is_finished)
        .await;
    assert_eq!(t.status, "completed", "{t:?}");
    let got = std::fs::read(b.downloads().join("big.bin")).unwrap();
    assert_eq!(blake3::hash(&got), hash);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_resume_and_cancel() {
    let (da, db, src) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let a = start(da.path(), 2 * 1024 * 1024).await;
    let b = start(db.path(), 0).await;
    assert!(pair(&a, &b, true).await);
    b.req(Request::SetAutoAccept {
        device_id: a.id(),
        enabled: true,
    })
    .await;
    let (file, hash) = big_file(src.path(), 6 * 1024 * 1024);

    // Pause, then resume to completion.
    let ResponseData::TransferStarted { transfer_id } = a
        .req(Request::Send {
            device_id: b.id(),
            paths: vec![file.clone()],
        })
        .await
    else {
        panic!()
    };
    b.wait_transfer(&transfer_id, |t| t.done_bytes > 1024 * 1024)
        .await;
    a.req(Request::PauseTransfer {
        transfer_id: transfer_id.clone(),
    })
    .await;
    a.wait_transfer(&transfer_id, |t| t.status == "paused")
        .await;
    b.wait_transfer(&transfer_id, |t| t.status == "paused")
        .await;
    a.req(Request::ResumeTransfer {
        transfer_id: transfer_id.clone(),
    })
    .await;
    let t = a
        .wait_transfer(&transfer_id, TransferInfo::is_finished)
        .await;
    assert_eq!(t.status, "completed", "{t:?}");
    let got = std::fs::read(b.downloads().join("big.bin")).unwrap();
    assert_eq!(blake3::hash(&got), hash);

    // Cancel from the sender: the receiver discards partial data.
    let ResponseData::TransferStarted { transfer_id } = a
        .req(Request::Send {
            device_id: b.id(),
            paths: vec![file],
        })
        .await
    else {
        panic!()
    };
    b.wait_transfer(&transfer_id, |t| t.done_bytes > 512 * 1024)
        .await;
    a.req(Request::CancelTransfer {
        transfer_id: transfer_id.clone(),
    })
    .await;
    assert_eq!(
        a.wait_transfer(&transfer_id, TransferInfo::is_finished)
            .await
            .status,
        "cancelled"
    );
    assert_eq!(
        b.wait_transfer(&transfer_id, TransferInfo::is_finished)
            .await
            .status,
        "cancelled"
    );
    assert!(!b.downloads().join(".noosync-partial").exists());
    assert!(!b.downloads().join("big (1).bin").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn initiator_rejection_withdraws_remote_prompt_and_retry_gets_new_code() {
    let (da, db) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let a = start(da.path(), 0).await;
    let b = start(db.path(), 0).await;
    let mut eb = b.agent.subscribe();
    let ResponseData::PairStarted(first) = a
        .req(Request::Pair {
            target: PeerTarget::Address { addr: b.addr() },
        })
        .await
    else {
        panic!()
    };
    next_event(&mut eb, |e| matches!(e, Event::PairRequested(_))).await;
    // The initiating user sees a mismatch and rejects; B never decides.
    a.req(Request::PairDecision {
        pair_id: first.pair_id.clone(),
        accept: false,
    })
    .await;
    let fin = next_event(&mut eb, |e| matches!(e, Event::PairFinished { .. })).await;
    assert!(
        matches!(fin, Event::PairFinished { success: false, .. }),
        "{fin:?}"
    );
    match b.req(Request::ListPrompts).await {
        ResponseData::Prompts { pairs, .. } => assert!(pairs.is_empty(), "{pairs:?}"),
        other => panic!("{other:?}"),
    }
    // Reusing the same connection still yields a fresh code per attempt
    // (probability of an accidental collision: 1e-6).
    let ResponseData::PairStarted(second) = a
        .req(Request::Pair {
            target: PeerTarget::Address { addr: b.addr() },
        })
        .await
    else {
        panic!()
    };
    assert_ne!(first.code, second.code);
    let Event::PairRequested(on_b) =
        next_event(&mut eb, |e| matches!(e, Event::PairRequested(_))).await
    else {
        unreachable!()
    };
    assert_eq!(on_b.code, second.code);
    a.req(Request::PairDecision {
        pair_id: second.pair_id.clone(),
        accept: false,
    })
    .await;
    next_event(&mut eb, |e| matches!(e, Event::PairFinished { .. })).await;
    assert!(pair(&a, &b, true).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn receive_policy_refuses_before_prompting() {
    let (da, db, src) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let a = start(da.path(), 0).await;
    let b = start(db.path(), 0).await;
    assert!(pair(&a, &b, true).await);
    b.req(Request::UpdateSettings {
        settings: SettingsUpdate {
            max_file_size: Some(1024),
            blocked_extensions: Some(vec![".EXE".into()]),
            ..Default::default()
        },
    })
    .await;
    let ResponseData::Status(st) = b.req(Request::Status).await else {
        panic!()
    };
    assert_eq!(st.blocked_extensions, vec!["exe".to_string()], "normalised");

    std::fs::write(src.path().join("setup.exe"), b"MZ").unwrap();
    std::fs::write(src.path().join("big.dat"), vec![0u8; 2048]).unwrap();
    std::fs::write(src.path().join("ok.txt"), b"fine").unwrap();
    for (name, expect) in [("setup.exe", ".exe"), ("big.dat", "limit")] {
        let ResponseData::TransferStarted { transfer_id } = a
            .req(Request::Send {
                device_id: b.id(),
                paths: vec![src.path().join(name)],
            })
            .await
        else {
            panic!()
        };
        let t = a
            .wait_transfer(&transfer_id, TransferInfo::is_finished)
            .await;
        assert_eq!(t.status, "failed", "{name}: {t:?}");
        let err = t.error.unwrap_or_default();
        assert!(
            err.contains("policy") && err.contains(expect),
            "{name}: {err}"
        );
        assert!(!b.downloads().join(name).exists());
    }
    // Nothing was ever shown to the receiving user.
    let ResponseData::Prompts { transfers, .. } = b.req(Request::ListPrompts).await else {
        panic!()
    };
    assert!(transfers.is_empty());

    // Allowed files still go through (after consent).
    b.req(Request::SetAutoAccept {
        device_id: a.id(),
        enabled: true,
    })
    .await;
    let ResponseData::TransferStarted { transfer_id } = a
        .req(Request::Send {
            device_id: b.id(),
            paths: vec![src.path().join("ok.txt")],
        })
        .await
    else {
        panic!()
    };
    let t = a
        .wait_transfer(&transfer_id, TransferInfo::is_finished)
        .await;
    assert_eq!(t.status, "completed", "{t:?}");
    assert_eq!(
        std::fs::read(b.downloads().join("ok.txt")).unwrap(),
        b"fine"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn revocation_stops_a_running_transfer() {
    let (da, db, src) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    // 1 MiB/s for an 8 MiB file: still running when trust is revoked.
    let a = start(da.path(), 1024 * 1024).await;
    let b = start(db.path(), 0).await;
    assert!(pair(&a, &b, true).await);
    b.req(Request::SetAutoAccept {
        device_id: a.id(),
        enabled: true,
    })
    .await;
    let (file, _) = big_file(src.path(), 8 * 1024 * 1024);
    let ResponseData::TransferStarted { transfer_id } = a
        .req(Request::Send {
            device_id: b.id(),
            paths: vec![file],
        })
        .await
    else {
        panic!()
    };
    b.wait_transfer(&transfer_id, |t| t.done_bytes > 0).await;
    b.req(Request::Revoke { device_id: a.id() }).await;

    let t = a
        .wait_transfer(&transfer_id, TransferInfo::is_finished)
        .await;
    assert_ne!(t.status, "completed", "{t:?}");
    let r = b.transfer(&transfer_id).await.unwrap();
    assert_ne!(r.status, "completed", "{r:?}");
    assert!(r.done_bytes < 8 * 1024 * 1024, "{r:?}");
    assert!(!b.downloads().join("big.bin").exists(), "never finalised");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn outgoing_transfers_queue_beyond_the_limit() {
    let (da, db, src) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let a = start_with(da.path(), |c| {
        c.transfer.max_active_transfers = 1;
        c.transfer.max_bytes_per_sec = 2 * 1024 * 1024;
    })
    .await;
    let b = start(db.path(), 0).await;
    assert!(pair(&a, &b, true).await);
    b.req(Request::SetAutoAccept {
        device_id: a.id(),
        enabled: true,
    })
    .await;
    let mut ids = Vec::new();
    for name in ["one.bin", "two.bin"] {
        std::fs::write(src.path().join(name), vec![7u8; 3 * 1024 * 1024]).unwrap();
        let ResponseData::TransferStarted { transfer_id } = a
            .req(Request::Send {
                device_id: b.id(),
                paths: vec![src.path().join(name)],
            })
            .await
        else {
            panic!()
        };
        ids.push(transfer_id);
    }
    // Exactly one runs; the other waits in the queue.
    let mut saw_queued = false;
    for _ in 0..100 {
        let s0 = a.transfer(&ids[0]).await.unwrap().status;
        let s1 = a.transfer(&ids[1]).await.unwrap().status;
        assert!(
            !(s0 == "active" && s1 == "active"),
            "both active with a limit of 1"
        );
        if s0 == "queued" || s1 == "queued" {
            saw_queued = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(saw_queued, "second transfer was never queued");
    for id in &ids {
        let t = a.wait_transfer(id, TransferInfo::is_finished).await;
        assert_eq!(t.status, "completed", "{t:?}");
    }
    for name in ["one.bin", "two.bin"] {
        assert_eq!(
            std::fs::metadata(b.downloads().join(name)).unwrap().len(),
            3 * 1024 * 1024
        );
    }
}

/// An administrator's policy file: denied capabilities never work even when
/// granted, the own-device mark and auto-accept are refused, locked settings
/// cannot be changed, and a device outside the allowed list cannot pair.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn organisation_policy_is_enforced() {
    let (da, db, dc) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let a = start(da.path(), 0).await;
    let c = start(dc.path(), 0).await;
    // B only allows A.
    std::fs::write(
        db.path().join("policy.toml"),
        format!(
            "organization = \"IT\"\n\
             deny_capabilities = [\"REMOTE\", \"INPUT\"]\n\
             allowed_devices = [\"{}\"]\n\
             require_transfer_approval = true\n\
             forbid_own_device = true\n\
             disable_kvm = true\n\
             download_dir = \"{}\"\n",
            a.id(),
            db.path().join("fixed").display()
        ),
    )
    .unwrap();
    let b = start(db.path(), 0).await;

    let ResponseData::Status(st) = b.req(Request::Status).await else {
        panic!()
    };
    let pol = st.policy.expect("policy reported");
    assert_eq!(pol.organization, "IT");
    assert!(pol.kvm_locked && pol.forbid_own_device);
    assert_eq!(st.download_dir, db.path().join("fixed"));

    // C is not on the list: pairing is refused before any prompt.
    let r = c
        .agent
        .request(Request::Pair {
            target: PeerTarget::Address { addr: b.addr() },
        })
        .await;
    if let Ok(ResponseData::PairStarted(_)) = r {
        let mut ec = c.agent.subscribe();
        let fin = next_event(&mut ec, |e| matches!(e, Event::PairFinished { .. })).await;
        assert!(
            matches!(fin, Event::PairFinished { success: false, .. }),
            "{fin:?}"
        );
    }
    assert!(!b.trusted(&c).await);

    // A may pair; its denied capabilities are masked.
    assert!(pair(&a, &b, true).await);
    let all = [
        "INPUT",
        "CLIPBOARD",
        "TRANSFER",
        "SCREEN",
        "REMOTE",
        "AUDIO",
    ];
    b.req(Request::SetCapabilities {
        device_id: a.id(),
        capabilities: all.iter().map(|s| s.to_string()).collect(),
    })
    .await;
    let ResponseData::Devices { devices } = b.req(Request::ListDevices).await else {
        panic!()
    };
    let ea = devices.iter().find(|d| d.device_id == a.id()).unwrap();
    assert!(ea.capabilities.iter().any(|c| c == "SCREEN"));
    assert!(
        !ea.capabilities
            .iter()
            .any(|c| c == "REMOTE" || c == "INPUT")
    );

    for r in [
        Request::SetOwnDevice {
            device_id: a.id(),
            enabled: true,
        },
        Request::SetAutoAccept {
            device_id: a.id(),
            enabled: true,
        },
        Request::UpdateSettings {
            settings: SettingsUpdate {
                download_dir: Some(db.path().join("elsewhere")),
                ..SettingsUpdate::default()
            },
        },
        Request::KvmConfigure {
            enabled: Some(true),
            clipboard: None,
            place: None,
            unplace: None,
            pointer: None,
        },
    ] {
        let e = b.agent.request(r.clone()).await;
        assert!(e.is_err(), "{r:?} should be refused, got {e:?}");
    }
    let ResponseData::Status(st) = b.req(Request::Status).await else {
        panic!()
    };
    assert_eq!(st.download_dir, db.path().join("fixed"));

    // A broken policy file stops the agent instead of running unrestricted.
    b.agent.shutdown().await;
    std::fs::write(db.path().join("policy.toml"), "disable_kvmm = true\n").unwrap();
    let paths = Paths::under(db.path().to_path_buf());
    let mut opts = AgentOptions::new(paths);
    opts.port = Some(0);
    opts.discovery = Some(false);
    assert!(Agent::start(opts).await.is_err());
}
