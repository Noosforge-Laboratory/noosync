//! Live transfer progress, throughput estimation and throttled UI events.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use noosync_ipc::{Event, TransferInfo};
use noosync_transfer::TransferRecord;

use crate::Inner;

const TICK: Duration = Duration::from_millis(500);
const PERSIST_EVERY: Duration = Duration::from_secs(2);

pub struct Tracker {
    pub done: AtomicU64,
    sample: Mutex<Sample>,
}

struct Sample {
    last_done: u64,
    at: Instant,
    rate: f64,
    emitted_done: u64,
    persisted_at: Instant,
}

impl Tracker {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            done: AtomicU64::new(0),
            sample: Mutex::new(Sample {
                last_done: 0,
                at: now,
                rate: 0.0,
                emitted_done: u64::MAX,
                persisted_at: now,
            }),
        }
    }

    pub fn rate(&self) -> f64 {
        self.sample.lock().unwrap_or_else(|e| e.into_inner()).rate
    }

    /// Reset the baseline (e.g. after resume negotiation) without a rate spike.
    pub fn reset_to(&self, done: u64) {
        self.done.store(done, Ordering::Relaxed);
        let mut s = self.sample.lock().unwrap_or_else(|e| e.into_inner());
        s.last_done = done;
        s.at = Instant::now();
    }
}

#[derive(Default)]
pub struct ProgressRegistry {
    map: Mutex<HashMap<String, Arc<Tracker>>>,
}

impl ProgressRegistry {
    pub fn tracker(&self, id: &str) -> Arc<Tracker> {
        self.map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(id.to_string())
            .or_insert_with(|| Arc::new(Tracker::new()))
            .clone()
    }

    pub fn get(&self, id: &str) -> Option<Arc<Tracker>> {
        self.map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned()
    }

    pub fn remove(&self, id: &str) {
        self.map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
    }

    fn snapshot(&self) -> Vec<(String, Arc<Tracker>)> {
        self.map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }
}

pub fn to_info(rec: TransferRecord, tracker: Option<&Tracker>) -> TransferInfo {
    let live = !rec.status.is_terminal();
    let (done, rate) = match tracker {
        Some(t) if live => (
            t.done.load(Ordering::Relaxed).min(rec.total_bytes),
            t.rate(),
        ),
        _ => (rec.done_bytes, 0.0),
    };
    TransferInfo {
        id: rec.id,
        direction: match rec.direction {
            noosync_transfer::Direction::Outgoing => "outgoing".into(),
            noosync_transfer::Direction::Incoming => "incoming".into(),
        },
        peer: rec.peer,
        peer_name: rec.peer_name,
        status: rec.status.as_str().into(),
        total_bytes: rec.total_bytes,
        done_bytes: done,
        file_count: rec.file_count,
        created_at: rec.created_at,
        updated_at: rec.updated_at,
        error: rec.error,
        location: rec.location,
        bytes_per_sec: rate,
    }
}

impl Inner {
    pub fn transfer_info(&self, id: &str) -> Option<TransferInfo> {
        let rec = self.transfers.get(id).ok().flatten()?;
        let t = self.progress.get(id);
        Some(to_info(rec, t.as_deref()))
    }

    /// Emit the current state of a transfer.
    pub fn transfer_changed(&self, id: &str) {
        if let Some(info) = self.transfer_info(id) {
            self.emit(Event::TransferUpdated(info));
        }
    }
}

/// Periodically sample trackers: update throughput, emit progress, persist.
pub async fn reporter(inner: Arc<Inner>) {
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        for (id, t) in inner.progress.snapshot() {
            let done = t.done.load(Ordering::Relaxed);
            let (emit, persist) = {
                let mut s = t.sample.lock().unwrap_or_else(|e| e.into_inner());
                let now = Instant::now();
                let dt = now.duration_since(s.at).as_secs_f64();
                if dt > 0.0 {
                    let inst = done.saturating_sub(s.last_done) as f64 / dt;
                    // Exponential moving average for a stable display.
                    s.rate = if s.rate == 0.0 {
                        inst
                    } else {
                        0.6 * s.rate + 0.4 * inst
                    };
                    if done == s.last_done && s.rate < 1.0 {
                        s.rate = 0.0;
                    }
                }
                s.last_done = done;
                s.at = now;
                let emit = done != s.emitted_done || s.rate > 0.0;
                s.emitted_done = done;
                let persist = now.duration_since(s.persisted_at) >= PERSIST_EVERY;
                if persist {
                    s.persisted_at = now;
                }
                (emit, persist)
            };
            if persist {
                let _ = inner.transfers.set_done_bytes(&id, done);
            }
            if emit {
                inner.transfer_changed(&id);
            }
        }
    }
}
