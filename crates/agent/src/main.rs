//! `noosyncd` — the Noosync background agent.

use std::path::PathBuf;

use clap::Parser;
use noosync_agent::{Agent, AgentOptions};
use noosync_core::{AGENT_LOG, Paths};

#[derive(Debug, Parser)]
#[command(name = "noosyncd", version, about = "Noosync background agent")]
struct Args {
    /// Keep all state below this directory (same as NOOSYNC_HOME).
    #[arg(long, env = "NOOSYNC_HOME")]
    home: Option<PathBuf>,
    /// UDP port for QUIC (0 = ephemeral). Overrides config.toml.
    #[arg(long)]
    port: Option<u16>,
    /// Disable mDNS advertisement and browsing.
    #[arg(long)]
    no_discovery: bool,
    /// Device name. Overrides config.toml for this run.
    #[arg(long)]
    name: Option<String>,
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let paths = match args.home {
        Some(h) => Paths::under(h),
        None => Paths::resolve()?,
    };
    // Log to stderr and to a size-rotated file (10 MiB x 6) under the data dir.
    if let Err(e) = noosync_core::logging::init_with_file("info", &paths.log_dir(), AGENT_LOG) {
        tracing::warn!("log file unavailable, logging to stderr only: {e}");
    }
    // A small runtime: the agent is I/O bound and should stay light when idle.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(16)
        .enable_all()
        .thread_name("noosyncd")
        .build()?;
    rt.block_on(async move {
        let mut opts = AgentOptions::new(paths);
        opts.port = args.port;
        opts.device_name = args.name;
        if args.no_discovery {
            opts.discovery = Some(false);
        }
        let agent = Agent::start(opts).await?;
        let ipc = {
            let a = agent.clone();
            tokio::spawn(async move { a.serve_ipc().await })
        };
        tokio::select! {
            r = ipc => {
                match r {
                    Ok(Ok(())) => tracing::info!("shutdown requested by a local client"),
                    Ok(Err(e)) => tracing::error!("local API failed: {e}"),
                    Err(e) => tracing::error!("local API task failed: {e}"),
                }
            }
            _ = tokio::signal::ctrl_c() => tracing::info!("interrupted"),
            () = terminate() => tracing::info!("terminated"),
        }
        agent.shutdown().await;
        anyhow::Ok(())
    })
}

#[cfg(unix)]
async fn terminate() {
    match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
        Ok(mut s) => {
            s.recv().await;
        }
        Err(_) => std::future::pending::<()>().await,
    }
}

#[cfg(not(unix))]
async fn terminate() {
    std::future::pending::<()>().await
}
