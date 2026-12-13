//! Input sharing end to end: two real agents over loopback QUIC, with the
//! OS replaced by the mock input platform (the test plays the user).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use noosync_agent::{Agent, AgentOptions, InputPlatform};
use noosync_core::{Config, Paths};
use noosync_input::backend::{CaptureCmd, CaptureEvent, ClipboardCmd, ClipboardEvent, InjectCmd};
use noosync_input::mock::{MockOs, MockPlatform, OsSide};
use noosync_input::{Desktop, Edge, InputEvent, Rect};
use noosync_ipc::{Event, KvmInfo, KvmPlacement, PeerTarget, Request, ResponseData};
use tokio::sync::broadcast;

const WAIT: Duration = Duration::from_secs(30);

struct Node {
    agent: Agent,
    os: Arc<MockOs>,
}

async fn start(home: &Path, desktop: Desktop) -> Node {
    let paths = Paths::under(home.to_path_buf());
    paths.ensure().unwrap();
    let cfg = Config::load_or_create(&paths).unwrap();
    cfg.save(&paths.config_file()).unwrap();
    let (platform, os) = MockPlatform::new(desktop);
    let mut opts = AgentOptions::new(paths);
    opts.port = Some(0);
    opts.discovery = Some(false);
    opts.input = Some(InputPlatform(Arc::new(platform)));
    Node {
        agent: Agent::start(opts).await.unwrap(),
        os,
    }
}

