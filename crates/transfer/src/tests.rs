//! End-to-end sender/receiver tests over in-memory streams.

use std::path::Path;
use std::sync::atomic::AtomicU64;

use noosync_protocol::pb::{self, envelope::Body};
use noosync_protocol::read_envelope;
use tokio::io::{AsyncWriteExt, DuplexStream, duplex};

use super::*;

const TID: &str = "0123456789abcdef0123456789abcdef";

fn data(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
        .collect()
}

fn file_entry(src: &Path, wire: &str) -> LocalEntry {
    let meta = std::fs::metadata(src).unwrap();
    LocalEntry {
        path: wire.into(),
        kind: EntryKind::File,
        size: meta.len(),
        modified_unix: 1_700_000_000,
        local: src.to_path_buf(),
    }
}

fn wire_entry(path: &str, kind: pb::EntryKind, size: u64) -> pb::ManifestEntry {
    pb::ManifestEntry {
        path: path.into(),
        kind: kind as i32,
        size,
        modified_unix: 1_700_000_000,
    }
}

/// Two in-memory channels emulating a bidirectional QUIC stream.
fn bi() -> ((DuplexStream, DuplexStream), (DuplexStream, DuplexStream)) {
    let (s_w, r_r) = duplex(64 * 1024);
    let (r_w, s_r) = duplex(64 * 1024);
    ((s_w, s_r), (r_r, r_w))
}

async fn run(
    plan: &ReceivePlan,
    entry: &LocalEntry,
    offset: u64,
    opts: SendOptions,
) -> (
    Result<(), TransferError>,
    Result<std::path::PathBuf, TransferError>,
) {
    let ((mut s_w, mut s_r), (mut r_r, mut r_w)) = bi();
    let sent = AtomicU64::new(0);
    let recvd = AtomicU64::new(0);
    let send = send_file(&mut s_w, &mut s_r, TID, 0, entry, offset, &opts, &sent);
    let recv = async {
        let header = match read_envelope(&mut r_r).await.unwrap().body {
            Some(Body::FileHeader(h)) => h,
            other => panic!("unexpected {other:?}"),
        };
        plan.receive_file(&header, &mut r_r, &mut r_w, 64 * 1024, &recvd)
            .await
    };
    tokio::join!(send, recv)
}

#[tokio::test]
async fn full_file_roundtrip_verified() {
    let src_dir = tempfile::tempdir().unwrap();
    let dst = tempfile::tempdir().unwrap();
    let src = src_dir.path().join("big.bin");
    let content = data(3 * 1024 * 1024 + 17, 1);
    std::fs::write(&src, &content).unwrap();
    let entry = file_entry(&src, "big.bin");
    let plan = ReceivePlan::new(
        dst.path(),
        TID,
        &[wire_entry("big.bin", pb::EntryKind::File, entry.size)],
    )
    .unwrap();
    plan.prepare().unwrap();
    let (s, r) = run(&plan, &entry, 0, SendOptions::default()).await;
    s.unwrap();
    let out = r.unwrap();
    assert_eq!(out, dst.path().join("big.bin"));
    assert_eq!(std::fs::read(&out).unwrap(), content);
    let mtime = std::fs::metadata(&out).unwrap().modified().unwrap();
    assert_eq!(
        mtime
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs(),
        1_700_000_000
    );
    plan.cleanup();
    assert!(!dst.path().join(PARTIAL_DIR).exists());
}

#[tokio::test]
async fn empty_file() {
    let src_dir = tempfile::tempdir().unwrap();
    let dst = tempfile::tempdir().unwrap();
    let src = src_dir.path().join("empty");
    std::fs::write(&src, b"").unwrap();
    let entry = file_entry(&src, "empty");
    let plan = ReceivePlan::new(
        dst.path(),
        TID,
        &[wire_entry("empty", pb::EntryKind::File, 0)],
    )
    .unwrap();
    plan.prepare().unwrap();
    let (s, r) = run(&plan, &entry, 0, SendOptions::default()).await;
    s.unwrap();
    assert_eq!(std::fs::read(r.unwrap()).unwrap(), b"");
}

