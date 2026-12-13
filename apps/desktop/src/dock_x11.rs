//! The dock on Linux, as a small X11 window (through XWayland on a Wayland
//! desktop). The toolkit's own Wayland window cannot receive drag and drop
//! at all, and its X11 one only takes local files; this window speaks XDND
//! itself, so links and browser tabs (dragged by their address-bar icon)
//! can be dropped too, and it can stay above other windows.
//!
//! Dropped files are only sent on, never opened or run.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    AtomEnum, ChangeGCAux, ClientMessageEvent, ConfigureWindowAux, ConnectionExt as _, CreateGCAux,
    CreateWindowAux, EventMask, PropMode, Rectangle, Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use crate::dock::{DockAction, DropData, actions_for};

const W: u16 = 280;
const HEADER: i16 = 34;
const TILE_H: i16 = 64;
const GAP: i16 = 6;

const BG: u32 = 0x1B1D22;
const TILE: u32 = 0x2A2E36;
const HOT: u32 = 0x2E7AC0;
const TEXT: u32 = 0xFFFFFF;
const WEAK: u32 = 0xA0A6B0;
const ONLINE: u32 = 0x3CC36E;
const OFFLINE: u32 = 0x777777;

#[derive(Clone, PartialEq)]
pub struct Tile {
    pub device_id: String,
    pub name: String,
    pub connected: bool,
}

pub struct X11Dock {
    tiles: mpsc::Sender<Vec<Tile>>,
    actions: mpsc::Receiver<DockAction>,
    alive: Arc<AtomicBool>,
    last: Vec<Tile>,
}

impl X11Dock {
    /// Open the window; `None` when there is no X server (then the caller
    /// uses its own window).
    pub fn open(tiles: Vec<Tile>) -> Option<Self> {
        std::env::var_os("DISPLAY")?;
        let (conn, screen) = match RustConnection::connect(None) {
            Ok(c) => c,
            Err(e) => {
                tracing::info!("dock: no X11 display ({e})");
                return None;
            }
        };
        let (ttx, trx) = mpsc::channel();
        let (atx, arx) = mpsc::channel();
        let alive = Arc::new(AtomicBool::new(true));
        let a = alive.clone();
        let first = tiles.clone();
        std::thread::Builder::new()
            .name("noosync-dock-x11".into())
            .spawn(move || {
                if let Err(e) = run(&conn, screen, first, &trx, &atx, &a) {
                    tracing::warn!("dock window: {e}");
                }
                a.store(false, Ordering::Relaxed);
            })
            .ok()?;
        Some(Self {
            tiles: ttx,
            actions: arx,
            alive,
            last: tiles,
        })
    }

    pub fn is_open(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }

    pub fn set_tiles(&mut self, tiles: Vec<Tile>) {
        if tiles != self.last {
            self.last = tiles.clone();
            let _ = self.tiles.send(tiles);
        }
    }

    pub fn take_actions(&self) -> Vec<DockAction> {
        self.actions.try_iter().collect()
    }

    pub fn close(&self) {
        self.alive.store(false, Ordering::Relaxed);
    }
}

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        XdndAware, XdndEnter, XdndPosition, XdndStatus, XdndLeave, XdndDrop, XdndFinished,
        XdndSelection, XdndActionCopy, XdndTypeList,
        WM_PROTOCOLS, WM_DELETE_WINDOW, _NET_WM_STATE, _NET_WM_STATE_ABOVE, _NET_WM_NAME,
        UTF8_STRING, NOOSYNC_DROP,
        URI_LIST: b"text/uri-list",
        MOZ_URL: b"text/x-moz-url",
        TEXT_UTF8: b"text/plain;charset=utf-8",
        TEXT_PLAIN: b"text/plain",
    }
}

fn height(n: usize) -> u16 {
    (HEADER + (TILE_H + GAP) * n.max(1) as i16 + GAP) as u16
}

struct Drag {
    kind: Option<u32>,
    hot: Option<usize>,
}

