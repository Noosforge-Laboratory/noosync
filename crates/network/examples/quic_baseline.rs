//! Network baseline for throughput benchmarks: memory-to-memory QUIC
//! streams with exactly the transport configuration Noosync uses (mutual
//! TLS 1.3, same flow-control windows), but without disk I/O, hashing or
//! the transfer protocol. A Noosync file transfer is compared against this.
//!
//! ```text
//! quic_baseline local  <MiB> [streams]          # both ends in one process (loopback)
//! quic_baseline server <port>                   # receiver
//! quic_baseline client <host:port> <MiB> [streams]
//! ```

use std::net::SocketAddr;
use std::time::Instant;

use noosync_identity::Identity;
use noosync_network::{Endpoint, PeerConnection, TransportOptions};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

const BUF: usize = 256 * 1024;

fn main() -> Result<()> {
    // Same runtime shape as `noosyncd` (2 workers) unless overridden: on
    // loopback the worker count alone changes QUIC throughput noticeably.
    let workers = std::env::var("TOKIO_WORKER_THREADS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2);
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .enable_all()
        .build()?
        .block_on(run())
}

async fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |i: usize| args.get(i).map(String::as_str);
    let num = |i: usize, default: u64| -> Result<u64> {
        Ok(arg(i).map(str::parse).transpose()?.unwrap_or(default))
    };
    match arg(0) {
        Some("server") => {
            let ep = bind(num(1, 47900)? as u16)?;
            println!("listening on {}", ep.local_addr()?);
            loop {
                serve(&ep).await?;
            }
        }
        Some("client") => {
            let addr: SocketAddr = arg(1).ok_or("missing address")?.parse()?;
            client(addr, num(2, 1024)?, num(3, 1)?).await
        }
        Some("local") => {
            let server = bind(0)?;
            let port = server.local_addr()?.port();
            tokio::spawn(async move {
                if let Err(e) = serve(&server).await {
                    eprintln!("server: {e}");
                }
            });
            client(([127, 0, 0, 1], port).into(), num(1, 1024)?, num(2, 1)?).await
        }
        _ => Err("usage: quic_baseline local <MiB> [streams] | server <port> | client <addr> <MiB> [streams]".into()),
    }
}

fn bind(port: u16) -> Result<Endpoint> {
    Ok(Endpoint::bind(
        &Identity::generate()?,
        port,
        &TransportOptions::default(),
    )?)
}

/// Accept one connection and drain every stream it opens, replying with the
/// byte count when the sender finishes the stream.
async fn serve(ep: &Endpoint) -> Result<()> {
    let incoming = ep.accept().await.ok_or("endpoint closed")?;
    let conn: PeerConnection = ep.complete(incoming).await?;
    while let Ok((mut send, mut recv)) = conn.accept_bi().await {
        tokio::spawn(async move {
            let mut buf = vec![0u8; BUF];
            let mut total: u64 = 0;
            loop {
                match recv.read(&mut buf).await {
                    Ok(None) => break,
                    Ok(Some(n)) => total += n as u64,
                    Err(_) => return,
                }
            }
            let _ = send.write_all(&total.to_be_bytes()).await;
            let _ = send.finish();
            let _ = send.stopped().await;
        });
    }
    Ok(())
}

async fn client(addr: SocketAddr, mib: u64, streams: u64) -> Result<()> {
    let ep = bind(0)?;
    let conn = ep.connect(addr, None).await?;
    let streams = streams.max(1);
    let per_stream = mib * 1024 * 1024 / streams;
    let start = Instant::now();
    let mut tasks = Vec::new();
    for _ in 0..streams {
        let (mut send, mut recv) = conn.open_bi().await?;
        tasks.push(tokio::spawn(async move {
            let buf = vec![0u8; BUF];
            let mut left = per_stream;
            while left > 0 {
                let n = left.min(BUF as u64) as usize;
                send.write_all(&buf[..n]).await?;
                left -= n as u64;
            }
            send.finish()?;
            let mut ack = [0u8; 8];
            recv.read_exact(&mut ack).await?;
            Ok::<u64, Box<dyn std::error::Error + Send + Sync>>(u64::from_be_bytes(ack))
        }));
    }
    let mut received = 0;
    for t in tasks {
        received += t.await??;
    }
    let secs = start.elapsed().as_secs_f64();
    let sent = per_stream * streams;
    if received != sent {
        return Err(format!("receiver counted {received} bytes, sent {sent}").into());
    }
    println!(
        "quic baseline: {:.1} MiB in {secs:.2} s over {streams} stream(s) = {:.0} MiB/s",
        sent as f64 / 1048576.0,
        sent as f64 / 1048576.0 / secs
    );
    conn.close(b"done");
    ep.wait_idle().await;
    Ok(())
}
