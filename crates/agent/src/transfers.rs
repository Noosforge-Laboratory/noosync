//! Transfer orchestration: offers, consent, resume, retries and cancellation.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use noosync_identity::DeviceId;
use noosync_ipc::{Event, TransferPrompt};
use noosync_network::{PeerConnection, RecvStream, SendStream};
use noosync_protocol::pb::{self, envelope::Body};
use noosync_protocol::{read_envelope, write_envelope};
use noosync_transfer::receiver::validate_transfer_id;
use noosync_transfer::{
    Direction, EntryKind, LocalEntry, LocalManifest, RateLimiter, ReceivePlan, ReceivePolicy,
    SendOptions, TransferError, TransferStatus, build_manifest, send_file,
};
use tokio::sync::{Semaphore, oneshot, watch};
use tokio::task::JoinSet;

use crate::progress::Tracker;
use crate::util::clean_name;
use crate::{AgentError, Inner};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    Running,
    Pause,
    Cancel,
    /// The agent is shutting down; resume automatically on next start.
    Shutdown,
}

struct Outgoing {
    stop: watch::Sender<Stop>,
}

pub struct Incoming {
    plan: ReceivePlan,
    peer: DeviceId,
    completed: Mutex<Vec<bool>>,
    in_flight: Mutex<HashSet<u32>>,
    tracker: Arc<Tracker>,
    chunk_size: usize,
    cancel: watch::Sender<bool>,
    /// Files copied on the sender: put them on our clipboard when complete.
    clipboard: bool,
}

struct PendingPrompt {
    prompt: TransferPrompt,
    decide: oneshot::Sender<bool>,
}

pub struct TransferState {
    /// One permit per outgoing transfer allowed to connect at a time.
    queue: Arc<Semaphore>,
    outgoing: Mutex<HashMap<String, Outgoing>>,
    incoming: Mutex<HashMap<String, Arc<Incoming>>>,
    prompts: Mutex<HashMap<String, PendingPrompt>>,
    /// Outgoing transfers that carry copied files ("clipboard" purpose).
    purposes: Mutex<HashMap<String, &'static str>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl TransferState {
    pub fn new(max_active: usize) -> Self {
        Self {
            queue: Arc::new(Semaphore::new(max_active.max(1))),
            outgoing: Mutex::default(),
            incoming: Mutex::default(),
            prompts: Mutex::default(),
            purposes: Mutex::default(),
        }
    }

    pub fn prompts(&self) -> Vec<TransferPrompt> {
        lock(&self.prompts)
            .values()
            .map(|p| p.prompt.clone())
            .collect()
    }

    pub fn decide(&self, id: &str, accept: bool) -> bool {
        match lock(&self.prompts).remove(id) {
            Some(p) => p.decide.send(accept).is_ok(),
            None => false,
        }
    }

    pub fn shutdown_all(&self) {
        for o in lock(&self.outgoing).values() {
            let _ = o.stop.send(Stop::Shutdown);
        }
    }

    pub fn outgoing_count(&self) -> usize {
        lock(&self.outgoing).len()
    }

    fn stop_outgoing(&self, id: &str, how: Stop) -> bool {
        lock(&self.outgoing)
            .get(id)
            .map(|o| o.stop.send(how).is_ok())
            .unwrap_or(false)
    }
}

// ---------------------------------------------------------------------------
// Local API entry points
// ---------------------------------------------------------------------------

/// Start sending `paths` to a trusted device. Returns the transfer ID.
pub async fn start_send(
    inner: &Arc<Inner>,
    peer: DeviceId,
    paths: Vec<PathBuf>,
) -> Result<String, AgentError> {
    start_send_purpose(inner, peer, paths, "", u64::MAX).await
}