fn run(
    conn: &RustConnection,
    screen_num: usize,
    mut tiles: Vec<Tile>,
    tiles_rx: &mpsc::Receiver<Vec<Tile>>,
    actions: &mpsc::Sender<DockAction>,
    alive: &AtomicBool,
) -> Result<(), Box<dyn std::error::Error>> {
    let screen = &conn.setup().roots[screen_num];
    let root = screen.root;
    let atoms = Atoms::new(conn)?.reply()?;
    let win = conn.generate_id()?;
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        win,
        root,
        40,
        40,
        W,
        height(tiles.len()),
        0,
        WindowClass::INPUT_OUTPUT,
        screen.root_visual,
        &CreateWindowAux::new().background_pixel(BG).event_mask(
            EventMask::EXPOSURE | EventMask::BUTTON_PRESS | EventMask::STRUCTURE_NOTIFY,
        ),
    )?;
    let title = "Noosync dock";
    conn.change_property8(
        PropMode::REPLACE,
        win,
        AtomEnum::WM_NAME,
        AtomEnum::STRING,
        title.as_bytes(),
    )?;
    conn.change_property8(
        PropMode::REPLACE,
        win,
        atoms._NET_WM_NAME,
        atoms.UTF8_STRING,
        title.as_bytes(),
    )?;
    conn.change_property8(
        PropMode::REPLACE,
        win,
        AtomEnum::WM_CLASS,
        AtomEnum::STRING,
        b"noosync-dock\0Noosync\0",
    )?;
    conn.change_property32(
        PropMode::REPLACE,
        win,
        atoms.WM_PROTOCOLS,
        AtomEnum::ATOM,
        &[atoms.WM_DELETE_WINDOW],
    )?;
    // XDND version 5.
    conn.change_property32(
        PropMode::REPLACE,
        win,
        atoms.XdndAware,
        AtomEnum::ATOM,
        &[5],
    )?;
    // Ask to stay above other windows.
    conn.change_property32(
        PropMode::REPLACE,
        win,
        atoms._NET_WM_STATE,
        AtomEnum::ATOM,
        &[atoms._NET_WM_STATE_ABOVE],
    )?;

    // Font: a readable fixed font, else the server's default.
    let font = conn.generate_id()?;
    let font_ok = [
        &b"-misc-fixed-bold-r-normal--18-*-*-*-*-*-iso10646-1"[..],
        b"-misc-fixed-medium-r-normal--15-*-*-*-*-*-iso10646-1",
        b"9x15",
        b"fixed",
    ]
    .iter()
    .any(|name| conn.open_font(font, name).is_ok_and(|c| c.check().is_ok()));
    let gc = conn.generate_id()?;
    let mut aux = CreateGCAux::new().foreground(TEXT).background(BG);
    if font_ok {
        aux = aux.font(font);
    }
    conn.create_gc(gc, win, &aux)?;
    conn.map_window(win)?;
    conn.flush()?;

    let mut drag: Option<Drag> = None;
    let mut pending: Option<(Window, usize, u32)> = None;
    while alive.load(Ordering::Relaxed) {
        let mut redraw = false;
        while let Ok(t) = tiles_rx.try_recv() {
            tiles = t;
            conn.configure_window(
                win,
                &ConfigureWindowAux::new().height(u32::from(height(tiles.len()))),
            )?;
            redraw = true;
        }
        while let Some(ev) = conn.poll_for_event()? {
            match ev {
                Event::Expose(e) if e.count == 0 => redraw = true,
                Event::DestroyNotify(_) => return Ok(()),
                Event::ButtonPress(e) => {
                    if let Some(i) = tile_at(e.event_x, e.event_y, tiles.len())
                        && let Some(t) = tiles.get(i)
                    {
                        let _ = actions.send(DockAction::CopiedLink {
                            device_id: t.device_id.clone(),
                        });
                    }
                }
                Event::ClientMessage(e) => {
                    let d = e.data.as_data32();
                    if e.type_ == atoms.WM_PROTOCOLS && d[0] == atoms.WM_DELETE_WINDOW {
                        return Ok(());
                    } else if e.type_ == atoms.XdndEnter {
                        let source = d[0];
                        let types: Vec<u32> = if d[1] & 1 != 0 {
                            conn.get_property(
                                false,
                                source,
                                atoms.XdndTypeList,
                                AtomEnum::ATOM,
                                0,
                                1024,
                            )?
                            .reply()
                            .ok()
                            .and_then(|r| r.value32().map(Iterator::collect))
                            .unwrap_or_default()
                        } else {
                            d[2..5].iter().copied().filter(|&a| a != 0).collect()
                        };
                        let kind = [
                            atoms.URI_LIST,
                            atoms.MOZ_URL,
                            atoms.UTF8_STRING,
                            atoms.TEXT_UTF8,
                            atoms.TEXT_PLAIN,
                        ]
                        .into_iter()
                        .find(|k| types.contains(k));
                        drag = Some(Drag { kind, hot: None });
                    } else if e.type_ == atoms.XdndPosition {
                        let source = d[0];
                        let (rx, ry) = ((d[2] >> 16) as i16, (d[2] & 0xFFFF) as i16);
                        let local = conn.translate_coordinates(root, win, rx, ry)?.reply()?;
                        let hot = tile_at(local.dst_x, local.dst_y, tiles.len());
                        let d = drag.get_or_insert(Drag {
                            kind: None,
                            hot: None,
                        });
                        let accept = d.kind.is_some() && hot.is_some();
                        if d.hot != hot {
                            d.hot = hot;
                            redraw = true;
                        }
                        let status = ClientMessageEvent::new(
                            32,
                            source,
                            atoms.XdndStatus,
                            [
                                win,
                                u32::from(accept) | 2,
                                0,
                                0,
                                if accept { atoms.XdndActionCopy } else { 0 },
                            ],
                        );
                        conn.send_event(false, source, EventMask::NO_EVENT, status)?;
                    } else if e.type_ == atoms.XdndLeave {
                        drag = None;
                        redraw = true;
                    } else if e.type_ == atoms.XdndDrop {
                        let source = d[0];
                        let time = d[2];
                        match drag.take() {
                            Some(Drag {
                                kind: Some(kind),
                                hot: Some(i),
                                ..
                            }) => {
                                conn.convert_selection(
                                    win,
                                    atoms.XdndSelection,
                                    kind,
                                    atoms.NOOSYNC_DROP,
                                    time,
                                )?;
                                pending = Some((source, i, kind));
                            }
                            _ => finish(conn, &atoms, win, source, false)?,
                        }
                        redraw = true;
                    }
                }
                Event::SelectionNotify(e) => {
                    if let Some((source, i, kind)) = pending.take() {
                        let mut ok = false;
                        if e.property != x11rb::NONE {
                            let r = conn
                                .get_property(
                                    true,
                                    win,
                                    atoms.NOOSYNC_DROP,
                                    AtomEnum::ANY,
                                    0,
                                    1 << 20,
                                )?
                                .reply()?;
                            let k = if kind == atoms.URI_LIST {
                                Kind::UriList
                            } else if kind == atoms.MOZ_URL {
                                Kind::MozUrl
                            } else {
                                Kind::Text
                            };
                            let data = parse(k, &r.value);
                            if let Some(t) = tiles.get(i)
                                && !is_empty(&data)
                            {
                                for a in actions_for(&t.device_id, data) {
                                    let _ = actions.send(a);
                                }
                                ok = true;
                            }
                        }
                        finish(conn, &atoms, win, source, ok)?;
                    }
                }
                _ => {}
            }
        }
        if redraw {
            draw(conn, win, gc, &tiles, drag.as_ref().and_then(|d| d.hot))?;
        }
        conn.flush()?;
        std::thread::sleep(Duration::from_millis(15));
    }
    conn.destroy_window(win)?;
    conn.flush()?;
    Ok(())
}

