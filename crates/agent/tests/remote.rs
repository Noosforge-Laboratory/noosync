//! Remote desktop end to end: two real agents over loopback QUIC. The host
//! captures a synthetic test pattern and injects into the mock input
//! platform; the viewer attaches like the desktop app does and decodes the
//! real H.264 stream.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use noosync_agent::{Agent, AgentOptions, InputPlatform, ScreenSource};
use noosync_core::{Config, Paths};
use noosync_input::backend::{InjectCmd, InjectEvent};
use noosync_input::mock::{MockOs, MockPlatform};
use noosync_input::{Desktop, InputEvent, Rect};
use noosync_ipc::{AttachRequest, Event, LocalIo, PeerTarget, RemoteInfo, Request, ResponseData};
use noosync_protocol::pb::{self, envelope::Body};
use noosync_protocol::{read_envelope, write_envelope};
use noosync_screen::{TestPattern, VideoDecoder};
use tokio::io::{ReadHalf, WriteHalf};
use tokio::sync::broadcast;

const WAIT: Duration = Duration::from_secs(30);
const W: u32 = 320;
const H: u32 = 240;

struct Node {
    agent: Agent,
    os: Arc<MockOs>,
}

async fn start(home: &Path) -> Node {
    let paths = Paths::under(home.to_path_buf());
    paths.ensure().unwrap();
    let cfg = Config::load_or_create(&paths).unwrap();
    cfg.save(&paths.config_file()).unwrap();
    let (platform, os) = MockPlatform::new(Desktop::new(vec![Rect::new(0, 0, W as i32, H as i32)]));
    let mut opts = AgentOptions::new(paths);
    opts.port = Some(0);
    opts.discovery = Some(false);
    opts.input = Some(InputPlatform(Arc::new(platform)));
    opts.screen = Some(ScreenSource(Arc::new(TestPattern {
        width: W,
        height: H,
    })));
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
    async fn grant(&self, other: &Node, caps: &[&str]) {
        self.req(Request::SetCapabilities {
            device_id: other.id(),
            capabilities: caps.iter().map(|c| (*c).to_string()).collect(),
        })
        .await;
    }
    async fn remote(&self) -> RemoteInfo {
        match self.req(Request::RemoteStatus).await {
            ResponseData::Remote(r) => r,
            other => panic!("{other:?}"),
        }
    }
    async fn wait_remote(&self, what: &str, pred: impl Fn(&RemoteInfo) -> bool) -> RemoteInfo {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let r = self.remote().await;
            if pred(&r) {
                return r;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timeout waiting for {what}: {r:?}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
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

/// The viewer app's end of an attached session.
struct Viewer {
    rx: ReadHalf<tokio::io::DuplexStream>,
    tx: WriteHalf<tokio::io::DuplexStream>,
}

impl Viewer {
    async fn open(a: &Node, b: &Node, control: bool) -> Self {
        let (app, agent_side) = tokio::io::duplex(1 << 20);
        let (r, w) = tokio::io::split(agent_side);
        let io = LocalIo {
            reader: Box::pin(r),
            writer: Box::pin(w),
        };
        let agent = a.agent.clone();
        let request = AttachRequest::RemoteView {
            device_id: b.id(),
            control,
            max_fps: Some(60),
            bitrate_kbps: None,
        };
        tokio::spawn(async move { agent.attach(request, io).await });
        let (rx, tx) = tokio::io::split(app);
        Self { rx, tx }
    }
    async fn next(&mut self) -> Option<Body> {
        tokio::time::timeout(WAIT, read_envelope(&mut self.rx))
            .await
            .expect("viewer timed out")
            .ok()
            .and_then(|e| e.body)
    }
    async fn send(&mut self, body: Body) {
        write_envelope(&mut self.tx, &pb::Envelope::new(body))
            .await
            .unwrap();
    }
}

fn error_code(b: &Option<Body>) -> Option<pb::ErrorCode> {
    match b {
        Some(Body::Error(e)) => pb::ErrorCode::try_from(e.code).ok(),
        _ => None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn viewing_needs_permission_and_consent_then_streams_decodable_video() {
    let dir = tempfile::tempdir().unwrap();
    let a = start(&dir.path().join("a")).await;
    let b = start(&dir.path().join("b")).await;
    pair(&a, &b).await;

    // No SCREEN permission: refused before anything is captured.
    let mut v = Viewer::open(&a, &b, true).await;
    assert_eq!(
        error_code(&v.next().await),
        Some(pb::ErrorCode::Unauthorized)
    );

    // SCREEN granted, but the host's user declines.
    b.grant(&a, &["transfer", "screen"]).await;
    let mut eb = b.agent.subscribe();
    let mut v = Viewer::open(&a, &b, true).await;
    let Event::RemoteRequested(p) =
        next_event(&mut eb, |e| matches!(e, Event::RemoteRequested(_))).await
    else {
        unreachable!()
    };
    // Control was asked for, but REMOTE is not granted: the prompt says view only.
    assert!(!p.control);
    assert_eq!(p.device_id, a.id());
    b.req(Request::RemoteDecision {
        request_id: p.request_id,
        accept: false,
    })
    .await;
    assert_eq!(
        error_code(&v.next().await),
        Some(pb::ErrorCode::RemoteDeclined)
    );

    // Accepted: view only, real video that decodes to the host's size.
    let mut v = Viewer::open(&a, &b, true).await;
    let Event::RemoteRequested(p) =
        next_event(&mut eb, |e| matches!(e, Event::RemoteRequested(_))).await
    else {
        unreachable!()
    };
    b.req(Request::RemoteDecision {
        request_id: p.request_id,
        accept: true,
    })
    .await;
    let Some(Body::RemoteAccept(acc)) = v.next().await else {
        panic!("expected accept")
    };
    assert!(!acc.control);
    assert!(!acc.note.is_empty());
    assert_eq!(acc.codec, "h264");
    assert_eq!(acc.displays.len(), 1);

    let mut dec = VideoDecoder::new().unwrap();
    let mut rgba = Vec::new();
    let (mut pictures, mut first) = (0, true);
    let mut stats = None;
    while pictures < 20 || stats.is_none() {
        match v.next().await {
            Some(Body::VideoFrame(f)) => {
                if first {
                    assert!(f.keyframe, "stream must start with a key frame");
                    first = false;
                }
                assert_eq!((f.width, f.height), (W, H));
                if let Some(size) = dec.decode(&f.data, &mut rgba).unwrap() {
                    assert_eq!(size, (W, H));
                    pictures += 1;
                }
                v.send(Body::RemoteAck(pb::RemoteAck {
                    seq: f.seq,
                    capture_us: f.capture_us,
                }))
                .await;
            }
            Some(Body::RemoteStats(s)) if pictures > 5 => stats = Some(s),
            Some(_) => {}
            None => panic!("stream ended early"),
        }
    }
    let s = stats.unwrap();
    assert!(s.fps > 0.0 && s.kbps > 0.0, "{s:?}");

    let host = b.wait_remote("hosting", |r| r.hosting.len() == 1).await;
    assert_eq!(host.hosting[0].device_id, a.id());
    assert!(!host.hosting[0].control);
    a.wait_remote("viewing", |r| r.viewing.len() == 1).await;

    // One click on the host ends it.
    b.req(Request::RemoteDisconnect { device_id: a.id() }).await;
    loop {
        if v.next().await.is_none() {
            break;
        }
    }
    b.wait_remote("host session gone", |r| r.hosting.is_empty())
        .await;
    a.wait_remote("viewer session gone", |r| r.viewing.is_empty())
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn control_injects_input_and_losing_permission_ends_it_releasing_keys() {
    let dir = tempfile::tempdir().unwrap();
    let a = start(&dir.path().join("a")).await;
    let b = start(&dir.path().join("b")).await;
    pair(&a, &b).await;
    b.grant(&a, &["transfer", "screen", "remote"]).await;
    // Host chose not to be asked every time.
    b.req(Request::RemoteConfigure {
        ask: Some(false),
        max_fps: None,
        bitrate_kbps: None,
    })
    .await;

    let mut v = Viewer::open(&a, &b, true).await;
    let mut inject = MockOs::take(&b.os.inject).await;
    inject
        .1
        .send(InjectEvent::Ready { absolute: true })
        .await
        .unwrap();
    let Some(Body::RemoteAccept(acc)) = v.next().await else {
        panic!("expected accept")
    };
    assert!(acc.control, "{acc:?}");

    let key = |usage, pressed| pb::InputEventMsg {
        kind: Some(pb::input_event_msg::Kind::Key(pb::InputKey {
            usage,
            pressed,
        })),
    };
    let motion = pb::InputEventMsg {
        kind: Some(pb::input_event_msg::Kind::Motion(pb::InputMotion {
            dx: 3.0,
            dy: 4.0,
            x: 100.0,
            y: 50.0,
        })),
    };
    v.send(Body::InputBatch(pb::InputBatch {
        events: vec![motion, key(0x04, true)],
        sent_us: 1,
        want_ack: false,
    }))
    .await;
    let mut got = Vec::new();
    while got.len() < 2 {
        let InjectCmd::Events(evs) = tokio::time::timeout(WAIT, inject.0.recv())
            .await
            .unwrap()
            .unwrap();
        got.extend(evs);
    }
    assert_eq!(
        got,
        vec![
            InputEvent::Motion {
                dx: 3.0,
                dy: 4.0,
                x: 100.0,
                y: 50.0
            },
            InputEvent::Key {
                usage: 0x04,
                pressed: true
            }
        ]
    );
    b.wait_remote("control session", |r| {
        r.hosting.first().is_some_and(|s| s.control)
    })
    .await;

    // The host takes REMOTE away while 'a' is held: session ends, key released.
    b.grant(&a, &["transfer", "screen"]).await;
    let InjectCmd::Events(rel) = tokio::time::timeout(WAIT, inject.0.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        rel,
        vec![InputEvent::Key {
            usage: 0x04,
            pressed: false
        }]
    );
    loop {
        if v.next().await.is_none() {
            break;
        }
    }
    b.wait_remote("host session gone", |r| r.hosting.is_empty())
        .await;
}