/// Like [`start_send`], for a purpose ("clipboard": copied files) and with a
/// size limit.
pub async fn start_send_purpose(
    inner: &Arc<Inner>,
    peer: DeviceId,
    paths: Vec<PathBuf>,
    purpose: &'static str,
    max_bytes: u64,
) -> Result<String, AgentError> {
    let dev = inner
        .trust
        .get(peer)?
        .ok_or_else(|| AgentError::NotPaired(peer.short()))?;
    if paths.is_empty() {
        return Err(AgentError::Invalid("no files selected".into()));
    }
    let manifest = tokio::task::spawn_blocking(move || build_manifest(&paths))
        .await
        .map_err(|e| AgentError::Invalid(e.to_string()))??;
    if !manifest.skipped.is_empty() {
        tracing::info!(
            count = manifest.skipped.len(),
            "skipping symlinks/special files"
        );
    }
    if manifest.total_bytes() > max_bytes {
        return Err(AgentError::Invalid(format!(
            "{} bytes is more than the limit of {max_bytes}",
            manifest.total_bytes()
        )));
    }
    let id = noosync_core::util::random_id()?;
    if !purpose.is_empty() {
        lock(&inner.transfer_state.purposes).insert(id.clone(), purpose);
    }
    let location = describe_sources(&manifest);
    inner.transfers.create(
        &id,
        Direction::Outgoing,
        &peer.to_string(),
        &dev.name,
        TransferStatus::Queued,
        &location,
        &manifest,
    )?;
    spawn_outgoing(inner, id.clone());
    inner.transfer_changed(&id);
    Ok(id)
}

fn describe_sources(m: &LocalManifest) -> String {
    let roots: Vec<&str> = m
        .entries
        .iter()
        .filter(|e| !e.path.contains('/'))
        .map(|e| e.path.as_str())
        .collect();
    match roots.as_slice() {
        [one] => (*one).to_string(),
        many => format!("{} items", many.len()),
    }
}

pub fn pause(inner: &Arc<Inner>, id: &str) -> Result<(), AgentError> {
    if inner.transfer_state.stop_outgoing(id, Stop::Pause) {
        Ok(())
    } else {
        Err(AgentError::Invalid(
            "only active outgoing transfers can be paused".into(),
        ))
    }
}

pub fn resume(inner: &Arc<Inner>, id: &str) -> Result<(), AgentError> {
    let rec = inner
        .transfers
        .get(id)?
        .ok_or_else(|| AgentError::Invalid("unknown transfer".into()))?;
    if rec.direction != Direction::Outgoing {
        return Err(AgentError::Invalid(
            "incoming transfers resume automatically when the sender reconnects".into(),
        ));
    }
    if !matches!(
        rec.status,
        TransferStatus::Paused | TransferStatus::Failed | TransferStatus::Retrying
    ) {
        return Err(AgentError::Invalid(format!(
            "transfer is {}",
            rec.status.as_str()
        )));
    }
    if lock(&inner.transfer_state.outgoing).contains_key(id) {
        return Err(AgentError::Invalid("transfer is already running".into()));
    }
    spawn_outgoing(inner, id.to_string());
    Ok(())
}

pub fn cancel(inner: &Arc<Inner>, id: &str) -> Result<(), AgentError> {
    let rec = inner
        .transfers
        .get(id)?
        .ok_or_else(|| AgentError::Invalid("unknown transfer".into()))?;
    if rec.status.is_terminal() {
        return Err(AgentError::Invalid(format!(
            "transfer is {}",
            rec.status.as_str()
        )));
    }
    match rec.direction {
        Direction::Outgoing => {
            if !inner.transfer_state.stop_outgoing(id, Stop::Cancel) {
                inner
                    .transfers
                    .set_status(id, TransferStatus::Cancelled, None)?;
                inner.transfer_changed(id);
            }
        }
        Direction::Incoming => {
            inner.transfer_state.decide(id, false);
            let state = lock(&inner.transfer_state.incoming).remove(id);
            if let Some(s) = &state {
                let _ = s.cancel.send(true);
                s.plan.cleanup();
            } else if let Ok(Some(m)) = inner.transfers.manifest(id) {
                // Not connected: still remove partial data.
                let plan = ReceivePlan {
                    transfer_id: id.to_string(),
                    dest_root: PathBuf::from(&rec.location),
                    entries: m.entries,
                };
                plan.cleanup();
            }
            inner
                .transfers
                .set_status(id, TransferStatus::Cancelled, None)?;
            inner.progress.remove(id);
            inner.transfer_changed(id);
        }
    }
    Ok(())
}

/// After a restart, continue outgoing transfers that were in progress and
/// mark incoming ones as waiting for their sender.
pub fn resume_interrupted(inner: &Arc<Inner>) {
    match inner.transfers.interrupted_outgoing() {
        Ok(list) => {
            for rec in list {
                tracing::info!(id = %rec.id, "resuming interrupted transfer");
                spawn_outgoing(inner, rec.id);
            }
        }
        Err(e) => tracing::warn!("cannot load interrupted transfers: {e}"),
    }
}

// ---------------------------------------------------------------------------
// Sender
// ---------------------------------------------------------------------------

