//! Linux screen capture through the ScreenCast portal (GNOME, KDE and
//! wlroots all implement it) and PipeWire.
//!
//! The first time, the system shows its "share your screen" dialog; the
//! portal then returns a restore token, kept in the agent data directory
//! (mode 0600), so later sessions start without asking again until the user
//! revokes it in the system settings. The session — and the system's
//! "screen is being shared" indicator — lasts only while a viewer watches.
//!
//! Buffers are negotiated as shared memory in BGRx/BGRA/RGBx/RGBA (no DMA-BUF
//! modifiers are offered), so they can be read directly.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use ashpd::desktop::PersistMode;
use ashpd::desktop::screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType};
use pipewire as pw;
use pw::properties::properties;
use pw::spa;
use pw::spa::pod::Pod;

use crate::source::{Producer, SourceStatus};
use crate::{ScreenError, ScreenHandle, ScreenPlatform, ScreenSettings};

pub struct PortalCapture {
    token_file: PathBuf,
}

impl PortalCapture {
    pub fn new(state_dir: &Path) -> Self {
        Self {
            token_file: state_dir.join("screencast.token"),
        }
    }
}

impl ScreenPlatform for PortalCapture {
    fn name(&self) -> &'static str {
        "linux-portal"
    }

    fn start(&self, settings: ScreenSettings) -> Result<ScreenHandle, ScreenError> {
        let (handle, producer) = ScreenHandle::channel();
        let token_file = self.token_file.clone();
        std::thread::Builder::new()
            .name("noosync-screencast".into())
            .spawn(move || run(producer, settings, &token_file))
            .map_err(|e| ScreenError::Capture(e.to_string()))?;
        Ok(handle)
    }
}

fn run(producer: Producer, settings: ScreenSettings, token_file: &Path) {
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => return producer.status(SourceStatus::Failed(e.to_string())),
    };
    let opened = rt.block_on(open_portal(&producer, token_file));
    let (session, fd, node, area) = match opened {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("screen cast: {e}");
            return producer.status(SourceStatus::Failed(e));
        }
    };
    if let Some(a) = area {
        producer.set_area(a);
    }
    let producer = Rc::new(RefCell::new(producer));
    if let Err(e) = stream_frames(fd, node, settings, producer.clone()) {
        tracing::warn!("screen cast stream: {e}");
        producer.borrow().status(SourceStatus::Failed(e));
    }
    let _ =
        rt.block_on(async { tokio::time::timeout(Duration::from_secs(2), session.close()).await });
}

type Opened = (
    ashpd::desktop::Session<Screencast>,
    std::os::fd::OwnedFd,
    u32,
    Option<[i32; 4]>,
);

async fn open_portal(producer: &Producer, token_file: &Path) -> Result<Opened, String> {
    let e = |e: ashpd::Error| e.to_string();
    let sc = Screencast::new().await.map_err(e)?;
    let session = sc.create_session(Default::default()).await.map_err(e)?;
    let cursor = match sc.available_cursor_modes().await {
        Ok(m) if m.contains(CursorMode::EMBEDDED) => CursorMode::EMBEDDED,
        _ => CursorMode::HIDDEN,
    };
    let token = read_token(token_file);
    sc.select_sources(
        &session,
        SelectSourcesOptions::default()
            .set_cursor_mode(cursor)
            .set_sources(SourceType::MONITOR)
            .set_multiple(false)
            .set_persist_mode(PersistMode::ExplicitlyRevoked)
            .set_restore_token(token.as_deref()),
    )
    .await
    .map_err(e)?;
    if token.is_none() {
        producer.status(SourceStatus::PermissionPending);
    }
    let streams = sc
        .start(&session, None, Default::default())
        .await
        .map_err(e)?
        .response()
        .map_err(|e| format!("screen sharing was not allowed ({e})"))?;
    if let Some(t) = streams.restore_token() {
        write_token(token_file, t);
    }
    let Some(stream) = streams.streams().first() else {
        return Err("no screen was selected".into());
    };
    let area = match (stream.position(), stream.size()) {
        (Some((x, y)), Some((w, h))) if w > 0 && h > 0 => Some([x, y, w, h]),
        _ => None,
    };
    let node = stream.pipe_wire_node_id();
    let fd = sc
        .open_pipe_wire_remote(&session, Default::default())
        .await
        .map_err(e)?;
    Ok((session, fd, node, area))
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Layout {
    Bgr,
    Rgb,
}

struct Negotiated {
    width: u32,
    height: u32,
    layout: Layout,
}

fn format_param() -> Result<Vec<u8>, String> {
    use spa::param::format::{FormatProperties, MediaSubtype, MediaType};
    use spa::param::video::VideoFormat;
    let obj = spa::pod::object!(
        spa::utils::SpaTypes::ObjectParamFormat,
        spa::param::ParamType::EnumFormat,
        spa::pod::property!(FormatProperties::MediaType, Id, MediaType::Video),
        spa::pod::property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
        spa::pod::property!(
            FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            VideoFormat::BGRx,
            VideoFormat::BGRx,
            VideoFormat::BGRA,
            VideoFormat::RGBx,
            VideoFormat::RGBA
        ),
        spa::pod::property!(
            FormatProperties::VideoSize,
            Choice,
            Range,
            Rectangle,
            spa::utils::Rectangle {
                width: 1920,
                height: 1080
            },
            spa::utils::Rectangle {
                width: 16,
                height: 16
            },
            spa::utils::Rectangle {
                width: 8192,
                height: 8192
            }
        ),
        spa::pod::property!(
            FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            spa::utils::Fraction { num: 30, denom: 1 },
            spa::utils::Fraction { num: 0, denom: 1 },
            spa::utils::Fraction { num: 240, denom: 1 }
        ),
    );
    spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(obj),
    )
    .map(|(c, _)| c.into_inner())
    .map_err(|e| format!("video format: {e:?}"))
}