fn finish(
    conn: &RustConnection,
    atoms: &Atoms,
    win: Window,
    source: Window,
    accepted: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let ev = ClientMessageEvent::new(
        32,
        source,
        atoms.XdndFinished,
        [
            win,
            u32::from(accepted),
            if accepted { atoms.XdndActionCopy } else { 0 },
            0,
            0,
        ],
    );
    conn.send_event(false, source, EventMask::NO_EVENT, ev)?;
    Ok(())
}

fn tile_at(x: i16, y: i16, n: usize) -> Option<usize> {
    if x < 0 || x >= W as i16 || y < HEADER {
        return None;
    }
    let i = ((y - HEADER) / (TILE_H + GAP)) as usize;
    let within = (y - HEADER) % (TILE_H + GAP) < TILE_H;
    (i < n && within).then_some(i)
}

/// X core fonts draw Latin-1 at best: keep ASCII, replace the rest.
fn ascii(s: &str) -> Vec<u8> {
    s.chars()
        .take(40)
        .map(|c| {
            if c.is_ascii() && !c.is_ascii_control() {
                c as u8
            } else {
                b'?'
            }
        })
        .collect()
}

fn draw(
    conn: &RustConnection,
    win: Window,
    gc: u32,
    tiles: &[Tile],
    hot: Option<usize>,
) -> Result<(), Box<dyn std::error::Error>> {
    conn.clear_area(false, win, 0, 0, 0, 0)?;
    conn.change_gc(gc, &ChangeGCAux::new().foreground(WEAK).background(BG))?;
    let header = if tiles.is_empty() {
        "No paired devices yet."
    } else {
        "Drop files, links or a tab here"
    };
    conn.image_text8(win, gc, 10, 22, &ascii(header))?;
    for (i, t) in tiles.iter().enumerate() {
        let y = HEADER + i as i16 * (TILE_H + GAP);
        let fill = if hot == Some(i) { HOT } else { TILE };
        conn.change_gc(gc, &ChangeGCAux::new().foreground(fill))?;
        conn.poly_fill_rectangle(
            win,
            gc,
            &[Rectangle {
                x: 6,
                y,
                width: W - 12,
                height: TILE_H as u16,
            }],
        )?;
        conn.change_gc(
            gc,
            &ChangeGCAux::new().foreground(if t.connected { ONLINE } else { OFFLINE }),
        )?;
        conn.poly_fill_rectangle(
            win,
            gc,
            &[Rectangle {
                x: 14,
                y: y + 14,
                width: 8,
                height: 8,
            }],
        )?;
        conn.change_gc(gc, &ChangeGCAux::new().foreground(TEXT).background(fill))?;
        conn.image_text8(win, gc, 30, y + 24, &ascii(&t.name))?;
        conn.change_gc(gc, &ChangeGCAux::new().foreground(WEAK).background(fill))?;
        conn.image_text8(win, gc, 14, y + 50, b"click: send the copied link")?;
    }
    Ok(())
}