fn spawn_outgoing(inner: &Arc<Inner>, id: String) {
    let (tx, rx) = watch::channel(Stop::Running);
    lock(&inner.transfer_state.outgoing).insert(id.clone(), Outgoing { stop: tx });
    let inner = inner.clone();
    tokio::spawn(async move {
        let result = outgoing_loop(&inner, &id, rx.clone()).await;
        let stop = *rx.borrow();
        let (status, error) = match result {
            Ok(()) => (TransferStatus::Completed, None),
            Err(AgentError::Cancelled) if stop == Stop::Pause => (TransferStatus::Paused, None),
            Err(AgentError::Cancelled) if stop == Stop::Shutdown => (
                TransferStatus::Retrying,
                Some("agent stopped; will resume on next start".to_string()),
            ),
            Err(AgentError::Cancelled) => (TransferStatus::Cancelled, None),
            Err(AgentError::Peer {
                code: pb::ErrorCode::Declined,
                message,
            }) => (TransferStatus::Declined, Some(message)),
            Err(e) => (TransferStatus::Failed, Some(e.to_string())),
        };
        if let Some(t) = inner.progress.get(&id) {
            let done = if status == TransferStatus::Completed {
                inner
                    .transfers
                    .get(&id)
                    .ok()
                    .flatten()
                    .map_or(0, |r| r.total_bytes)
            } else {
                t.done.load(Ordering::Relaxed)
            };
            let _ = inner.transfers.set_done_bytes(&id, done);
        }
        let _ = inner.transfers.set_status(&id, status, error.as_deref());
        lock(&inner.transfer_state.outgoing).remove(&id);
        if status.is_terminal() {
            lock(&inner.transfer_state.purposes).remove(&id);
        }
        inner.progress.remove(&id);
        tracing::info!(%id, status = status.as_str(), error = error.as_deref().unwrap_or(""), "outgoing transfer finished");
        inner.transfer_changed(&id);
    });
}

async fn outgoing_loop(
    inner: &Arc<Inner>,
    id: &str,
    mut stop: watch::Receiver<Stop>,
) -> Result<(), AgentError> {
    let rec = inner
        .transfers
        .get(id)?
        .ok_or_else(|| AgentError::Invalid("unknown transfer".into()))?;
    let manifest = inner
        .transfers
        .manifest(id)?
        .ok_or_else(|| AgentError::Invalid("missing manifest".into()))?;
    let peer: DeviceId = rec
        .peer
        .parse()
        .map_err(|_| AgentError::Invalid("bad peer id".into()))?;
    let tracker = inner.progress.tracker(id);
    let max_retries = inner.cfg().transfer.max_retries;
    let mut attempt: u32 = 0;
    loop {
        if *stop.borrow() != Stop::Running {
            return Err(AgentError::Cancelled);
        }
        // Wait for a queue slot. It is held for this attempt only, so a
        // transfer backing off after a network error does not block others.
        let permit = match inner.transfer_state.queue.clone().try_acquire_owned() {
            Ok(p) => p,
            Err(_) => {
                inner
                    .transfers
                    .set_status(id, TransferStatus::Queued, None)?;
                inner.transfer_changed(id);
                tokio::select! {
                    p = inner.transfer_state.queue.clone().acquire_owned() => {
                        p.map_err(|_| AgentError::Cancelled)?
                    }
                    _ = stop.changed() => return Err(AgentError::Cancelled),
                }
            }
        };
        let result = outgoing_session(inner, id, peer, &manifest, &tracker, &mut stop).await;
        drop(permit);
        match result {
            Ok(()) => return Ok(()),
            Err(e) if e.is_retryable() && attempt < max_retries => {
                attempt += 1;
                let delay = Duration::from_secs((1u64 << attempt.min(5)).min(30));
                tracing::info!(%id, attempt, ?delay, "transfer interrupted: {e}; retrying");
                inner.transfers.set_status(
                    id,
                    TransferStatus::Retrying,
                    Some(&format!("{e} (retry {attempt}/{max_retries})")),
                )?;
                inner.transfer_changed(id);
                tokio::select! {
                    () = tokio::time::sleep(delay) => {}
                    _ = stop.changed() => return Err(AgentError::Cancelled),
                }
            }
            Err(e) => return Err(e),
        }
    }
}

fn peer_error(e: pb::Error) -> AgentError {
    AgentError::Peer {
        code: pb::ErrorCode::try_from(e.code).unwrap_or(pb::ErrorCode::Unspecified),
        message: e.message,
    }
}

