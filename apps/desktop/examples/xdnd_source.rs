//! Developer tool (Linux, X11/XWayland): act as an XDND drag source and
//! drop `text/uri-list` data onto a window, to test the dock without a
//! mouse. Usage: `xdnd_source <window id (hex or decimal)> <uri> [x y]`
//! (x, y: point inside the target window; default: its first tile).

#[cfg(target_os = "linux")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::time::{Duration, Instant};
    use x11rb::connection::Connection;
    use x11rb::protocol::Event;
    use x11rb::protocol::xproto::{
        AtomEnum, ClientMessageEvent, ConnectionExt as _, CreateWindowAux, EventMask, PropMode,
        SelectionNotifyEvent, WindowClass,
    };
    use x11rb::wrapper::ConnectionExt as _;

    let args: Vec<String> = std::env::args().collect();
    let (Some(target), Some(uri)) = (args.get(1), args.get(2)) else {
        eprintln!("usage: xdnd_source <window id> <uri> [x y]");
        std::process::exit(2);
    };
    let target = match target.strip_prefix("0x") {
        Some(h) => u32::from_str_radix(h, 16)?,
        None => target.parse()?,
    };
    let (lx, ly): (i16, i16) = match (args.get(3), args.get(4)) {
        (Some(x), Some(y)) => (x.parse()?, y.parse()?),
        _ => (60, 50),
    };
    let (conn, screen) = x11rb::connect(None)?;
    let root = conn.setup().roots[screen].root;
    let atom = |n: &str| -> Result<u32, Box<dyn std::error::Error>> {
        Ok(conn.intern_atom(false, n.as_bytes())?.reply()?.atom)
    };
    let (enter, position, status, drop, finished, selection, copy, uri_list) = (
        atom("XdndEnter")?,
        atom("XdndPosition")?,
        atom("XdndStatus")?,
        atom("XdndDrop")?,
        atom("XdndFinished")?,
        atom("XdndSelection")?,
        atom("XdndActionCopy")?,
        atom("text/uri-list")?,
    );
    let src = conn.generate_id()?;
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        src,
        root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new(),
    )?;
    conn.set_selection_owner(src, selection, x11rb::CURRENT_TIME)?;
    let p = conn.translate_coordinates(target, root, lx, ly)?.reply()?;
    let send = |t: u32, d: [u32; 5]| -> Result<(), Box<dyn std::error::Error>> {
        conn.send_event(
            false,
            target,
            EventMask::NO_EVENT,
            ClientMessageEvent::new(32, target, t, d),
        )?;
        conn.flush()?;
        Ok(())
    };
    send(enter, [src, 5 << 24, uri_list, 0, 0])?;
    let xy = ((p.dst_x as u32) << 16) | (p.dst_y as u32 & 0xFFFF);
    send(position, [src, 0, xy, 0, copy])?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut accepted = false;
    let mut dropped = false;
    while Instant::now() < deadline {
        while let Some(ev) = conn.poll_for_event()? {
            match ev {
                Event::ClientMessage(e) if e.type_ == status => {
                    let d = e.data.as_data32();
                    accepted = d[1] & 1 != 0;
                    println!("status: accepted={accepted}");
                    if accepted && !dropped {
                        dropped = true;
                        send(drop, [src, 0, 0, 0, 0])?;
                    }
                }
                Event::SelectionRequest(r) => {
                    let data = format!("{uri}\r\n");
                    conn.change_property8(
                        PropMode::REPLACE,
                        r.requestor,
                        r.property,
                        r.target,
                        data.as_bytes(),
                    )?;
                    let n = SelectionNotifyEvent {
                        response_type: x11rb::protocol::xproto::SELECTION_NOTIFY_EVENT,
                        sequence: 0,
                        time: r.time,
                        requestor: r.requestor,
                        selection: r.selection,
                        target: r.target,
                        property: r.property,
                    };
                    conn.send_event(false, r.requestor, EventMask::NO_EVENT, n)?;
                    conn.flush()?;
                    println!(
                        "sent {} bytes as {}",
                        data.len(),
                        if r.target == uri_list {
                            "text/uri-list"
                        } else {
                            "?"
                        }
                    );
                }
                Event::ClientMessage(e) if e.type_ == finished => {
                    let d = e.data.as_data32();
                    println!("finished: accepted={}", d[1] & 1 != 0);
                    let _ = AtomEnum::ATOM;
                    return Ok(());
                }
                _ => {}
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    eprintln!("timed out (accepted={accepted}, dropped={dropped})");
    std::process::exit(1);
}

#[cfg(not(target_os = "linux"))]
fn main() {}
