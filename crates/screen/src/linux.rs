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
use std::time::Duration;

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
            // "-all": selection with several monitors (older single-monitor
            // tokens are not reused).
            token_file: state_dir.join("screencast-all.token"),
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

/// One monitor of the screen cast: its PipeWire node and where it sits in
/// the desktop (logical pixels), when the portal says.
#[derive(Clone, Copy, Debug)]
struct Source {
    node: u32,
    rect: Option<[i32; 4]>,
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
    let (session, fd, sources) = match opened {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("screen cast: {e}");
            return producer.status(SourceStatus::Failed(e));
        }
    };
    tracing::info!(monitors = sources.len(), ?sources, "screen cast started");
    let producer = Rc::new(RefCell::new(producer));
    if let Err(e) = stream_frames(fd, &sources, settings, producer.clone()) {
        tracing::warn!("screen cast stream: {e}");
        producer.borrow().status(SourceStatus::Failed(e));
    }
    let _ =
        rt.block_on(async { tokio::time::timeout(Duration::from_secs(2), session.close()).await });
}

type Opened = (
    ashpd::desktop::Session<Screencast>,
    std::os::fd::OwnedFd,
    Vec<Source>,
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
            // Every monitor the user ticks is shown, side by side as on the desk.
            .set_multiple(true)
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
    let sources: Vec<Source> = streams
        .streams()
        .iter()
        .take(8)
        .map(|s| Source {
            node: s.pipe_wire_node_id(),
            rect: match (s.position(), s.size()) {
                (Some((x, y)), Some((w, h))) if w > 0 && h > 0 => Some([x, y, w, h]),
                (None, Some((w, h))) if w > 0 && h > 0 => Some([0, 0, w, h]),
                _ => None,
            },
        })
        .collect();
    if sources.is_empty() {
        return Err("no screen was selected".into());
    }
    let fd = sc
        .open_pipe_wire_remote(&session, Default::default())
        .await
        .map_err(e)?;
    Ok((session, fd, sources))
}

/// Where each monitor goes in the composed picture.
fn plan_canvas(rects: &[[i32; 4]]) -> ([i32; 2], u32, u32) {
    let x0 = rects.iter().map(|r| r[0]).min().unwrap_or(0);
    let y0 = rects.iter().map(|r| r[1]).min().unwrap_or(0);
    let x1 = rects.iter().map(|r| r[0] + r[2]).max().unwrap_or(0);
    let y1 = rects.iter().map(|r| r[1] + r[3]).max().unwrap_or(0);
    let w = u32::try_from(x1 - x0).unwrap_or(0).min(16384);
    let h = u32::try_from(y1 - y0).unwrap_or(0).min(16384);
    ([x0, y0], w, h)
}

/// Copy a `sw`x`sh` frame (row stride `sstride`) into `dst` (row stride
/// `dstride`) at `dx`,`dy` with size `dw`x`dh`, nearest-neighbour scaled.
#[allow(clippy::too_many_arguments)]
fn blit(
    src: &[u8],
    sw: usize,
    sh: usize,
    sstride: usize,
    dst: &mut [u8],
    dstride: usize,
    (dx, dy, dw, dh): (usize, usize, usize, usize),
    swap_rb: bool,
) {
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return;
    }
    let same = sw == dw && sh == dh;
    for y in 0..dh {
        let sy = if same { y } else { y * sh / dh };
        let Some(srow) = src.get(sy * sstride..sy * sstride + sw * 4) else {
            return;
        };
        let off = (dy + y) * dstride + dx * 4;
        let Some(drow) = dst.get_mut(off..off + dw * 4) else {
            return;
        };
        if same {
            drow.copy_from_slice(srow);
        } else {
            for x in 0..dw {
                let sx = x * sw / dw;
                drow[x * 4..x * 4 + 4].copy_from_slice(&srow[sx * 4..sx * 4 + 4]);
            }
        }
        if swap_rb {
            for px in drow.as_chunks_mut::<4>().0 {
                px.swap(0, 2);
            }
        }
    }
}