fn stream_frames(
    fd: std::os::fd::OwnedFd,
    node: u32,
    settings: ScreenSettings,
    producer: Rc<RefCell<Producer>>,
) -> Result<(), String> {
    pw::init();
    let e = |e: pw::Error| e.to_string();
    let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(e)?;
    let context = pw::context::ContextRc::new(&mainloop, None).map_err(e)?;
    let core = context.connect_fd_rc(fd, None).map_err(e)?;
    let stream = pw::stream::StreamRc::new(
        core.clone(),
        "noosync-screen",
        properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
        },
    )
    .map_err(e)?;

    let min_gap = Duration::from_secs_f32(1.0 / settings.max_fps.clamp(1.0, 240.0));
    let format: Rc<RefCell<Option<Negotiated>>> = Rc::default();
    let last: Rc<RefCell<Option<Instant>>> = Rc::default();
    let fmt_p = format.clone();
    let (prod_proc, prod_state) = (producer.clone(), producer.clone());
    let ml_err = mainloop.clone();
    let _listener = stream
        .add_local_listener_with_user_data(())
        .state_changed(move |_, _, _, new| {
            if let pw::stream::StreamState::Error(msg) = new {
                prod_state
                    .borrow()
                    .status(SourceStatus::Failed(format!("PipeWire: {msg}")));
                ml_err.quit();
            }
        })
        .param_changed(move |_, _, id, param| {
            let Some(param) = param else { return };
            if id != spa::param::ParamType::Format.as_raw() {
                return;
            }
            let mut info = spa::param::video::VideoInfoRaw::new();
            if info.parse(param).is_err() {
                return;
            }
            use spa::param::video::VideoFormat as F;
            let layout = match info.format() {
                F::BGRx | F::BGRA => Layout::Bgr,
                F::RGBx | F::RGBA => Layout::Rgb,
                other => {
                    tracing::warn!(?other, "unexpected screen cast format");
                    return;
                }
            };
            let size = info.size();
            tracing::debug!(
                w = size.width,
                h = size.height,
                ?layout,
                "screen cast format"
            );
            *fmt_p.borrow_mut() = Some(Negotiated {
                width: size.width,
                height: size.height,
                layout,
            });
        })
        .process(move |stream, _| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let now = Instant::now();
            if last.borrow().is_some_and(|t| now - t < min_gap) {
                return;
            }
            let fmt = format.borrow();
            let Some(fmt) = fmt.as_ref() else { return };
            let datas = buffer.datas_mut();
            let Some(d) = datas.first_mut() else { return };
            let (offset, size, stride) = {
                let c = d.chunk();
                (c.offset() as usize, c.size() as usize, c.stride())
            };
            if size == 0 {
                return; // cursor-only or empty update
            }
            let (w, h) = (fmt.width as usize, fmt.height as usize);
            let row = w * 4;
            let stride = usize::try_from(stride)
                .ok()
                .filter(|s| *s >= row)
                .unwrap_or(row);
            let Some(src) = d.data() else { return };
            let Some(src) = src.get(offset..) else { return };
            if src.len() < stride * (h - 1) + row {
                return;
            }
            let mut out = vec![0u8; row * h];
            for y in 0..h {
                out[y * row..(y + 1) * row].copy_from_slice(&src[y * stride..y * stride + row]);
            }
            if fmt.layout == Layout::Rgb {
                for px in out.as_chunks_mut::<4>().0 {
                    px.swap(0, 2);
                }
            }
            // x formats leave alpha undefined; the encoder ignores it.
            *last.borrow_mut() = Some(now);
            let mut p = prod_proc.borrow_mut();
            p.publish(fmt.width, fmt.height, row, out);
        })
        .register()
        .map_err(e)?;

    let values = format_param()?;
    let pod = Pod::from_bytes(&values).ok_or("video format pod")?;
    let mut params = [pod];
    stream
        .connect(
            spa::utils::Direction::Input,
            Some(node),
            pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
            &mut params,
        )
        .map_err(e)?;
    producer.borrow().status(SourceStatus::Running);

    // Stop when the handle is dropped.
    let ml = mainloop.clone();
    let stop_check = producer.clone();
    let timer = mainloop.loop_().add_timer(move |_| {
        if stop_check.borrow().stopped() {
            ml.quit();
        }
    });
    timer
        .update_timer(
            Some(Duration::from_millis(100)),
            Some(Duration::from_millis(100)),
        )
        .into_result()
        .map_err(|e| e.to_string())?;
    mainloop.run();
    let _ = stream.disconnect();
    Ok(())
}

fn read_token(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty() && t.len() < 256)
}

fn write_token(path: &Path, token: &str) {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let r = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .and_then(|mut f| f.write_all(token.as_bytes()));
    if let Err(e) = r {
        tracing::warn!("could not store the screen cast restore token: {e}");
    }
}
