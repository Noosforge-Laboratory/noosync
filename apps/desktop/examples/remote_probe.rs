//! Developer probe: open a remote session to a device through the local
//! agent, print whether control was granted (and the host's note), then end
//! the session. `cargo run --example remote_probe -- <device-id> [view]`

use noosync_core::Paths;
use noosync_ipc::{AttachRequest, Client};
use noosync_protocol::pb::{self, envelope::Body};
use noosync_protocol::{read_envelope, write_envelope};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let device_id = args
        .next()
        .ok_or("usage: remote_probe <device-id> [view]")?;
    let control = args.next().as_deref() != Some("view");
    let paths = Paths::resolve()?;
    let io = Client::attach(
        &paths,
        AttachRequest::RemoteView {
            device_id,
            control,
            max_fps: Some(5),
            bitrate_kbps: None,
        },
    )
    .await?;
    let (mut rx, mut tx) = (io.reader, io.writer);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        let env = tokio::time::timeout_at(deadline, read_envelope(&mut rx)).await??;
        match env.body {
            Some(Body::RemoteAccept(a)) => {
                println!("accepted: control={} note={:?}", a.control, a.note);
                break;
            }
            Some(Body::Error(e)) => {
                println!("refused: {}", e.message);
                return Ok(());
            }
            _ => {}
        }
    }
    write_envelope(
        &mut tx,
        &pb::Envelope::new(Body::RemoteEnd(pb::RemoteEnd {
            reason: "probe done".into(),
        })),
    )
    .await?;
    Ok(())
}