impl Node {
    fn id(&self) -> String {
        self.agent.device_id().to_string()
    }
    async fn req(&self, r: Request) -> ResponseData {
        self.agent.request(r).await.unwrap()
    }
    async fn kvm(&self) -> KvmInfo {
        match self.req(Request::KvmStatus).await {
            ResponseData::Kvm(k) => k,
            other => panic!("{other:?}"),
        }
    }
    async fn wait_kvm(&self, what: &str, pred: impl Fn(&KvmInfo) -> bool) -> KvmInfo {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let k = self.kvm().await;
            if pred(&k) {
                return k;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timeout waiting for {what}: {k:?}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    async fn grant(&self, other: &Node, caps: &[&str]) {
        self.req(Request::SetCapabilities {
            device_id: other.id(),
            capabilities: caps.iter().map(|c| (*c).to_string()).collect(),
        })
        .await;
    }
    async fn kvm_configure(&self, enabled: Option<bool>, place: Option<(&Node, Edge)>) {
        self.req(Request::KvmConfigure {
            enabled,
            place: place.map(|(n, e)| KvmPlacement {
                device_id: n.id(),
                edge: e.name().into(),
                start: None,
                end: None,
            }),
            unplace: None,
            clipboard: None,
            pointer: None,
        })
        .await;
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

async fn pair(a: &Node, b: &Node) {
    let mut eb = b.agent.subscribe();
    let mut ea = a.agent.subscribe();
    let ResponseData::PairStarted(started) = a
        .req(Request::Pair {
            target: PeerTarget::Address {
                addr: format!("127.0.0.1:{}", b.agent.port()),
            },
        })
        .await
    else {
        panic!()
    };
    let Event::PairRequested(on_b) =
        next_event(&mut eb, |e| matches!(e, Event::PairRequested(_))).await
    else {
        unreachable!()
    };
    for (n, id) in [(a, started.pair_id), (b, on_b.pair_id)] {
        n.req(Request::PairDecision {
            pair_id: id,
            accept: true,
        })
        .await;
    }
    next_event(&mut ea, |e| {
        matches!(e, Event::PairFinished { success: true, .. })
    })
    .await;
    next_event(&mut eb, |e| {
        matches!(e, Event::PairFinished { success: true, .. })
    })
    .await;
}

async fn recv<T>(rx: &mut tokio::sync::mpsc::Receiver<T>) -> T {
    tokio::time::timeout(WAIT, rx.recv())
        .await
        .expect("timed out")
        .expect("channel closed")
}

/// Injected events on the controlled side, flattened.
async fn injected(
    side: &mut OsSide<InjectCmd, noosync_input::backend::InjectEvent>,
    n: usize,
) -> Vec<InputEvent> {
    let mut out = Vec::new();
    while out.len() < n {
        let InjectCmd::Events(evs) = recv(&mut side.0).await;
        out.extend(evs);
    }
    out
}

fn laptop() -> Desktop {
    Desktop::new(vec![Rect::new(0, 0, 1920, 1080)])
}
fn big_screen() -> Desktop {
    Desktop::new(vec![Rect::new(0, 0, 2560, 1440)])
}

fn key(usage: u32, pressed: bool) -> InputEvent {
    InputEvent::Key { usage, pressed }
}
fn motion(dx: f32, dy: f32) -> CaptureEvent {
    CaptureEvent::Input(InputEvent::Motion {
        dx,
        dy,
        x: 0.0,
        y: 0.0,
    })
}

/// Arm A's capture (take the OS side, check the armed edges).
async fn armed(a: &Node, edge: Edge) -> OsSide<CaptureCmd, CaptureEvent> {
    let mut cap = MockOs::take(&a.os.capture).await;
    match recv(&mut cap.0).await {
        CaptureCmd::Arm { zones, .. } => {
            assert_eq!(zones, vec![noosync_input::layout::Zone::full(edge)])
        }
        other => panic!("{other:?}"),
    }
    cap.1.send(CaptureEvent::Armed).await.unwrap();
    cap
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn input_needs_permission_then_flows_and_returns() {
    let dir = tempfile::tempdir().unwrap();
    let a = start(&dir.path().join("a"), laptop()).await;
    let b = start(&dir.path().join("b"), big_screen()).await;
    pair(&a, &b).await;

    // A puts B to its right. B has not granted INPUT: the link is refused.
    a.kvm_configure(Some(true), Some((&b, Edge::Right))).await;
    let mut cap = armed(&a, Edge::Right).await;
    let k = a
        .wait_kvm("refusal", |k| {
            k.neighbors.first().is_some_and(|n| n.problem.is_some())
        })
        .await;
    let problem = k.neighbors[0].problem.clone().unwrap();
    assert!(problem.contains("INPUT"), "{problem}");
    assert!(!k.neighbors[0].ready);
    // Crossing the edge now gives the pointer straight back.
    cap.1
        .send(CaptureEvent::Activated {
            edge: Edge::Right,
            x: 1919.0,
            y: 540.0,
        })
        .await
        .unwrap();
    assert!(matches!(recv(&mut cap.0).await, CaptureCmd::Release { .. }));
    // Nothing was injected on B.
    assert!(b.os.inject.lock().unwrap().is_none());

    // B grants INPUT; A restarts sharing to retry at once.
    b.grant(&a, &["TRANSFER", "INPUT"]).await;
    a.kvm_configure(Some(true), None).await;
    let mut cap = armed(&a, Edge::Right).await;
    a.wait_kvm("link ready", |k| {
        k.neighbors.first().is_some_and(|n| n.ready)
    })
    .await;
    let mut inj = MockOs::take(&b.os.inject).await;
    b.wait_kvm("controlled_by", |k| k.controlled_by == vec![a.id()])
        .await;

    // Cross at mid-height of A's right edge: enters at mid-height of B's left.
    cap.1
        .send(CaptureEvent::Activated {
            edge: Edge::Right,
            x: 1920.0,
            y: 540.0,
        })
        .await
        .unwrap();
    a.wait_kvm("controlling", |k| k.state == "controlling")
        .await;
    cap.1.send(motion(10.0, 0.0)).await.unwrap();
    let ev = injected(&mut inj, 1).await;
    let InputEvent::Motion { dx, x, y, .. } = ev[0] else {
        panic!("{ev:?}")
    };
    assert_eq!(dx, 10.0);
    assert_eq!(x, 11.0);
    assert!((y - 719.5).abs() < 1.0, "{y}");

    // Keys arrive in order; one is still held when control leaves.
    tokio::time::sleep(Duration::from_millis(120)).await; // so the next batch asks for an ack
    for ev in [key(0x04, true), key(0x04, false), key(0x05, true)] {
        cap.1.send(CaptureEvent::Input(ev)).await.unwrap();
    }
    assert_eq!(
        injected(&mut inj, 3).await,
        vec![key(0x04, true), key(0x04, false), key(0x05, true)]
    );

    // Back to the left edge of B and past it: control returns to A at its
    // right edge, and B releases the held key.
    cap.1.send(motion(-5000.0, 0.0)).await.unwrap();
    injected(&mut inj, 1).await;
    cap.1.send(motion(-3.0, 0.0)).await.unwrap();
    match recv(&mut cap.0).await {
        CaptureCmd::Release { x, y } => {
            assert_eq!(x, 1918.0);
            assert!((y - 539.5).abs() < 2.0, "{y}");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(injected(&mut inj, 1).await, vec![key(0x05, false)]);
    let k = a.wait_kvm("armed again", |k| k.state == "armed").await;
    assert!(k.controlling.is_none());
    let k = a.wait_kvm("an RTT sample", |k| k.rtt_samples > 0).await;
    assert!(k.rtt_p50_ms.unwrap() < 1000.0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn removing_input_permission_ends_control_and_releases_keys() {
    let dir = tempfile::tempdir().unwrap();
    let a = start(&dir.path().join("a"), laptop()).await;
    let b = start(&dir.path().join("b"), laptop()).await;
    pair(&a, &b).await;
    b.grant(&a, &["TRANSFER", "INPUT"]).await;
    a.kvm_configure(Some(true), Some((&b, Edge::Left))).await;
    let mut cap = armed(&a, Edge::Left).await;
    a.wait_kvm("link ready", |k| {
        k.neighbors.first().is_some_and(|n| n.ready)
    })
    .await;
    let mut inj = MockOs::take(&b.os.inject).await;
    cap.1
        .send(CaptureEvent::Activated {
            edge: Edge::Left,
            x: 0.0,
            y: 100.0,
        })
        .await
        .unwrap();
    cap.1
        .send(CaptureEvent::Input(InputEvent::Button {
            code: 0x110,
            pressed: true,
        }))
        .await
        .unwrap();
    cap.1
        .send(CaptureEvent::Input(key(0xE1, true)))
        .await
        .unwrap();
    assert_eq!(injected(&mut inj, 2).await.len(), 2);

    // The user of B switches INPUT off for A.
    b.grant(&a, &["TRANSFER"]).await;
    let released = injected(&mut inj, 2).await;
    assert_eq!(
        released,
        vec![
            InputEvent::Button {
                code: 0x110,
                pressed: false
            },
            key(0xE1, false)
        ]
    );
    b.wait_kvm("no controller", |k| k.controlled_by.is_empty())
        .await;
    // A notices the link went away and gives the pointer back locally.
    assert!(matches!(recv(&mut cap.0).await, CaptureCmd::Release { .. }));
    a.wait_kvm("not controlling", |k| k.controlling.is_none())
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn clipboard_syncs_both_ways_without_echo() {
    let dir = tempfile::tempdir().unwrap();
    let a = start(&dir.path().join("a"), laptop()).await;
    let b = start(&dir.path().join("b"), laptop()).await;
    pair(&a, &b).await;
    b.grant(&a, &["TRANSFER", "INPUT", "CLIPBOARD"]).await;
    a.grant(&b, &["TRANSFER", "CLIPBOARD"]).await;
    a.kvm_configure(Some(true), Some((&b, Edge::Right))).await;
    let _cap = armed(&a, Edge::Right).await;
    a.wait_kvm("link ready", |k| {
        k.neighbors.first().is_some_and(|n| n.ready)
    })
    .await;
    let mut ca = MockOs::take(&a.os.clipboard).await;
    let mut cb = MockOs::take(&b.os.clipboard).await;

    ca.1.send(ClipboardEvent::Changed("hello".into()))
        .await
        .unwrap();
    assert_eq!(recv(&mut cb.0).await, ClipboardCmd::SetText("hello".into()));
    // B's OS reports the change we just made: it must not bounce back.
    cb.1.send(ClipboardEvent::Changed("hello".into()))
        .await
        .unwrap();
    cb.1.send(ClipboardEvent::Changed("world".into()))
        .await
        .unwrap();
    assert_eq!(recv(&mut ca.0).await, ClipboardCmd::SetText("world".into()));
    assert!(
        tokio::time::timeout(Duration::from_millis(300), ca.0.recv())
            .await
            .is_err(),
        "unexpected extra clipboard update"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn copied_images_and_files_reach_the_other_clipboard() {
    let dir = tempfile::tempdir().unwrap();
    let a = start(&dir.path().join("a"), laptop()).await;
    let b = start(&dir.path().join("b"), laptop()).await;
    pair(&a, &b).await;
    b.grant(&a, &["TRANSFER", "INPUT", "CLIPBOARD"]).await;
    a.grant(&b, &["TRANSFER", "CLIPBOARD"]).await;
    a.kvm_configure(Some(true), Some((&b, Edge::Right))).await;
    let _cap = armed(&a, Edge::Right).await;
    a.wait_kvm("link ready", |k| {
        k.neighbors.first().is_some_and(|n| n.ready)
    })
    .await;
    let mut ca = MockOs::take(&a.os.clipboard).await;
    let mut cb = MockOs::take(&b.os.clipboard).await;

    // An image: the PNG bytes arrive unchanged.
    let png = [&b"\x89PNG\r\n\x1a\n"[..], &[7u8; 100]].concat();
    ca.1.send(ClipboardEvent::ChangedImage {
        png: png.clone(),
        text: None,
    })
    .await
    .unwrap();
    assert_eq!(
        recv(&mut cb.0).await,
        ClipboardCmd::SetImage {
            png: png.clone(),
            text: None
        }
    );
    cb.1.send(ClipboardEvent::ChangedImage {
        png: png.clone(),
        text: None,
    })
    .await
    .unwrap();
    // Cells copied from a spreadsheet: picture and text travel together.
    let cells = "A1\tB1\n1\t2".to_string();
    ca.1.send(ClipboardEvent::ChangedImage {
        png: png.clone(),
        text: Some(cells.clone()),
    })
    .await
    .unwrap();
    assert_eq!(
        recv(&mut cb.0).await,
        ClipboardCmd::SetImage {
            png: png.clone(),
            text: Some(cells.clone())
        }
    );
    cb.1.send(ClipboardEvent::ChangedImage {
        png,
        text: Some(cells),
    })
    .await
    .unwrap();

    // Files: copied on A, delivered to B's cache, then put on B's
    // clipboard; no transfer prompt even though auto-accept is off.
    let src = dir.path().join("copied");
    std::fs::create_dir_all(src.join("folder")).unwrap();
    std::fs::write(src.join("report.txt"), b"hello files").unwrap();
    std::fs::write(src.join("folder/inner.bin"), vec![3u8; 70_000]).unwrap();
    ca.1.send(ClipboardEvent::ChangedFiles(vec![
        src.join("report.txt"),
        src.join("folder"),
    ]))
    .await
    .unwrap();
    let got = tokio::time::timeout(Duration::from_secs(20), cb.0.recv())
        .await
        .expect("files placed on B's clipboard")
        .unwrap();
    let ClipboardCmd::SetFiles(files) = got else {
        panic!("expected files, got {got:?}")
    };
    assert_eq!(files.len(), 2);
    let report = files.iter().find(|p| p.ends_with("report.txt")).unwrap();
    assert_eq!(std::fs::read(report).unwrap(), b"hello files");
    let folder = files.iter().find(|p| p.ends_with("folder")).unwrap();
    assert_eq!(
        std::fs::read(folder.join("inner.bin")).unwrap().len(),
        70_000
    );
    assert!(
        report.starts_with(dir.path().join("b")),
        "kept in B's own data"
    );
    // B reports its new clipboard (the delivered copies): no echo to A.
    cb.1.send(ClipboardEvent::ChangedFiles(files))
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(500), ca.0.recv())
            .await
            .is_err(),
        "copied files bounced back"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn clipboard_is_not_sent_without_permission() {
    let dir = tempfile::tempdir().unwrap();
    let a = start(&dir.path().join("a"), laptop()).await;
    let b = start(&dir.path().join("b"), laptop()).await;
    pair(&a, &b).await;
    // INPUT only: no CLIPBOARD on either side.
    b.grant(&a, &["TRANSFER", "INPUT"]).await;
    a.kvm_configure(Some(true), Some((&b, Edge::Right))).await;
    let _cap = armed(&a, Edge::Right).await;
    a.wait_kvm("link ready", |k| {
        k.neighbors.first().is_some_and(|n| n.ready)
    })
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    // Neither side even started its clipboard facility.
    assert!(a.os.clipboard.lock().unwrap().is_none());
    assert!(b.os.clipboard.lock().unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_devices_can_drive_one_from_both_sides() {
    let dir = tempfile::tempdir().unwrap();
    let a = start(&dir.path().join("a"), laptop()).await;
    let c = start(&dir.path().join("c"), laptop()).await;
    let b = start(&dir.path().join("b"), big_screen()).await;
    pair(&a, &b).await;
    pair(&c, &b).await;
    b.grant(&a, &["TRANSFER", "INPUT", "CLIPBOARD"]).await;
    b.grant(&c, &["TRANSFER", "INPUT", "CLIPBOARD"]).await;
    a.grant(&b, &["TRANSFER", "CLIPBOARD"]).await;

    // A has B on its right, C has B on its left: B sits between them.
    a.kvm_configure(Some(true), Some((&b, Edge::Right))).await;
    c.kvm_configure(Some(true), Some((&b, Edge::Left))).await;
    let cap_a = armed(&a, Edge::Right).await;
    let cap_c = armed(&c, Edge::Left).await;
    for n in [&a, &c] {
        n.wait_kvm("link ready", |k| {
            k.neighbors.first().is_some_and(|n| n.ready)
        })
        .await;
    }
    // Both links are accepted at once (no "busy").
    let k = b
        .wait_kvm("both controllers", |k| k.controlled_by.len() == 2)
        .await;
    assert!(k.controlled_by.contains(&a.id()) && k.controlled_by.contains(&c.id()));
    // B allows both the clipboard, and a link to each is up.
    let k = b
        .wait_kvm("clipboard peers", |k| k.clipboard_peers.len() == 2)
        .await;
    assert!(k.clipboard_peers.contains(&a.id()), "{k:?}");

    let mut inj = MockOs::take(&b.os.inject).await;
    // A drives B, then C does, through the same injector.
    cap_a
        .1
        .send(CaptureEvent::Activated {
            edge: Edge::Right,
            x: 1920.0,
            y: 540.0,
        })
        .await
        .unwrap();
    a.wait_kvm("A controlling", |k| k.state == "controlling")
        .await;
    cap_a
        .1
        .send(CaptureEvent::Input(key(0x04, true)))
        .await
        .unwrap();
    assert_eq!(injected(&mut inj, 1).await, vec![key(0x04, true)]);

    cap_c
        .1
        .send(CaptureEvent::Activated {
            edge: Edge::Left,
            x: 0.0,
            y: 540.0,
        })
        .await
        .unwrap();
    c.wait_kvm("C controlling", |k| k.state == "controlling")
        .await;
    cap_c
        .1
        .send(CaptureEvent::Input(key(0x05, true)))
        .await
        .unwrap();
    assert_eq!(injected(&mut inj, 1).await, vec![key(0x05, true)]);

    // C stops sharing (its link closes): only C's key is released, A's
    // session is untouched.
    c.kvm_configure(Some(false), None).await;
    assert_eq!(injected(&mut inj, 1).await, vec![key(0x05, false)]);
    let k = b
        .wait_kvm("C gone", |k| k.controlled_by == vec![a.id()])
        .await;
    assert_eq!(k.controlled_by, vec![a.id()]);
    drop(cap_c);
}
