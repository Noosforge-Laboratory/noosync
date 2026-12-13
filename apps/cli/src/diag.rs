//! `noosync diag`: one text file with what support needs to understand a
//! problem, written locally for the user to look at and pass on themselves.
//!
//! Included: versions, OS, directories, the organisation policy, the
//! configuration file, agent status, devices (IDs, names, permissions,
//! addresses), input sharing / remote / sound state, the last transfers,
//! recent audit events and the end of the agent log.
//!
//! Never included: the identity key, the local API token, file contents.
//! Nothing is sent anywhere.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use noosync_core::util::{format_utc, now_unix};
use noosync_core::{AGENT_LOG, Paths, Policy};
use noosync_ipc::{Client, Request, ResponseData};

/// Lines of the agent log copied into the report.
const LOG_LINES: usize = 400;

pub async fn run(paths: &Paths, out_dir: Option<PathBuf>) -> Result<PathBuf> {
    let mut r = String::new();
    let now = now_unix();
    let _ = writeln!(r, "Noosync diagnostics, {}", format_utc(now));
    let _ = writeln!(r, "noosync CLI {}", noosync_core::VERSION);
    let _ = writeln!(
        r,
        "OS {} {} ({})",
        std::env::consts::OS,
        std::env::consts::ARCH,
        os_version()
    );
    section(&mut r, "Directories");
    let _ = writeln!(r, "config  {}", paths.config_dir.display());
    let _ = writeln!(r, "data    {}", paths.data_dir.display());
    let _ = writeln!(r, "logs    {}", paths.log_dir().display());
    let _ = writeln!(r, "policy  {}", paths.policy_file.display());

    section(&mut r, "Organisation policy");
    match Policy::load(&paths.policy_file) {
        Ok(None) => r.push_str("none\n"),
        Ok(Some(p)) => {
            for rule in p.policy.summary() {
                let _ = writeln!(r, "- {rule}");
            }
        }
        Err(e) => {
            let _ = writeln!(r, "INVALID: {e}");
        }
    }

    section(&mut r, "config.toml");
    match std::fs::read_to_string(paths.config_file()) {
        Ok(t) => r.push_str(&t),
        Err(e) => {
            let _ = writeln!(r, "unreadable: {e}");
        }
    }

    section(&mut r, "Agent");
    match Client::connect(paths).await {
        Err(e) => {
            let _ = writeln!(r, "not reachable: {e:#}");
        }
        Ok(client) => {
            for (title, req) in [
                ("status", Request::Status),
                ("devices", Request::ListDevices),
                ("input sharing", Request::KvmStatus),
                ("remote desktop", Request::RemoteStatus),
                ("sound", Request::AudioStatus),
                ("transfers (last 20)", Request::ListTransfers { limit: 20 }),
            ] {
                let _ = writeln!(r, "## {title}");
                match client.call(req).await {
                    Ok(data) => r.push_str(&pretty(&data)),
                    Err(e) => {
                        let _ = writeln!(r, "error: {e}");
                    }
                }
                r.push('\n');
            }
            let _ = writeln!(r, "## audit (last 100)");
            match client.call(Request::Audit { limit: 100 }).await {
                Ok(ResponseData::Audit { events }) => {
                    for e in events {
                        let _ = writeln!(
                            r,
                            "{}  {:<10} {:<24} {}",
                            format_utc(e.ts),
                            e.device.as_deref().map_or("-", |d| &d[..8.min(d.len())]),
                            e.event,
                            e.detail
                        );
                    }
                }
                Ok(other) => r.push_str(&pretty(&other)),
                Err(e) => {
                    let _ = writeln!(r, "error: {e}");
                }
            }
        }
    }

    section(&mut r, &format!("Agent log (last {LOG_LINES} lines)"));
    let lines = noosync_core::logging::tail(&paths.log_dir(), AGENT_LOG, LOG_LINES);
    if lines.is_empty() {
        r.push_str("no log file (the agent may be an older version, or log elsewhere)\n");
    }
    for l in lines {
        r.push_str(&l);
        r.push('\n');
    }

    let dir = match out_dir {
        Some(d) => d,
        None => std::env::current_dir().context("current directory")?,
    };
    let path = dir.join(format!("noosync-diag-{now}.txt"));
    write_report(&path, &r)?;
    Ok(path)
}

fn section(r: &mut String, title: &str) {
    let _ = writeln!(r, "\n==== {title} ====");
}

/// Pretty JSON of a reply. Replies carry no secrets (the agent never sends
/// keys or tokens over the local API); this is only formatting.
fn pretty(data: &ResponseData) -> String {
    let mut s = serde_json::to_string_pretty(data).unwrap_or_else(|e| format!("{e}"));
    s.push('\n');
    s
}

fn write_report(path: &Path, text: &str) -> Result<()> {
    std::fs::write(path, text).with_context(|| format!("writing {}", path.display()))
}

fn os_version() -> String {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/etc/os-release")
            .ok()
            .and_then(|t| {
                t.lines()
                    .find_map(|l| l.strip_prefix("PRETTY_NAME="))
                    .map(|v| v.trim_matches('"').to_owned())
            })
            .unwrap_or_else(|| "unknown".into())
    }
    #[cfg(not(target_os = "linux"))]
    {
        std::env::var("OS").unwrap_or_else(|_| "unknown".into())
    }
}
