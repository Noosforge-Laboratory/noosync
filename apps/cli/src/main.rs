//! `noosync` — command-line client for the Noosync agent.

mod diag;
mod view;

use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use clap::{Parser, Subcommand};
use noosync_core::Paths;
use noosync_core::util::{format_bytes, format_utc};
use noosync_ipc::{
    Client, DeviceEntry, Event, PairPrompt, PeerTarget, Request, ResponseData, SettingsUpdate,
    TransferInfo,
};

#[derive(Debug, Parser)]
#[command(
    name = "noosync",
    version,
    about = "Noosync — One Workspace. Every Device."
)]
struct Cli {
    /// Agent state directory (same as NOOSYNC_HOME).
    #[arg(long, global = true, env = "NOOSYNC_HOME")]
    home: Option<PathBuf>,
    /// Print machine-readable JSON.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Show agent and device status.
    Status,
    /// List discovered and trusted devices.
    Devices,
    /// Pair with a device (ID, unique ID prefix, name, or host:port).
    Pair {
        target: String,
        /// Accept without asking if the pairing code equals this value
        /// (read it from the other device's screen).
        #[arg(long)]
        code: Option<String>,
        /// Start pairing and exit; confirm later with `noosync accept <id> --code ...`.
        #[arg(long, conflicts_with = "code")]
        detach: bool,
    },
    /// Show pending pairing and transfer requests.
    Prompts,
    /// Accept a pending request. Pairing requests require the code shown on the other device.
    Accept {
        id: String,
        #[arg(long)]
        code: Option<String>,
    },
    /// Reject a pending pairing or transfer request.
    Reject {
        id: String,
    },
    /// Send files or folders to a trusted device.
    Send {
        device: String,
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// Wait for completion and show progress.
        #[arg(long)]
        wait: bool,
    },
    /// List recent transfers.
    Transfers {
        #[arg(long, default_value_t = 20)]
        limit: u32,
    },
    Pause {
        transfer: String,
    },
    Resume {
        transfer: String,
    },
    Cancel {
        transfer: String,
    },
    /// Remove a device's trust.
    Revoke {
        device: String,
    },
    /// Play other devices' sound here: `audio`, `audio listen <device>`,
    /// `audio stop <device>`. The other device must allow `audio`.
    Audio {
        #[arg(value_parser = ["status", "listen", "stop"])]
        action: Option<String>,
        device: Option<String>,
    },
    /// Offer a web link (e.g. a browser tab) to a paired device. It is shown
    /// there; it is never opened automatically.
    Link {
        device: String,
        url: String,
        #[arg(long)]
        title: Option<String>,
    },
    /// Links other devices sent to this one.
    Links,
    /// Mark a paired device as your own: every permission (input, clipboard,
    /// files, screen, control, sound), transfers and screen sessions
    /// accepted without asking, links opened at once. `off` brings prompts back.
    /// Open the web address you last copied (Ctrl+L, Ctrl+C in the browser)
    /// on another device: moves the tab you are looking at.
    Tab {
        device: String,
    },
    Own {
        device: String,
        #[arg(value_parser = ["on", "off"])]
        state: String,
    },
    /// Automatically accept transfers from a trusted device.
    AutoAccept {
        device: String,
        #[arg(value_parser = ["on", "off"])]
        state: String,
    },
    /// Give a paired device a local name shown everywhere on this computer
    /// (no name: go back to the name it reports).
    Alias {
        device: String,
        name: Option<String>,
    },
    /// Give a paired device a permission: input, clipboard, transfer,
    /// screen, remote. `input` lets it drive this mouse and keyboard (KVM);
    /// `screen` lets it view this screen; `remote` lets a viewer control it.
    Allow {
        device: String,
        #[arg(required = true, value_parser = PERMISSIONS)]
        permissions: Vec<String>,
    },
    /// Take permissions away from a paired device.
    Deny {
        device: String,
        #[arg(required = true, value_parser = PERMISSIONS)]
        permissions: Vec<String>,
    },
    /// Remote desktop: sessions, pending requests and settings of this device.
    Remote {
        #[command(subcommand)]
        action: Option<RemoteAction>,
    },
    /// Watch a paired device's screen without a window and report frame
    /// rate, bandwidth, decode time and latency (a measurement tool; the
    /// desktop app is the real viewer).
    View {
        device: String,
        /// How long to watch.
        #[arg(long, default_value_t = 10)]
        seconds: u64,
        #[arg(long)]
        fps: Option<u32>,
        #[arg(long)]
        kbps: Option<u32>,
    },
    /// Share this computer's mouse and keyboard with neighbouring devices.
    Kvm {
        #[command(subcommand)]
        action: Option<KvmAction>,
    },
    /// Measure round-trip time to a trusted device.
    Ping {
        device: String,
    },
    /// Show recent security audit events.
    Audit {
        #[arg(long, default_value_t = 30)]
        limit: u32,
        /// Comma-separated values (time, device, event, detail) for export.
        #[arg(long)]
        csv: bool,
    },
    /// Show the organisation policy, or check a policy file before
    /// deploying it (`noosync policy check policy.toml`).
    Policy {
        #[command(subcommand)]
        action: Option<PolicyAction>,
    },
    /// Write a diagnostics report (versions, settings, devices, recent
    /// audit events and log; no keys or file contents) to a text file.
    Diag {
        /// Folder for the report (default: the current folder).
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Stream agent events.
    Watch,
    /// Change agent settings.
    Set {
        #[command(subcommand)]
        setting: Setting,
    },
    /// Ask the agent to exit.
    Shutdown,
}

#[derive(Debug, Subcommand)]
enum PolicyAction {
    /// Validate a policy file and print what it would enforce.
    Check { file: PathBuf },
}

#[derive(Debug, Subcommand)]
enum Setting {
    Name {
        name: String,
    },
    DownloadDir {
        path: PathBuf,
    },
    /// Outgoing bandwidth limit in KiB/s (0 = unlimited).
    RateLimit {
        kib_per_sec: u64,
    },
    /// Refuse incoming files larger than this many MiB (0 = no limit).
    MaxFileSize {
        mib: u64,
    },
    /// Refuse incoming transfers larger than this many MiB (0 = no limit).
    MaxTransferSize {
        mib: u64,
    },
    /// Refuse incoming files with these extensions, e.g. `exe bat`
    /// (no arguments clears the list).
    BlockedExtensions {
        extensions: Vec<String>,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(run(cli))
}

async fn run(cli: Cli) -> Result<()> {
    let paths = match &cli.home {
        Some(h) => Paths::under(h.clone()),
        None => Paths::resolve()?,
    };
    // Commands that work without a running agent.
    match &cli.cmd {
        Cmd::Diag { out } => {
            let path = diag::run(&paths, out.clone()).await?;
            println!("Wrote {}", path.display());
            println!("Look it over before sharing it: it lists device names and addresses.");
            return Ok(());
        }
        Cmd::Policy {
            action: Some(PolicyAction::Check { file }),
        } => {
            let p = noosync_core::Policy::load(file)?
                .ok_or_else(|| anyhow!("{} does not exist", file.display()))?;
            if cli.json {
                return print_json(&p.policy);
            }
            println!("{} is valid.", file.display());
            print_policy_rules(&p.policy.summary());
            return Ok(());
        }
        Cmd::Policy { action: None } => {
            if let Ok(client) = Client::connect(&paths).await {
                let ResponseData::Status(s) = client.call(Request::Status).await? else {
                    bail!("unexpected reply")
                };
                if cli.json {
                    return print_json(&s.policy);
                }
                match s.policy {
                    None => println!("No organisation policy ({}).", paths.policy_file.display()),
                    Some(p) => {
                        let org = if p.organization.is_empty() {
                            "-"
                        } else {
                            &p.organization
                        };
                        println!("Policy   {} (by {org})", p.path.display());
                        print_policy_rules(&p.rules);
                    }
                }
                return Ok(());
            }
            // Agent not running: show what it would load.
            match noosync_core::Policy::load(&paths.policy_file)? {
                None => println!("No organisation policy ({}).", paths.policy_file.display()),
                Some(p) => {
                    println!("Policy   {} (agent not running)", p.path.display());
                    print_policy_rules(&p.policy.summary());
                }
            }
            return Ok(());
        }
        _ => {}
    }
    let client = Client::connect(&paths)
        .await
        .context("cannot reach the Noosync agent — is `noosyncd` running?")?;
    let json = cli.json;
    match cli.cmd {
        Cmd::Diag { .. } | Cmd::Policy { .. } => unreachable!("handled above"),
        Cmd::Status => {
            let r = client.call(Request::Status).await?;
            if json {
                return print_json(&r);
            }
            let ResponseData::Status(s) = r else {
                bail!("unexpected reply")
            };
            println!("Device   {} ({})", s.device_name, s.platform);
            println!("ID       {}", s.device_id);
            println!("Version  {} (API {})", s.version, s.api_version);
            println!("Port     {}/udp", s.port);
            println!("Downloads {}", s.download_dir.display());
            println!(
                "Discovery {}",
                if s.discovery_enabled { "on" } else { "off" }
            );
            println!("Connections {}", s.active_connections);
            println!("Uptime   {} s", s.uptime_secs);
            if s.max_bytes_per_sec > 0 {
                println!("Rate limit {}/s", format_bytes(s.max_bytes_per_sec));
            }
            if s.max_file_size > 0 {
                println!("Max file {}", format_bytes(s.max_file_size));
            }
            if s.max_transfer_size > 0 {
                println!("Max transfer {}", format_bytes(s.max_transfer_size));
            }
            if !s.blocked_extensions.is_empty() {
                println!("Blocked  .{}", s.blocked_extensions.join(", ."));
            }
            if let Some(p) = s.policy {
                let org = if p.organization.is_empty() {
                    "-"
                } else {
                    &p.organization
                };
                println!("Policy   {} (by {org})", p.path.display());
                print_policy_rules(&p.rules);
            }
        }
        Cmd::Devices => {
            let devices = devices(&client).await?;
            if json {
                return print_json(&devices);
            }
            if devices.is_empty() {
                println!("No devices discovered or paired yet.");
            }
            for d in devices {
                let state = match (d.trusted, d.connected, d.discovered) {
                    (true, true, _) => "paired, connected",
                    (true, false, true) => "paired, online",
                    (true, false, false) => "paired, offline",
                    (false, _, _) => "not paired",
                };
                let mut addrs = d
                    .addresses
                    .iter()
                    .take(3)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ");
                if d.addresses.len() > 3 {
                    addrs.push_str(&format!(" (+{})", d.addresses.len() - 3));
                }
                println!(
                    "{}  {:<24} {:<18} {addrs}",
                    &d.device_id[..8],
                    d.name,
                    state
                );
                if let Some(rtt) = d.rtt_ms {
                    println!("          rtt {rtt:.1} ms");
                }
            }
        }
        Cmd::Pair {
            target,
            code,
            detach,
        } => {
            let target = resolve_target(&client, &target).await?;
            let mut events = client.subscribe().await?;
            let ResponseData::PairStarted(p) = client.call(Request::Pair { target }).await? else {
                bail!("unexpected reply")
            };
            if json {
                print_json(&p)?;
            } else {
                println!("Pairing with {} ({})", p.device_name, p.remote_addr);
                println!();
                println!("    Pairing code:  {}", p.code);
                println!();
                println!("Confirm that the other device shows the same code.");
            }
            if detach {
                if !json {
                    println!(
                        "Confirm with: noosync accept {} --code <code shown on the other device>",
                        p.pair_id
                    );
                }
                return Ok(());
            }
            let accept = match code {
                Some(c) => {
                    let ok = same_code(&c, &p.code);
                    if !ok {
                        eprintln!("The codes do NOT match — rejecting.");
                    }
                    ok
                }
                None => ask("Do the codes match? [y/N] ")?,
            };
            client
                .call(Request::PairDecision {
                    pair_id: p.pair_id.clone(),
                    accept,
                })
                .await?;
            wait_pair(&mut events, &p, json).await?;
        }
        Cmd::Prompts => {
            let r = client.call(Request::ListPrompts).await?;
            if json {
                return print_json(&r);
            }
            let ResponseData::Prompts { pairs, transfers } = r else {
                bail!("unexpected reply")
            };
            if pairs.is_empty() && transfers.is_empty() {
                println!("Nothing pending.");
            }
            for p in pairs {
                println!(
                    "pair      {}  from {} ({})  code {}",
                    p.pair_id, p.device_name, p.remote_addr, p.code
                );
            }
            for t in transfers {
                println!(
                    "transfer  {}  from {}: {} file(s), {} → {}",
                    t.transfer_id,
                    t.device_name,
                    t.file_count,
                    format_bytes(t.total_bytes),
                    t.destination.display()
                );
                for p in t.preview {
                    println!("            {p}");
                }
            }
        }
        Cmd::Accept { id, code } => decide(&client, &id, true, code).await?,
        Cmd::Reject { id } => decide(&client, &id, false, None).await?,
        Cmd::Send {
            device,
            paths,
            wait,
        } => {
            let device = resolve_device(&client, &device).await?;
            let paths = paths
                .into_iter()
                .map(|p| std::path::absolute(&p).with_context(|| format!("{}", p.display())))
                .collect::<Result<Vec<_>>>()?;
            let mut events = if wait {
                Some(client.subscribe().await?)
            } else {
                None
            };
            let ResponseData::TransferStarted { transfer_id } = client
                .call(Request::Send {
                    device_id: device.device_id.clone(),
                    paths,
                })
                .await?
            else {
                bail!("unexpected reply")
            };
            if json && !wait {
                return print_json(&serde_json::json!({ "transfer_id": transfer_id }));
            }
            println!("Transfer {transfer_id} to {} started.", device.name);
            if let Some(ev) = events.as_mut() {
                let t = follow_transfer(&client, ev, &transfer_id).await?;
                if json {
                    print_json(&t)?;
                }
                if t.status != "completed" {
                    bail!("transfer {}: {}", t.status, t.error.unwrap_or_default());
                }
            }
        }
        Cmd::Transfers { limit } => {
            let r = client.call(Request::ListTransfers { limit }).await?;
            if json {
                return print_json(&r);
            }
            let ResponseData::Transfers { transfers } = r else {
                bail!("unexpected reply")
            };
            if transfers.is_empty() {
                println!("No transfers yet.");
            }
            for t in transfers {
                print_transfer(&t);
            }
        }
        Cmd::Pause { transfer } => {
            let id = resolve_transfer(&client, &transfer).await?;
            client
                .call(Request::PauseTransfer { transfer_id: id })
                .await?;
        }
        Cmd::Resume { transfer } => {
            let id = resolve_transfer(&client, &transfer).await?;
            client
                .call(Request::ResumeTransfer { transfer_id: id })
                .await?;
        }
        Cmd::Cancel { transfer } => {
            let id = resolve_transfer(&client, &transfer).await?;
            client
                .call(Request::CancelTransfer { transfer_id: id })
                .await?;
        }
        Cmd::Revoke { device } => {
            let d = resolve_device(&client, &device).await?;
            client
                .call(Request::Revoke {
                    device_id: d.device_id,
                })
                .await?;
            println!("Revoked trust for {}.", d.name);
        }
        Cmd::Audio { action, device } => {
            let req = match (action.as_deref().unwrap_or("status"), device) {
                ("status", _) => Request::AudioStatus,
                (a, Some(dev)) => {
                    let d = resolve_device(&client, &dev).await?;
                    Request::AudioListen {
                        device_id: d.device_id,
                        on: a == "listen",
                    }
                }
                (_, None) => bail!("name the device: noosync audio listen <device>"),
            };
            let ResponseData::Audio(a) = client.call(req).await? else {
                bail!("unexpected reply")
            };
            if json {
                return print_json(&a);
            }
            println!(
                "Sound backend  {}{}",
                a.backend,
                if a.supported { "" } else { " (not supported)" }
            );
            for p in &a.listening {
                println!(
                    "Playing here   {:<20} {} ({:.0} ms buffered)",
                    p.name, p.state, p.buffered_ms
                );
            }
            for p in &a.serving {
                println!("Heard by       {:<20} {}", p.name, p.state);
            }
            if a.listening.is_empty() && a.serving.is_empty() {
                println!("No sound sharing. Start: noosync audio listen <device>");
            }
        }
        Cmd::Link { device, url, title } => {
            let d = resolve_device(&client, &device).await?;
            client
                .call(Request::SendLink {
                    device_id: d.device_id,
                    url,
                    title,
                })
                .await?;
            println!("Link sent to {}.", d.name);
        }
        Cmd::Links => {
            let ResponseData::Links { links } = client.call(Request::Links).await? else {
                bail!("unexpected reply")
            };
            if json {
                return print_json(&links);
            }
            if links.is_empty() {
                println!("No links received.");
            }
            for l in links {
                let title = if l.title.is_empty() {
                    String::new()
                } else {
                    format!("  ({})", l.title)
                };
                println!("{}  from {:<16} {}{title}", l.id, l.name, l.url);
            }
        }
        Cmd::Tab { device } => {
            let d = resolve_device(&client, &device).await?;
            client
                .call(Request::SendCopiedLink {
                    device_id: d.device_id,
                })
                .await?;
            println!("Opened on {}.", d.name);
        }
        Cmd::Own { device, state } => {
            let d = resolve_device(&client, &device).await?;
            client
                .call(Request::SetOwnDevice {
                    device_id: d.device_id,
                    enabled: state == "on",
                })
                .await?;
            println!(
                "{}: {}",
                d.name,
                if state == "on" {
                    "your device: everything allowed, nothing asked"
                } else {
                    "no longer marked as your device (prompts are back)"
                }
            );
        }
        Cmd::AutoAccept { device, state } => {
            let d = resolve_device(&client, &device).await?;
            client
                .call(Request::SetAutoAccept {
                    device_id: d.device_id,
                    enabled: state == "on",
                })
                .await?;
        }
        Cmd::Alias { device, name } => {
            let d = resolve_device(&client, &device).await?;
            client
                .call(Request::SetAlias {
                    device_id: d.device_id,
                    alias: name,
                })
                .await?;
        }
        Cmd::Allow {
            device,
            permissions,
        } => set_permissions(&client, &device, &permissions, true).await?,
        Cmd::Deny {
            device,
            permissions,
        } => set_permissions(&client, &device, &permissions, false).await?,
        Cmd::Kvm { action } => {
            let req = match action.unwrap_or(KvmAction::Status) {
                KvmAction::Status => Request::KvmStatus,
                KvmAction::On => kvm_req(Some(true), None, None, None, None),
                KvmAction::Off => kvm_req(Some(false), None, None, None, None),
                KvmAction::Clipboard { state } => {
                    kvm_req(None, None, None, Some(state == "on"), None)
                }
                KvmAction::Place {
                    device,
                    edge,
                    from,
                    to,
                } => {
                    let d = resolve_device(&client, &device).await?;
                    kvm_req(
                        None,
                        Some(noosync_ipc::KvmPlacement {
                            device_id: d.device_id,
                            edge,
                            start: Some(from / 100.0),
                            end: Some(to / 100.0),
                        }),
                        None,
                        None,
                        None,
                    )
                }
                KvmAction::Unplace { device } => {
                    let d = resolve_device(&client, &device).await?;
                    kvm_req(None, None, Some(d.device_id), None, None)
                }
                KvmAction::Pointer {
                    speed,
                    scroll,
                    invert,
                } => kvm_req(
                    None,
                    None,
                    None,
                    None,
                    Some(noosync_ipc::PointerSettings {
                        speed,
                        scroll_speed: scroll,
                        invert_scroll: invert.map(|v| v == "on"),
                    }),
                ),
            };
            let ResponseData::Kvm(k) = client.call(req).await? else {
                bail!("unexpected reply")
            };
            if json {
                return print_json(&k);
            }
            print_kvm(&k);
        }
        Cmd::Remote { action } => {
            let action = action.unwrap_or(RemoteAction::Status);
            let accept = matches!(action, RemoteAction::Accept { .. });
            let req = match action {
                RemoteAction::Status => Request::RemoteStatus,
                RemoteAction::Accept { request_id } | RemoteAction::Decline { request_id }
                    if request_id.is_none() =>
                {
                    let ResponseData::Remote(r) = client.call(Request::RemoteStatus).await? else {
                        bail!("unexpected reply")
                    };
                    let [p] = r.pending.as_slice() else {
                        bail!("{} pending requests; give the id", r.pending.len())
                    };
                    Request::RemoteDecision {
                        request_id: p.request_id.clone(),
                        accept,
                    }
                }
                RemoteAction::Accept { request_id } => Request::RemoteDecision {
                    request_id: request_id.unwrap_or_default(),
                    accept: true,
                },
                RemoteAction::Decline { request_id } => Request::RemoteDecision {
                    request_id: request_id.unwrap_or_default(),
                    accept: false,
                },
                RemoteAction::Disconnect { device } => {
                    let d = resolve_device(&client, &device).await?;
                    Request::RemoteDisconnect {
                        device_id: d.device_id,
                    }
                }
                RemoteAction::Ask { state } => Request::RemoteConfigure {
                    ask: Some(state == "on"),
                    max_fps: None,
                    bitrate_kbps: None,
                },
                RemoteAction::ResetScreens => Request::RemoteResetScreens,
                RemoteAction::Quality { fps, kbps } => Request::RemoteConfigure {
                    ask: None,
                    max_fps: fps,
                    bitrate_kbps: kbps,
                },
            };
            match client.call(req).await? {
                ResponseData::Remote(r) => {
                    if json {
                        return print_json(&r);
                    }
                    print_remote(&r);
                }
                _ => println!("done"),
            }
        }
        Cmd::View {
            device,
            seconds,
            fps,
            kbps,
        } => {
            let d = resolve_device(&client, &device).await?;
            view::run(&paths, &d.device_id, &d.name, seconds, fps, kbps, json).await?;
        }
        Cmd::Ping { device } => {
            let d = resolve_device(&client, &device).await?;
            let ResponseData::Pong { rtt_ms } = client
                .call(Request::Ping {
                    device_id: d.device_id,
                })
                .await?
            else {
                bail!("unexpected reply")
            };
            if json {
                return print_json(&serde_json::json!({ "rtt_ms": rtt_ms }));
            }
            println!("{}: {rtt_ms:.2} ms", d.name);
        }
        Cmd::Audit { limit, csv } => {
            let r = client.call(Request::Audit { limit }).await?;
            if json {
                return print_json(&r);
            }
            let ResponseData::Audit { events } = r else {
                bail!("unexpected reply")
            };
            if csv {
                println!("time_utc,unix,device,event,detail");
                for e in events.iter().rev() {
                    println!(
                        "{},{},{},{},{}",
                        format_utc(e.ts),
                        e.ts,
                        csv_field(e.device.as_deref().unwrap_or("")),
                        csv_field(&e.event),
                        csv_field(&e.detail)
                    );
                }
                return Ok(());
            }
            for e in events {
                let dev = e.device.as_deref().map_or("-", |d| &d[..8.min(d.len())]);
                println!(
                    "{}  {dev:<8}  {:<22} {}",
                    format_utc(e.ts),
                    e.event,
                    e.detail
                );
            }
        }
        Cmd::Watch => {
            let mut events = client.subscribe().await?;
            while let Some(e) = events.recv().await {
                if json {
                    println!("{}", serde_json::to_string(&e)?);
                } else {
                    println!("{e:?}");
                }
            }
        }
        Cmd::Set { setting } => {
            let mut s = SettingsUpdate::default();
            match setting {
                Setting::Name { name } => s.device_name = Some(name),
                Setting::DownloadDir { path } => s.download_dir = Some(std::path::absolute(path)?),
                Setting::RateLimit { kib_per_sec } => {
                    s.max_bytes_per_sec = Some(kib_per_sec.saturating_mul(1024))
                }
                Setting::MaxFileSize { mib } => s.max_file_size = Some(mib.saturating_mul(1 << 20)),
                Setting::MaxTransferSize { mib } => {
                    s.max_transfer_size = Some(mib.saturating_mul(1 << 20))
                }
                Setting::BlockedExtensions { extensions } => {
                    s.blocked_extensions = Some(extensions)
                }
            }
            client.call(Request::UpdateSettings { settings: s }).await?;
        }
        Cmd::Shutdown => {
            client.call(Request::Shutdown).await?;
        }
    }
    Ok(())
}

fn print_policy_rules(rules: &[String]) {
    if rules.is_empty() {
        println!("         (no rules)");
    }
    for r in rules {
        println!("         - {r}");
    }
}

/// One CSV field: quoted when it holds a separator, quote or line break.
/// A leading `=`, `+`, `-` or `@` is prefixed with `'` so a spreadsheet does
/// not evaluate a device name as a formula.
fn csv_field(v: &str) -> String {
    let v = if v.starts_with(['=', '+', '-', '@']) {
        format!("'{v}")
    } else {
        v.to_owned()
    };
    if v.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", v.replace('"', "\"\""))
    } else {
        v
    }
}

fn print_json<T: serde::Serialize>(v: &T) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(v)?);
    Ok(())
}