async fn notify_stop(send: &mut SendStream, how: Stop) {
    let env = match how {
        Stop::Pause | Stop::Shutdown => {
            pb::Envelope::error(pb::ErrorCode::Busy, "paused by sender")
        }
        _ => pb::Envelope::error(pb::ErrorCode::Declined, "cancelled by sender"),
    };
    let _ = write_envelope(send, &env).await;
    let _ = send.finish();
    // Give the frame a moment to leave before streams are dropped.
    let _ = tokio::time::timeout(Duration::from_millis(500), send.stopped()).await;
}

async fn outgoing_session(
    inner: &Arc<Inner>,
    id: &str,
    peer: DeviceId,
    manifest: &LocalManifest,
    tracker: &Arc<Tracker>,
    stop: &mut watch::Receiver<Stop>,
) -> Result<(), AgentError> {
    let conn = crate::connections::connect_to(inner, peer).await?;
    let (mut csend, mut crecv) = conn.open_bi().await?;
    let cfg = inner.cfg();
    let purpose = lock(&inner.transfer_state.purposes)
        .get(id)
        .copied()
        .unwrap_or_default()
        .to_string();
    write_envelope(
        &mut csend,
        &pb::Envelope::new(Body::TransferOffer(pb::TransferOffer {
            transfer_id: id.to_string(),
            sender: Some(inner.local_info()),
            entries: manifest.to_wire(),
            total_bytes: manifest.total_bytes(),
            purpose,
        })),
    )
    .await?;
    inner
        .transfers
        .set_status(id, TransferStatus::AwaitingConsent, None)?;
    inner.transfer_changed(id);

    let wait = Duration::from_secs(cfg.transfer.consent_timeout_secs + 30);
    let answer = tokio::select! {
        r = tokio::time::timeout(wait, read_envelope(&mut crecv)) => {
            r.map_err(|_| AgentError::Timeout("waiting for the receiver to accept"))??
        }
        _ = stop.changed() => {
            let how = *stop.borrow();
            notify_stop(&mut csend, how).await;
            return Err(AgentError::Cancelled);
        }
    };
    let answer = match answer.body {
        Some(Body::TransferAnswer(a)) => a,
        Some(Body::Error(e)) => return Err(peer_error(e)),
        _ => return Err(AgentError::Invalid("unexpected reply to offer".into())),
    };
    if !answer.accepted {
        return Err(AgentError::Peer {
            code: pb::ErrorCode::try_from(answer.code).unwrap_or(pb::ErrorCode::Declined),
            message: answer.reason,
        });
    }
    inner
        .transfers
        .set_status(id, TransferStatus::Active, None)?;

    // Resume negotiation.
    let resume: HashMap<u32, (u64, bool)> = answer
        .resume
        .iter()
        .map(|r| (r.index, (r.offset, r.complete)))
        .collect();
    let mut work = Vec::new();
    let mut base = 0u64;
    for (i, e) in manifest.entries.iter().enumerate() {
        if e.kind != EntryKind::File {
            continue;
        }
        let idx = u32::try_from(i).map_err(|_| AgentError::Invalid("too many entries".into()))?;
        let (offset, complete) = resume.get(&idx).copied().unwrap_or((0, false));
        if complete {
            base += e.size;
            inner.transfers.mark_file_done(id, i)?;
        } else {
            let offset = offset.min(e.size);
            base += offset;
            work.push((idx, e.clone(), offset));
        }
    }
    tracker.reset_to(base);
    inner.transfer_changed(id);

    // Watch the control stream for a cancel/pause from the receiver.
    let (ctl_tx, mut ctl_rx) = oneshot::channel();
    let ctl_task = tokio::spawn(async move {
        let _ = ctl_tx.send(read_envelope(&mut crecv).await);
    });

    let opts = SendOptions {
        chunk_size: cfg.transfer.chunk_size,
        rate: RateLimiter::new(cfg.transfer.max_bytes_per_sec).map(Arc::new),
    };
    let sem = Arc::new(Semaphore::new(cfg.transfer.parallel_files));
    let mut set = JoinSet::new();
    for (idx, entry, offset) in work {
        let conn = conn.clone();
        let id = id.to_string();
        let opts = opts.clone();
        let tracker = tracker.clone();
        let sem = sem.clone();
        set.spawn(async move {
            let _permit = sem
                .acquire_owned()
                .await
                .map_err(|_| AgentError::Cancelled)?;
            send_one(&conn, &id, idx, &entry, offset, &opts, &tracker).await
        });
    }
    let outcome: Result<(), AgentError> = loop {
        tokio::select! {
            next = set.join_next() => match next {
                None => break Ok(()),
                Some(Ok(Ok(idx))) => { inner.transfers.mark_file_done(id, idx as usize)?; }
                Some(Ok(Err(e))) => break Err(e),
                Some(Err(e)) => break Err(AgentError::Invalid(format!("send task failed: {e}"))),
            },
            ctl = &mut ctl_rx => {
                break match ctl {
                    Ok(Ok(env)) => match env.body {
                        Some(Body::Error(e)) => Err(peer_error(e)),
                        _ => Err(AgentError::Invalid("unexpected control message".into())),
                    },
                    Ok(Err(e)) => Err(AgentError::Framing(e)),
                    Err(_) => Err(AgentError::Offline("control stream lost".into())),
                };
            }
            _ = stop.changed() => {
                set.abort_all();
                ctl_task.abort();
                let how = *stop.borrow();
            notify_stop(&mut csend, how).await;
                return Err(AgentError::Cancelled);
            }
        }
    };
    if outcome.is_err() {
        set.abort_all();
    }
    ctl_task.abort();
    outcome?;
    let _ = csend.finish();
    Ok(())
}