struct Canvas {
    width: u32,
    height: u32,
    data: Vec<u8>,
    dirty: bool,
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
    sources: &[Source],
    settings: ScreenSettings,
    producer: Rc<RefCell<Producer>>,
) -> Result<(), String> {
    pw::init();
    let e = |e: pw::Error| e.to_string();
    let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(e)?;
    let context = pw::context::ContextRc::new(&mainloop, None).map_err(e)?;
    let core = context.connect_fd_rc(fd, None).map_err(e)?;

    // Several monitors are composed by their desktop positions. A single
    // monitor (or one without a position) is passed through at its own size.
    let multi = sources.len() > 1 && sources.iter().all(|s| s.rect.is_some());
    let sources: Vec<Source> = if multi {
        sources.to_vec()
    } else {
        sources[..1].to_vec()
    };
    let rects: Vec<[i32; 4]> = sources.iter().filter_map(|s| s.rect).collect();
    let (origin, cw, ch) = plan_canvas(&rects);
    if !rects.is_empty() {
        producer.borrow().set_monitors(rects.clone());
    }
    let canvas = Rc::new(RefCell::new(Canvas {
        width: cw,
        height: ch,
        data: vec![0u8; cw as usize * ch as usize * 4],
        dirty: false,
    }));

    let mut keep = Vec::new();
    for src in &sources {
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
        let format: Rc<RefCell<Option<Negotiated>>> = Rc::default();
        let fmt_p = format.clone();
        let prod_state = producer.clone();
        let ml_err = mainloop.clone();
        let canvas_p = canvas.clone();
        let target = src.rect.filter(|_| multi).map(|r| {
            (
                (r[0] - origin[0]) as usize,
                (r[1] - origin[1]) as usize,
                r[2] as usize,
                r[3] as usize,
            )
        });
        let listener = stream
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
                if h == 0 || src.len() < stride * (h - 1) + row {
                    return;
                }
                let mut c = canvas_p.borrow_mut();
                // Single monitor: the canvas follows the stream's own size.
                let target = target.unwrap_or_else(|| {
                    if (c.width, c.height) != (fmt.width, fmt.height) {
                        c.width = fmt.width;
                        c.height = fmt.height;
                        c.data = vec![0u8; row * h];
                    }
                    (0, 0, w, h)
                });
                let cstride = c.width as usize * 4;
                blit(
                    src,
                    w,
                    h,
                    stride,
                    &mut c.data,
                    cstride,
                    target,
                    fmt.layout == Layout::Rgb,
                );
                c.dirty = true;
            })
            .register()
            .map_err(e)?;
        let values = format_param()?;
        let pod = Pod::from_bytes(&values).ok_or("video format pod")?;
        let mut params = [pod];
        stream
            .connect(
                spa::utils::Direction::Input,
                Some(src.node),
                pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
                &mut params,
            )
            .map_err(e)?;
        keep.push((stream, listener));
    }
    producer.borrow().status(SourceStatus::Running);

    // Publish the composed picture at most max_fps times a second, and stop
    // when the handle is dropped.
    let gap = Duration::from_secs_f32(1.0 / settings.max_fps.clamp(1.0, 240.0));
    let ml = mainloop.clone();
    let prod = producer.clone();
    let canvas_t = canvas.clone();
    let timer = mainloop.loop_().add_timer(move |_| {
        if prod.borrow().stopped() {
            ml.quit();
            return;
        }
        let mut c = canvas_t.borrow_mut();
        if c.dirty && c.width > 0 && c.height > 0 {
            c.dirty = false;
            // x formats leave alpha undefined; the encoder ignores it.
            let (w, h, data) = (c.width, c.height, c.data.clone());
            drop(c);
            prod.borrow_mut().publish(w, h, w as usize * 4, data);
        }
    });
    timer
        .update_timer(Some(gap), Some(gap))
        .into_result()
        .map_err(|e| e.to_string())?;
    mainloop.run();
    for (s, _) in &keep {
        let _ = s.disconnect();
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_monitors_side_by_side_make_one_wide_picture() {
        let (o, w, h) = plan_canvas(&[[0, 0, 1920, 1080], [1920, 0, 1920, 1080]]);
        assert_eq!((o, w, h), ([0, 0], 3840, 1080));
        let (o, w, h) = plan_canvas(&[[-1280, 200, 1280, 1024], [0, 0, 2560, 1440]]);
        assert_eq!((o, w, h), ([-1280, 0], 3840, 1440));
    }

    #[test]
    fn blit_places_scales_and_swaps() {
        // 2x1 source (red, blue in RGBx) into a 4x2 canvas at (2,0), 2x2.
        let src = [255, 0, 0, 0, 0, 0, 255, 0];
        let mut dst = vec![0u8; 4 * 2 * 4];
        blit(&src, 2, 1, 8, &mut dst, 16, (2, 0, 2, 2), true);
        // Row 0, x=2 is red as BGRx: [0,0,255,0].
        assert_eq!(&dst[8..12], &[0, 0, 255, 0]);
        assert_eq!(&dst[12..16], &[255, 0, 0, 0]);
        // Row 1 repeats row 0 (scaled 1 -> 2 rows); x=0..2 untouched.
        assert_eq!(&dst[16 + 8..16 + 12], &[0, 0, 255, 0]);
        assert_eq!(&dst[16..24], &[0u8; 8]);
    }
}