fn ask(question: &str) -> Result<bool> {
    print!("{question}");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(matches!(
        line.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

fn same_code(a: &str, b: &str) -> bool {
    let digits = |s: &str| s.chars().filter(char::is_ascii_digit).collect::<String>();
    let (a, b) = (digits(a), digits(b));
    a.len() == 6 && a == b
}

async fn devices(client: &Client) -> Result<Vec<DeviceEntry>> {
    match client.call(Request::ListDevices).await? {
        ResponseData::Devices { devices } => Ok(devices),
        _ => bail!("unexpected reply"),
    }
}

/// Match by full ID, unique ID prefix (≥ 4 chars) or unique name.
const PERMISSIONS: [&str; 6] = [
    "input",
    "clipboard",
    "transfer",
    "screen",
    "remote",
    "audio",
];

#[derive(Debug, Subcommand)]
enum RemoteAction {
    /// Show sessions and pending requests (default).
    Status,
    /// Accept the pending request (or the one with this id).
    Accept { request_id: Option<String> },
    /// Decline the pending request (or the one with this id).
    Decline { request_id: Option<String> },
    /// End the session with a device (hosted or viewed).
    Disconnect { device: String },
    /// Ask before every incoming session (recommended) or not.
    Ask {
        #[arg(value_parser = ["on", "off"])]
        state: String,
    },
    /// Upper bounds for sessions hosted here.
    Quality {
        #[arg(long)]
        fps: Option<u32>,
        #[arg(long)]
        kbps: Option<u32>,
    },
    /// Choose again which screens are shared (the system asks at the next
    /// session).
    ResetScreens,
}

#[derive(Debug, Subcommand)]
enum KvmAction {
    /// Show input sharing state (default).
    Status,
    /// Start watching screen edges.
    On,
    /// Stop input sharing.
    Off,
    /// Put a paired device beyond an edge of this screen. `--from`/`--to`
    /// limit it to part of the edge (percent), so two devices can share one.
    Place {
        device: String,
        #[arg(value_parser = ["left", "right", "top", "bottom"])]
        edge: String,
        /// Where along the edge the device starts, in percent (top/left = 0).
        #[arg(long, default_value_t = 0.0)]
        from: f32,
        /// Where along the edge the device ends, in percent.
        #[arg(long, default_value_t = 100.0)]
        to: f32,
    },
    /// Pointer settings used on other devices.
    Pointer {
        /// Pointer speed multiplier (0.1-10).
        #[arg(long)]
        speed: Option<f32>,
        /// Scroll multiplier (0.1-10).
        #[arg(long)]
        scroll: Option<f32>,
        /// Reverse scrolling on other devices.
        #[arg(long, value_parser = ["on", "off"])]
        invert: Option<String>,
    },
    /// Remove a device from the layout.
    Unplace { device: String },
    /// Turn clipboard sync on or off.
    Clipboard {
        #[arg(value_parser = ["on", "off"])]
        state: String,
    },
}

fn print_remote(r: &noosync_ipc::RemoteInfo) {
    println!(
        "Screen sharing {}{}",
        r.backend,
        if r.supported {
            ""
        } else {
            " (not supported on this device yet)"
        }
    );
    println!(
        "Ask first      {}",
        if r.ask {
            "yes"
        } else {
            "no (devices with the screen permission connect directly)"
        }
    );
    println!(
        "Limits         {} fps, {} kbit/s",
        r.max_fps, r.bitrate_kbps
    );
    for s in &r.hosting {
        println!(
            "Watching you   {} ({}) for {} s{}",
            s.name,
            short(&s.device_id),
            s.since_secs,
            if s.control { ", with control" } else { "" }
        );
    }
    for s in &r.viewing {
        println!(
            "You watch      {} ({}) for {} s",
            s.name,
            short(&s.device_id),
            s.since_secs
        );
    }
    for p in &r.pending {
        println!(
            "Request        {} wants to {} (id {}, {} s left): noosync remote accept|decline",
            p.name,
            if p.control {
                "control this screen"
            } else {
                "view this screen"
            },
            p.request_id,
            p.expires_in_secs
        );
    }
    if let Some(m) = &r.message {
        println!("Note           {m}");
    }
}

fn print_kvm(k: &noosync_ipc::KvmInfo) {
    println!("Input sharing  {}", if k.enabled { "on" } else { "off" });
    println!("State          {}", k.state);
    println!(
        "Backend        {}{}",
        k.backend,
        if k.supported { "" } else { " (not supported)" }
    );
    println!("Clipboard      {}", if k.clipboard { "on" } else { "off" });
    println!(
        "Pointer        speed {:.2}x, scroll {:.2}x{}",
        k.pointer_speed,
        k.scroll_speed,
        if k.invert_scroll { ", inverted" } else { "" }
    );
    let rects = |d: &[noosync_ipc::ScreenRect]| {
        d.iter()
            .map(|r| format!("{}x{} at {},{}", r.w, r.h, r.x, r.y))
            .collect::<Vec<_>>()
            .join("; ")
    };
    if !k.displays.is_empty() {
        println!("Displays       {}", rects(&k.displays));
    }
    if let Some(c) = &k.controlling {
        println!("Controlling    {}", short(c));
    }
    for c in &k.controlled_by {
        println!("Controlled by  {}", short(c));
    }
    for n in &k.neighbors {
        let st = if n.ready {
            "ready".to_string()
        } else {
            n.problem.clone().unwrap_or_else(|| "connecting".into())
        };
        let part = if n.start <= 0.0 && n.end >= 1.0 {
            String::new()
        } else {
            format!(" {:.0}-{:.0}%", n.start * 100.0, n.end * 100.0)
        };
        println!(
            "{:<6}{part} {:<8} {:<24} {st}",
            n.edge,
            short(&n.device_id),
            n.name
        );
        if !n.displays.is_empty() {
            println!("       displays {}", rects(&n.displays));
        }
    }
    if k.neighbors.is_empty() {
        println!("No neighbours. Add one: noosync kvm place <device> right");
    }
    if let (Some(p50), Some(p95)) = (k.rtt_p50_ms, k.rtt_p95_ms) {
        println!(
            "Input RTT      p50 {p50:.2} ms, p95 {p95:.2} ms ({} samples)",
            k.rtt_samples
        );
    }
    if let Some(m) = &k.message {
        println!("Note           {m}");
    }
}

fn short(id: &str) -> String {
    id.chars().take(8).collect()
}

async fn set_permissions(
    client: &Client,
    device: &str,
    permissions: &[String],
    allow: bool,
) -> Result<()> {
    let d = resolve_device(client, device).await?;
    if !d.trusted {
        bail!("{} is not paired", d.name);
    }
    let mut caps = d.capabilities.clone();
    for p in permissions {
        caps.retain(|c| !c.eq_ignore_ascii_case(p));
        if allow {
            caps.push(p.to_ascii_uppercase());
        }
    }
    client
        .call(Request::SetCapabilities {
            device_id: d.device_id.clone(),
            capabilities: caps.clone(),
        })
        .await?;
    println!(
        "{}: {}",
        d.name,
        if caps.is_empty() {
            "no permissions".into()
        } else {
            caps.join(", ")
        }
    );
    Ok(())
}

fn kvm_req(
    enabled: Option<bool>,
    place: Option<noosync_ipc::KvmPlacement>,
    unplace: Option<String>,
    clipboard: Option<bool>,
    pointer: Option<noosync_ipc::PointerSettings>,
) -> Request {
    Request::KvmConfigure {
        enabled,
        place,
        unplace,
        clipboard,
        pointer,
    }
}

async fn resolve_device(client: &Client, needle: &str) -> Result<DeviceEntry> {
    let all = devices(client).await?;
    let up = needle.replace('-', "").to_ascii_uppercase();
    if let Some(d) = all.iter().find(|d| d.device_id == up) {
        return Ok(d.clone());
    }
    let by_prefix: Vec<_> = all
        .iter()
        .filter(|d| up.len() >= 4 && d.device_id.starts_with(&up))
        .collect();
    let by_name: Vec<_> = all
        .iter()
        .filter(|d| d.name.eq_ignore_ascii_case(needle))
        .collect();
    match (by_prefix.as_slice(), by_name.as_slice()) {
        ([d], _) | ([], [d]) => Ok((*d).clone()),
        ([], []) => Err(anyhow!(
            "no device matches {needle:?} (see `noosync devices`)"
        )),
        _ => Err(anyhow!(
            "{needle:?} is ambiguous; use more of the device ID"
        )),
    }
}

async fn resolve_target(client: &Client, needle: &str) -> Result<PeerTarget> {
    if needle.contains(':') {
        return Ok(PeerTarget::Address {
            addr: needle.to_string(),
        });
    }
    let d = resolve_device(client, needle).await?;
    Ok(PeerTarget::Device {
        device_id: d.device_id,
    })
}

async fn resolve_transfer(client: &Client, needle: &str) -> Result<String> {
    let ResponseData::Transfers { transfers } =
        client.call(Request::ListTransfers { limit: 1000 }).await?
    else {
        bail!("unexpected reply")
    };
    let m: Vec<_> = transfers
        .iter()
        .filter(|t| t.id.starts_with(needle))
        .collect();
    match m.as_slice() {
        [t] => Ok(t.id.clone()),
        [] => bail!("no transfer matches {needle:?}"),
        _ => bail!("{needle:?} is ambiguous"),
    }
}

async fn decide(client: &Client, id: &str, accept: bool, code: Option<String>) -> Result<()> {
    let ResponseData::Prompts { pairs, transfers } = client.call(Request::ListPrompts).await?
    else {
        bail!("unexpected reply")
    };
    if let Some(p) = pairs.iter().find(|p| p.pair_id.starts_with(id)) {
        let accept = if accept {
            match code {
                Some(c) if same_code(&c, &p.code) => true,
                Some(_) => {
                    eprintln!("The codes do NOT match — rejecting pairing.");
                    false
                }
                None => {
                    println!("Pairing code on this device: {}", p.code);
                    ask("Does the other device show the same code? [y/N] ")?
                }
            }
        } else {
            false
        };
        client
            .call(Request::PairDecision {
                pair_id: p.pair_id.clone(),
                accept,
            })
            .await?;
        if !accept {
            bail!("pairing rejected");
        }
        println!("Pairing confirmed on this device.");
        return Ok(());
    }
    if let Some(t) = transfers.iter().find(|t| t.transfer_id.starts_with(id)) {
        client
            .call(Request::TransferDecision {
                transfer_id: t.transfer_id.clone(),
                accept,
            })
            .await?;
        println!("Transfer {}.", if accept { "accepted" } else { "declined" });
        return Ok(());
    }
    bail!("no pending request matches {id:?} (see `noosync prompts`)")
}

async fn wait_pair(
    events: &mut tokio::sync::mpsc::Receiver<Event>,
    p: &PairPrompt,
    json: bool,
) -> Result<()> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
    loop {
        let e = tokio::time::timeout_at(deadline, events.recv())
            .await
            .map_err(|_| anyhow!("timed out waiting for the other device"))?
            .ok_or_else(|| anyhow!("agent connection closed"))?;
        if let Event::PairFinished {
            pair_id,
            success,
            message,
            ..
        } = e
            && pair_id == p.pair_id
        {
            if json {
                print_json(&serde_json::json!({ "success": success, "message": message }))?;
            } else {
                println!("{message}");
            }
            if success {
                return Ok(());
            }
            bail!("pairing failed");
        }
    }
}

async fn follow_transfer(
    client: &Client,
    events: &mut tokio::sync::mpsc::Receiver<Event>,
    id: &str,
) -> Result<TransferInfo> {
    let mut last_line = std::time::Instant::now() - Duration::from_secs(1);
    loop {
        let e = tokio::time::timeout(Duration::from_secs(5), events.recv()).await;
        let info = match e {
            Ok(Some(Event::TransferUpdated(t))) if t.id == id => t,
            Ok(Some(Event::Lagged)) | Err(_) => {
                let ResponseData::Transfers { transfers } =
                    client.call(Request::ListTransfers { limit: 1000 }).await?
                else {
                    bail!("unexpected reply")
                };
                match transfers.into_iter().find(|t| t.id == id) {
                    Some(t) => t,
                    None => continue,
                }
            }
            Ok(Some(_)) => continue,
            Ok(None) => bail!("agent connection closed"),
        };
        if info.is_finished() {
            eprintln!();
            println!(
                "Transfer {}{}",
                info.status,
                info.error
                    .as_deref()
                    .map(|e| format!(": {e}"))
                    .unwrap_or_default()
            );
            return Ok(info);
        }
        if last_line.elapsed() >= Duration::from_millis(250) {
            last_line = std::time::Instant::now();
            let pct = if info.total_bytes > 0 {
                info.done_bytes as f64 * 100.0 / info.total_bytes as f64
            } else {
                0.0
            };
            eprint!(
                "\r{:<16} {:>6.1}%  {} / {}  {}/s      ",
                info.status,
                pct,
                format_bytes(info.done_bytes),
                format_bytes(info.total_bytes),
                format_bytes(info.bytes_per_sec as u64)
            );
        }
    }
}

fn print_transfer(t: &TransferInfo) {
    let arrow = if t.direction == "outgoing" {
        "→"
    } else {
        "←"
    };
    let pct = if t.total_bytes > 0 {
        t.done_bytes as f64 * 100.0 / t.total_bytes as f64
    } else {
        100.0
    };
    println!(
        "{}  {arrow} {:<20} {:<16} {:>5.1}%  {:>10}  {}",
        &t.id[..8],
        t.peer_name,
        t.status,
        pct,
        format_bytes(t.total_bytes),
        t.location
    );
    if let Some(e) = &t.error {
        println!("          {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::csv_field;

    #[test]
    fn csv_fields_are_quoted_and_formula_safe() {
        assert_eq!(csv_field("paired"), "paired");
        assert_eq!(csv_field("a,b"), "\"a,b\"");
        assert_eq!(csv_field("say \"hi\""), "\"say \"\"hi\"\"\"");
        assert_eq!(csv_field("=HYPERLINK(1)"), "'=HYPERLINK(1)");
        assert_eq!(csv_field("-1,2"), "\"'-1,2\"");
    }
}