async fn send_one(
    conn: &PeerConnection,
    id: &str,
    idx: u32,
    entry: &LocalEntry,
    mut offset: u64,
    opts: &SendOptions,
    tracker: &Tracker,
) -> Result<u32, AgentError> {
    let mut integrity_retries = 0;
    loop {
        let (mut s, mut r) = conn.open_bi().await?;
        match send_file(&mut s, &mut r, id, idx, entry, offset, opts, &tracker.done).await {
            Ok(()) => return Ok(idx),
            Err(TransferError::Rejected {
                code: pb::ErrorCode::Integrity,
                message,
            }) if integrity_retries < 2 => {
                tracing::warn!(file = %entry.path, "integrity check failed ({message}); resending");
                tracker
                    .done
                    .fetch_sub(entry.size - offset, Ordering::Relaxed);
                integrity_retries += 1;
                offset = 0;
            }
            Err(e) => return Err(e.into()),
        }
    }
}

// ---------------------------------------------------------------------------
// Receiver
// ---------------------------------------------------------------------------

async fn reject(
    send: &mut SendStream,
    id: &str,
    code: pb::ErrorCode,
    reason: impl Into<String>,
) -> Result<(), AgentError> {
    write_envelope(
        send,
        &pb::Envelope::new(Body::TransferAnswer(pb::TransferAnswer {
            transfer_id: id.to_string(),
            accepted: false,
            code: code as i32,
            reason: reason.into(),
            resume: Vec::new(),
        })),
    )
    .await?;
    let _ = send.finish();
    Ok(())
}

fn same_entries(stored: &[LocalEntry], offered: &[pb::ManifestEntry]) -> bool {
    stored.len() == offered.len()
        && stored.iter().zip(offered).all(|(s, o)| {
            let kind = match s.kind {
                EntryKind::File => pb::EntryKind::File as i32,
                EntryKind::Directory => pb::EntryKind::Directory as i32,
            };
            s.path == o.path && s.size == o.size && kind == o.kind
        })
}