#[tokio::test]
async fn resume_from_partial_verifies_whole_file() {
    let src_dir = tempfile::tempdir().unwrap();
    let dst = tempfile::tempdir().unwrap();
    let src = src_dir.path().join("f");
    let content = data(1_000_000, 7);
    std::fs::write(&src, &content).unwrap();
    let entry = file_entry(&src, "f");
    let plan = ReceivePlan::new(
        dst.path(),
        TID,
        &[wire_entry("f", pb::EntryKind::File, entry.size)],
    )
    .unwrap();
    plan.prepare().unwrap();
    // Simulate an earlier, interrupted session.
    std::fs::write(plan.part_path(0), &content[..400_000]).unwrap();
    let resume = plan.resume_points(&[false]);
    assert_eq!(resume[0].offset, 400_000);
    assert_eq!(plan.remaining_bytes(&[false]), 600_000);
    let (s, r) = run(&plan, &entry, 400_000, SendOptions::default()).await;
    s.unwrap();
    assert_eq!(std::fs::read(r.unwrap()).unwrap(), content);
}

#[tokio::test]
async fn corrupted_partial_fails_integrity_and_is_discarded() {
    let src_dir = tempfile::tempdir().unwrap();
    let dst = tempfile::tempdir().unwrap();
    let src = src_dir.path().join("f");
    let content = data(500_000, 3);
    std::fs::write(&src, &content).unwrap();
    let entry = file_entry(&src, "f");
    let plan = ReceivePlan::new(
        dst.path(),
        TID,
        &[wire_entry("f", pb::EntryKind::File, entry.size)],
    )
    .unwrap();
    plan.prepare().unwrap();
    let mut bad = content[..200_000].to_vec();
    bad[1234] ^= 0xff;
    std::fs::write(plan.part_path(0), &bad).unwrap();
    let (s, r) = run(&plan, &entry, 200_000, SendOptions::default()).await;
    assert!(matches!(r, Err(TransferError::Integrity(_))), "{r:?}");
    match s {
        Err(TransferError::Rejected { code, .. }) => assert_eq!(code, pb::ErrorCode::Integrity),
        other => panic!("{other:?}"),
    }
    assert!(
        !plan.part_path(0).exists(),
        "corrupt partial must be removed"
    );
    assert!(!dst.path().join("f").exists());
    // Retrying from scratch succeeds.
    let (s, r) = run(&plan, &entry, 0, SendOptions::default()).await;
    s.unwrap();
    assert_eq!(std::fs::read(r.unwrap()).unwrap(), content);
}

#[tokio::test]
async fn interrupted_stream_keeps_partial_data() {
    let dst = tempfile::tempdir().unwrap();
    let plan = ReceivePlan::new(
        dst.path(),
        TID,
        &[wire_entry("f", pb::EntryKind::File, 100_000)],
    )
    .unwrap();
    plan.prepare().unwrap();
    let (mut s_w, mut r_r) = duplex(1 << 20);
    let (mut r_w, _s_r) = duplex(1 << 20);
    let header = pb::FileHeader {
        transfer_id: TID.into(),
        index: 0,
        offset: 0,
    };
    s_w.write_all(&data(30_000, 0)).await.unwrap();
    drop(s_w); // connection lost mid-file
    let progress = AtomicU64::new(0);
    let r = plan
        .receive_file(&header, &mut r_r, &mut r_w, 8192, &progress)
        .await;
    assert!(matches!(r, Err(TransferError::Stream(_))), "{r:?}");
    assert_eq!(plan.resume_points(&[false])[0].offset, 30_000);
}

#[tokio::test]
async fn source_change_detected() {
    let src_dir = tempfile::tempdir().unwrap();
    let src = src_dir.path().join("f");
    std::fs::write(&src, b"12345").unwrap();
    let mut entry = file_entry(&src, "f");
    entry.size = 10; // manifest no longer matches the file
    let ((mut w, mut r), _) = bi();
    let p = AtomicU64::new(0);
    let res = send_file(
        &mut w,
        &mut r,
        TID,
        0,
        &entry,
        0,
        &SendOptions::default(),
        &p,
    )
    .await;
    assert!(matches!(res, Err(TransferError::SourceChanged(_))));
}