fn is_empty(d: &DropData) -> bool {
    d.files.is_empty() && d.url.is_none() && d.text.is_none()
}

fn is_web_address(s: &str) -> bool {
    let l = s.trim().to_ascii_lowercase();
    (l.starts_with("https://") || l.starts_with("http://")) && !l.contains(char::is_whitespace)
}

fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let Some(h) = b.get(i + 1..i + 3)
            && let Some(v) = std::str::from_utf8(h)
                .ok()
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

#[derive(Clone, Copy)]
enum Kind {
    UriList,
    MozUrl,
    Text,
}

/// What a drop carried, from its bytes in the negotiated type.
fn parse(kind: Kind, bytes: &[u8]) -> DropData {
    use std::os::unix::ffi::OsStringExt;
    let mut d = DropData::default();
    if matches!(kind, Kind::UriList) {
        for line in String::from_utf8_lossy(bytes).lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(rest) = line.strip_prefix("file://") {
                let path = rest.strip_prefix("localhost").unwrap_or(rest);
                let raw = percent_decode(path);
                if path.starts_with('/') && !raw.contains(&0) {
                    let p = std::path::PathBuf::from(std::ffi::OsString::from_vec(raw));
                    if !p
                        .components()
                        .any(|c| matches!(c, std::path::Component::ParentDir))
                    {
                        d.files.push(p);
                    }
                }
            } else if d.url.is_none() && is_web_address(line) {
                d.url = Some(line.to_string());
            }
        }
    } else if matches!(kind, Kind::MozUrl) {
        // UTF-16: "address\ntitle".
        let w: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        let s = String::from_utf16_lossy(&w);
        if let Some(u) = s.lines().next().filter(|u| is_web_address(u)) {
            d.url = Some(u.trim().to_string());
        }
    } else {
        let s = String::from_utf8_lossy(bytes)
            .trim_end_matches('\0')
            .to_string();
        if is_web_address(&s) {
            d.url = Some(s.trim().to_string());
        } else if !s.is_empty() {
            d.text = Some(s);
        }
    }
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_are_understood() {
        let d = parse(
            Kind::UriList,
            b"file:///home/a/My%20File.txt\r\nfile:///tmp/../etc/x\r\n",
        );
        assert_eq!(
            d.files,
            vec![std::path::PathBuf::from("/home/a/My File.txt")]
        );
        let d = parse(Kind::UriList, b"https://example.com/page?q=1\r\n");
        assert_eq!(d.url.as_deref(), Some("https://example.com/page?q=1"));
        let moz: Vec<u8> = "https://example.com/\nExample"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(
            parse(Kind::MozUrl, &moz).url.as_deref(),
            Some("https://example.com/")
        );
        let d = parse(Kind::Text, "xin chào".as_bytes());
        assert_eq!(d.text.as_deref(), Some("xin chào"));
        assert_eq!(
            parse(Kind::Text, b"http://a.b/c").url.as_deref(),
            Some("http://a.b/c")
        );
    }

    #[test]
    fn tiles_are_hit_where_drawn() {
        assert_eq!(tile_at(50, HEADER + 5, 2), Some(0));
        assert_eq!(tile_at(50, HEADER + TILE_H + 2, 2), None); // the gap
        assert_eq!(tile_at(50, HEADER + TILE_H + GAP + 5, 2), Some(1));
        assert_eq!(tile_at(50, HEADER + 2 * (TILE_H + GAP) + 5, 2), None);
        assert_eq!(tile_at(50, 3, 2), None);
    }
}