pub async fn handle_offer(
    inner: Arc<Inner>,
    conn: PeerConnection,
    mut send: SendStream,
    mut recv: RecvStream,
    offer: pb::TransferOffer,
) -> Result<(), AgentError> {
    let peer = conn.peer_id();
    let id = offer.transfer_id.clone();
    if validate_transfer_id(&id).is_err() {
        return reject(
            &mut send,
            &id,
            pb::ErrorCode::BadRequest,
            "invalid transfer id",
        )
        .await;
    }
    let device = inner
        .trust
        .get(peer)?
        .ok_or_else(|| AgentError::NotPaired(peer.short()))?;
    let cfg = inner.cfg();
    // Copied files: allowed by the CLIPBOARD permission, never prompted,
    // delivered to a private cache instead of Downloads.
    let clipboard = offer.purpose == "clipboard";
    if clipboard
        && !(cfg.kvm.clipboard
            && matches!(
                inner
                    .trust
                    .authorize(peer, noosync_permissions::Capability::Clipboard),
                Ok(Ok(_))
            ))
    {
        return reject(
            &mut send,
            &id,
            pb::ErrorCode::Unauthorized,
            "clipboard sharing is not allowed for this device",
        )
        .await;
    }

    let (plan, completed, needs_consent) = match inner.transfers.get(&id)? {
        Some(rec) if rec.direction == Direction::Incoming && rec.peer == peer.to_string() => {
            match rec.status {
                TransferStatus::Completed => {
                    // Idempotent: everything is already here.
                    let plan = ReceivePlan {
                        transfer_id: id.clone(),
                        dest_root: PathBuf::from(&rec.location),
                        entries: inner.transfers.manifest(&id)?.unwrap_or_default().entries,
                    };
                    let all = vec![true; plan.entries.len()];
                    return accept(&mut send, &id, plan.resume_points(&all)).await;
                }
                s if s.is_terminal() => {
                    return reject(
                        &mut send,
                        &id,
                        pb::ErrorCode::Declined,
                        format!("transfer was {}", s.as_str()),
                    )
                    .await;
                }
                status => {
                    let stored = inner.transfers.manifest(&id)?.unwrap_or_default();
                    if !same_entries(&stored.entries, &offer.entries) {
                        return reject(
                            &mut send,
                            &id,
                            pb::ErrorCode::BadRequest,
                            "offer does not match the interrupted transfer",
                        )
                        .await;
                    }
                    let plan = ReceivePlan {
                        transfer_id: id.clone(),
                        dest_root: PathBuf::from(&rec.location),
                        entries: stored.entries,
                    };
                    let completed = inner.transfers.completed_files(&id, plan.entries.len())?;
                    (plan, completed, status == TransferStatus::AwaitingConsent)
                }
            }
        }
        Some(_) => {
            return reject(
                &mut send,
                &id,
                pb::ErrorCode::BadRequest,
                "transfer id already in use",
            )
            .await;
        }
        None => {
            let dest = if clipboard {
                inner.paths.data_dir.join("clipboard").join(&id)
            } else {
                cfg.download_dir(&inner.paths)
            };
            let policy = ReceivePolicy {
                max_file_size: cfg.transfer.max_file_size,
                max_transfer_size: cfg.transfer.max_transfer_size,
                blocked_extensions: cfg.transfer.blocked_extensions.clone(),
            };
            let plan = match ReceivePlan::new(&dest, &id, &offer.entries)
                .and_then(|p| policy.check(&p.entries).map(|()| p))
            {
                Ok(p) => p,
                Err(e) => {
                    inner
                        .trust
                        .audit(Some(peer), "transfer_rejected", &e.to_string())?;
                    return reject(&mut send, &id, e.code(), e.to_string()).await;
                }
            };
            let stored = LocalManifest {
                entries: plan.entries.clone(),
                skipped: Vec::new(),
            };
            inner.transfers.create(
                &id,
                Direction::Incoming,
                &peer.to_string(),
                &device.name,
                TransferStatus::AwaitingConsent,
                &dest.display().to_string(),
                &stored,
            )?;
            inner.transfer_changed(&id);
            let n = plan.entries.len();
            (plan, vec![false; n], true)
        }
    };

    if let Err(e) = plan.check_space(&completed) {
        inner
            .transfers
            .set_status(&id, TransferStatus::Failed, Some(&e.to_string()))?;
        inner.transfer_changed(&id);
        return reject(&mut send, &id, e.code(), e.to_string()).await;
    }

    if needs_consent && !device.auto_accept && !clipboard {
        let prompt = TransferPrompt {
            transfer_id: id.clone(),
            device_id: peer.to_string(),
            device_name: device.name.clone(),
            file_count: plan
                .entries
                .iter()
                .filter(|e| e.kind == EntryKind::File)
                .count() as u64,
            total_bytes: plan.total_bytes(),
            preview: offer
                .entries
                .iter()
                .take(8)
                .map(|e| clean_name(&e.path))
                .collect(),
            destination: plan.dest_root.clone(),
        };
        let (tx, rx) = oneshot::channel();
        lock(&inner.transfer_state.prompts).insert(
            id.clone(),
            PendingPrompt {
                prompt: prompt.clone(),
                decide: tx,
            },
        );
        inner.emit(Event::TransferRequested(prompt));
        let timeout = Duration::from_secs(cfg.transfer.consent_timeout_secs);
        let accepted = tokio::select! {
            r = tokio::time::timeout(timeout, rx) => matches!(r, Ok(Ok(true))),
            _ = conn.closed() => false,
        };
        lock(&inner.transfer_state.prompts).remove(&id);
        if !accepted {
            inner
                .transfers
                .set_status(&id, TransferStatus::Declined, None)?;
            inner.transfer_changed(&id);
            inner.trust.audit(Some(peer), "transfer_declined", &id)?;
            return reject(
                &mut send,
                &id,
                pb::ErrorCode::Declined,
                "declined by the receiving user",
            )
            .await;
        }
    }

    if let Err(e) = plan.prepare() {
        inner
            .transfers
            .set_status(&id, TransferStatus::Failed, Some(&e.to_string()))?;
        inner.transfer_changed(&id);
        return reject(&mut send, &id, e.code(), e.to_string()).await;
    }
    let resume = plan.resume_points(&completed);
    let tracker = inner.progress.tracker(&id);
    let base: u64 = resume.iter().map(|r| r.offset).sum();
    tracker.reset_to(base);
    let (cancel_tx, mut cancel_rx) = watch::channel(false);
    let state = Arc::new(Incoming {
        plan,
        peer,
        completed: Mutex::new(completed),
        in_flight: Mutex::default(),
        tracker,
        chunk_size: cfg.transfer.chunk_size,
        cancel: cancel_tx,
        clipboard,
    });
    lock(&inner.transfer_state.incoming).insert(id.clone(), state.clone());
    inner
        .transfers
        .set_status(&id, TransferStatus::Active, None)?;
    inner.trust.audit(Some(peer), "transfer_accepted", &id)?;
    inner.transfer_changed(&id);
    accept(&mut send, &id, resume).await?;
    if lock(&state.completed)
        .iter()
        .zip(&state.plan.entries)
        .all(|(c, e)| *c || e.kind == EntryKind::Directory)
    {
        complete_incoming(&inner, &state);
    }

    // Follow the control stream until the sender finishes or stops.
    let ended = tokio::select! {
        env = read_envelope(&mut recv) => Some(env),
        _ = cancel_rx.changed() => None,
    };
    let still_ours = lock(&inner.transfer_state.incoming)
        .get(&id)
        .is_some_and(|s| Arc::ptr_eq(s, &state));
    match ended {
        None => {
            let _ = write_envelope(
                &mut send,
                &pb::Envelope::error(pb::ErrorCode::Declined, "cancelled by receiver"),
            )
            .await;
            let _ = send.finish();
            let _ = tokio::time::timeout(Duration::from_millis(500), send.stopped()).await;
        }
        Some(env) if still_ours => {
            // Let in-flight files settle; a clean close normally follows the last file.
            for _ in 0..100 {
                if lock(&state.in_flight).is_empty() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            let all_done = lock(&state.completed)
                .iter()
                .zip(&state.plan.entries)
                .all(|(c, e)| *c || e.kind == EntryKind::Directory);
            if all_done {
                complete_incoming(&inner, &state);
                return Ok(());
            }
            let (status, msg) = match env.map(|e| e.body) {
                Ok(Some(Body::Error(e))) if e.code == pb::ErrorCode::Declined as i32 => {
                    (TransferStatus::Cancelled, Some(e.message))
                }
                Ok(Some(Body::Error(e))) if e.code == pb::ErrorCode::Busy as i32 => {
                    (TransferStatus::Paused, Some(e.message))
                }
                _ => (
                    TransferStatus::Retrying,
                    Some("sender disconnected; waiting for it to resume".to_string()),
                ),
            };
            lock(&inner.transfer_state.incoming).remove(&id);
            if status == TransferStatus::Cancelled {
                state.plan.cleanup();
                inner.progress.remove(&id);
            }
            let _ = inner
                .transfers
                .set_done_bytes(&id, state.tracker.done.load(Ordering::Relaxed));
            inner.transfers.set_status(&id, status, msg.as_deref())?;
            inner.transfer_changed(&id);
        }
        Some(_) => {} // completed or superseded by a newer session
    }
    Ok(())
}

async fn accept(
    send: &mut SendStream,
    id: &str,
    resume: Vec<pb::FileResume>,
) -> Result<(), AgentError> {
    write_envelope(
        send,
        &pb::Envelope::new(Body::TransferAnswer(pb::TransferAnswer {
            transfer_id: id.to_string(),
            accepted: true,
            code: pb::ErrorCode::Unspecified as i32,
            reason: String::new(),
            resume,
        })),
    )
    .await?;
    Ok(())
}

fn complete_incoming(inner: &Arc<Inner>, state: &Arc<Incoming>) {
    let id = &state.plan.transfer_id;
    let removed = {
        let mut map = lock(&inner.transfer_state.incoming);
        if map.get(id).is_some_and(|s| Arc::ptr_eq(s, state)) {
            map.remove(id);
            true
        } else {
            false
        }
    };
    if !removed {
        return;
    }
    state.plan.cleanup();
    let _ = inner.transfers.set_done_bytes(id, state.plan.total_bytes());
    let _ = inner
        .transfers
        .set_status(id, TransferStatus::Completed, None);
    let _ = inner
        .trust
        .audit(Some(state.peer), "transfer_completed", id);
    inner.progress.remove(id);
    tracing::info!(%id, dest = %state.plan.dest_root.display(), "incoming transfer completed");
    inner.transfer_changed(id);
    if state.clipboard {
        // The copied items themselves (top level), not their contents.
        let roots: Vec<PathBuf> = state
            .plan
            .entries
            .iter()
            .filter(|e| !e.path.contains('/'))
            .map(|e| e.local.clone())
            .collect();
        crate::kvm::apply_remote_files(inner, state.peer, roots);
    }
}

async fn file_error(
    send: &mut SendStream,
    index: u32,
    code: pb::ErrorCode,
    msg: &str,
) -> Result<(), AgentError> {
    write_envelope(
        send,
        &pb::Envelope::new(Body::FileResult(pb::FileResult {
            index,
            ok: false,
            code: code as i32,
            message: msg.to_string(),
        })),
    )
    .await?;
    let _ = send.finish();
    Ok(())
}

pub async fn handle_file(
    inner: Arc<Inner>,
    conn: PeerConnection,
    mut send: SendStream,
    mut recv: RecvStream,
    header: pb::FileHeader,
) -> Result<(), AgentError> {
    let state = lock(&inner.transfer_state.incoming)
        .get(&header.transfer_id)
        .cloned();
    let Some(state) = state else {
        return file_error(
            &mut send,
            header.index,
            pb::ErrorCode::UnknownTransfer,
            "no such active transfer",
        )
        .await;
    };
    if state.peer != conn.peer_id() {
        return file_error(
            &mut send,
            header.index,
            pb::ErrorCode::Unauthorized,
            "transfer belongs to another device",
        )
        .await;
    }
    let idx = header.index as usize;
    let already = lock(&state.completed).get(idx).copied();
    match already {
        None => {
            return file_error(
                &mut send,
                header.index,
                pb::ErrorCode::BadRequest,
                "bad index",
            )
            .await;
        }
        Some(true) => {
            return file_error(
                &mut send,
                header.index,
                pb::ErrorCode::BadRequest,
                "file already received",
            )
            .await;
        }
        Some(false) => {}
    }
    if !lock(&state.in_flight).insert(header.index) {
        return file_error(
            &mut send,
            header.index,
            pb::ErrorCode::Busy,
            "file is already being received",
        )
        .await;
    }
    let result = state
        .plan
        .receive_file(
            &header,
            &mut recv,
            &mut send,
            state.chunk_size,
            &state.tracker.done,
        )
        .await;
    // `in_flight` is cleared only after `completed` is updated (see below) so
    // the control-stream monitor never observes a half-finished state.
    let outcome = match result {
        Ok(path) => {
            tracing::debug!(file = %path.display(), "file received and verified");
            if let Err(e) = inner.transfers.mark_file_done(&header.transfer_id, idx) {
                lock(&state.in_flight).remove(&header.index);
                return Err(e.into());
            }
            let all_done = {
                let mut c = lock(&state.completed);
                c[idx] = true;
                c.iter()
                    .zip(&state.plan.entries)
                    .all(|(done, e)| *done || e.kind == EntryKind::Directory)
            };
            if all_done {
                complete_incoming(&inner, &state);
            }
            Ok(())
        }
        Err(e) => {
            tracing::info!(transfer = %header.transfer_id, index = idx, "file not completed: {e}");
            // Re-derive progress from what is actually on disk.
            let c = lock(&state.completed).clone();
            let on_disk: u64 = state.plan.resume_points(&c).iter().map(|r| r.offset).sum();
            state.tracker.reset_to(on_disk);
            Ok(())
        }
    };
    lock(&state.in_flight).remove(&header.index);
    outcome
}