#[test]
fn plan_rejects_malicious_offers() {
    let dst = tempfile::tempdir().unwrap();
    let f = |p: &str| wire_entry(p, pb::EntryKind::File, 1);
    let d = |p: &str| wire_entry(p, pb::EntryKind::Directory, 0);
    let cases: Vec<Vec<pb::ManifestEntry>> = vec![
        vec![f("../escape")],
        vec![f("/abs")],
        vec![f("a"), f("a")],
        vec![f("a"), f("a/b")],
        vec![wire_entry("d", pb::EntryKind::Directory, 5)],
        vec![wire_entry("x", pb::EntryKind::Unspecified, 0)],
        vec![d(".noosync-partial")],
        vec![],
    ];
    for c in cases {
        assert!(ReceivePlan::new(dst.path(), TID, &c).is_err(), "{c:?}");
    }
    assert!(ReceivePlan::new(dst.path(), "../../x", &[f("ok")]).is_err());
    let huge = vec![
        wire_entry("a", pb::EntryKind::File, u64::MAX),
        wire_entry("b", pb::EntryKind::File, 1),
    ];
    assert!(ReceivePlan::new(dst.path(), TID, &huge).is_err());
}

#[test]
fn plan_renames_conflicting_roots_and_creates_dirs() {
    let dst = tempfile::tempdir().unwrap();
    std::fs::create_dir(dst.path().join("photos")).unwrap();
    std::fs::write(dst.path().join("notes.txt"), b"old").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("/tmp", dst.path().join("linked")).unwrap();
    let plan = ReceivePlan::new(
        dst.path(),
        TID,
        &[
            wire_entry("photos", pb::EntryKind::Directory, 0),
            wire_entry("photos/empty", pb::EntryKind::Directory, 0),
            wire_entry("photos/a.jpg", pb::EntryKind::File, 3),
            wire_entry("notes.txt", pb::EntryKind::File, 3),
            wire_entry("linked/x", pb::EntryKind::File, 3),
        ],
    )
    .unwrap();
    let locals: Vec<_> = plan
        .entries
        .iter()
        .map(|e| e.local.strip_prefix(dst.path()).unwrap().to_path_buf())
        .collect();
    assert_eq!(locals[0], Path::new("photos (1)"));
    assert_eq!(locals[2], Path::new("photos (1)/a.jpg"));
    assert_eq!(locals[3], Path::new("notes (1).txt"));
    #[cfg(unix)]
    assert_eq!(locals[4], Path::new("linked (1)/x"));
    plan.prepare().unwrap();
    assert!(dst.path().join("photos (1)/empty").is_dir());
    assert_eq!(std::fs::read(dst.path().join("notes.txt")).unwrap(), b"old");
}

#[test]
fn space_check_rejects_impossible_sizes() {
    let dst = tempfile::tempdir().unwrap();
    let plan = ReceivePlan::new(
        dst.path(),
        TID,
        &[wire_entry("huge", pb::EntryKind::File, u64::MAX / 2)],
    )
    .unwrap();
    assert!(matches!(
        plan.check_space(&[false]),
        Err(TransferError::InsufficientSpace { .. })
    ));
}

#[test]
fn store_tracks_history_and_resume_state() {
    let db = noosync_core::Db::open_in_memory().unwrap();
    let store = TransferStore::new(db).unwrap();
    let src = tempfile::tempdir().unwrap();
    std::fs::write(src.path().join("a"), b"abc").unwrap();
    let m = build_manifest(&[src.path().join("a")]).unwrap();
    store
        .create(
            TID,
            Direction::Outgoing,
            "PEER",
            "peer",
            TransferStatus::Active,
            "a",
            &m,
        )
        .unwrap();
    store.mark_file_done(TID, 0).unwrap();
    store.mark_file_done(TID, 0).unwrap();
    assert_eq!(store.completed_files(TID, 1).unwrap(), vec![true]);
    store.set_done_bytes(TID, 3).unwrap();
    assert_eq!(store.interrupted_outgoing().unwrap().len(), 1);
    store
        .set_status(TID, TransferStatus::Completed, None)
        .unwrap();
    let rec = store.get(TID).unwrap().unwrap();
    assert_eq!(rec.status, TransferStatus::Completed);
    assert_eq!(rec.done_bytes, 3);
    assert_eq!(store.manifest(TID).unwrap().unwrap(), m);
    assert!(store.interrupted_outgoing().unwrap().is_empty());
    assert_eq!(store.list(10).unwrap().len(), 1);
}
