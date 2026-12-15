//! `but agent hello`: announcing an agent session to a running GitButler app, and the
//! presence every agent's `but` calls keep fresh on their own.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use but_agent_presence::{AppBeat, Lease, Presence, current_tty, now_ms};

use crate::utils::{OutputChannel, detect_agent};

/// The session id a `but` call from the agent `agent` in `project` belongs to: its terminal
/// when it has one, so every call in that pane is one session, else the project.
fn session_for(agent: &str, project: &Path, tty: Option<&str>) -> String {
    match tty.filter(|tty| !tty.is_empty()) {
        Some(tty) => format!("{agent}@{tty}"),
        None => format!("{agent}@{}", project.display()),
    }
}

/// The canonical worktree folder `current_dir` is in and the canonical folder itself.
fn worktree_of(current_dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let repo = gix::discover(current_dir).ok()?;
    let root = repo.workdir().map(Path::to_path_buf)?;
    Some((canonical(&root), canonical(current_dir)))
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned())
}

fn detected_agent() -> Option<String> {
    detect_agent::detect().map(|agent| agent.as_str().to_owned())
}

/// Announce the agent `agent` running `but` in `current_dir`, refreshing its session's lease.
///
/// Best effort: a failed announcement must never change what the command it runs says or
/// whether it succeeds.
pub(crate) fn announce_automatically(current_dir: &Path, agent: detect_agent::Agent) {
    let Some((project, cwd)) = worktree_of(current_dir) else {
        return;
    };
    let Some(presence) = Presence::default_location() else {
        return;
    };
    let now = now_ms();
    let agent = agent.as_str();
    let tty = current_tty();
    let lease = Lease {
        session: session_for(agent, &project, tty.as_deref()),
        agent: agent.to_owned(),
        project,
        cwd,
        pid: None,
        tty,
        started_at: now,
        seen_at: now,
    };
    if let Err(err) = presence.announce(lease) {
        tracing::debug!("couldn't announce the agent session: {err:#}");
    }
}

/// Announce a session explicitly, keeping the one an earlier `hello` started.
pub(super) fn hello(
    current_dir: &Path,
    out: &mut OutputChannel,
    agent_flag: Option<&str>,
    session_flag: Option<&str>,
    tty_flag: Option<&str>,
    pid: Option<u32>,
) -> Result<()> {
    let agent = agent_flag
        .map(str::to_owned)
        .or_else(detected_agent)
        .unwrap_or_else(|| "unknown".to_owned());
    let Some((project, cwd)) = worktree_of(current_dir) else {
        anyhow::bail!("Not inside a Git repository, so there is no project to connect to.");
    };
    let tty = tty_flag.map(str::to_owned).or_else(current_tty);
    let session = session_flag
        .map(str::to_owned)
        .unwrap_or_else(|| session_for(&agent, &project, tty.as_deref()));
    let presence = Presence::default_location()
        .context("Couldn't find GitButler's data directory to announce the session in.")?;
    let now = now_ms();
    let lease = presence.announce(Lease {
        session: session.clone(),
        agent,
        project,
        cwd,
        pid,
        tty,
        started_at: now,
        seen_at: now,
    })?;
    let ack = presence.acknowledgement(&session, now);
    write_handshake(out, &lease, ack.map(|ack| ack.app_pid))
}

fn write_handshake(out: &mut OutputChannel, lease: &Lease, app_pid: Option<u32>) -> Result<()> {
    if let Some(out) = out.for_json() {
        out.write_value(serde_json::json!({
            "session": lease.session,
            "agent": lease.agent,
            "project": lease.project,
            "started_at": lease.started_at,
            "seen_at": lease.seen_at,
            "acknowledged": app_pid.is_some(),
            "app_pid": app_pid,
        }))?;
        return Ok(());
    }
    let Some(out) = out.for_human() else {
        return Ok(());
    };
    writeln!(out, "{} in {}", lease.agent, lease.project.display())?;
    writeln!(out, "  session  {}", lease.session)?;
    match app_pid {
        Some(pid) => writeln!(out, "  app      connected to GitButler (pid {pid})")?,
        None => writeln!(
            out,
            "  app      no GitButler app acknowledged this session; open GitButler to see it"
        )?,
    }
    Ok(())
}

/// Withdraw a session explicitly, as a session hook does when the agent exits.
pub(super) fn bye(
    current_dir: &Path,
    out: &mut OutputChannel,
    session_flag: Option<&str>,
) -> Result<()> {
    let session = match session_flag {
        Some(session) => session.to_owned(),
        None => {
            let agent = detected_agent().unwrap_or_else(|| "unknown".to_owned());
            let Some((project, _)) = worktree_of(current_dir) else {
                anyhow::bail!(
                    "Not inside a Git repository, so there is no session to withdraw. Pass `--session`."
                );
            };
            let tty = current_tty();
            session_for(&agent, &project, tty.as_deref())
        }
    };
    let presence = Presence::default_location()
        .context("Couldn't find GitButler's data directory to withdraw the session from.")?;
    let was_connected = (presence.leases(now_ms()).into_iter())
        .any(|lease| lease.session == session);
    presence.leave(&session)?;

    if let Some(out) = out.for_json() {
        out.write_value(serde_json::json!({
            "session": session,
            "withdrawn": was_connected,
        }))?;
        return Ok(());
    }
    let Some(out) = out.for_human() else {
        return Ok(());
    };
    match was_connected {
        true => writeln!(out, "Withdrew agent session {session}.")?,
        false => writeln!(out, "No agent session {session} was connected.")?,
    }
    Ok(())
}

/// List the connected agent sessions and whether an app has acknowledged each.
pub(super) fn status(current_dir: &Path, out: &mut OutputChannel) -> Result<()> {
    let presence = Presence::default_location()
        .context("Couldn't find GitButler's data directory to read connected sessions from.")?;
    let now = now_ms();
    if let Err(err) = presence.prune(now) {
        tracing::debug!("couldn't prune agent presence: {err:#}");
    }
    let leases = presence.leases(now);
    let apps = presence.apps(now);
    let rows: Vec<serde_json::Value> = (leases.iter())
        .map(|lease| {
            let ack = presence.acknowledgement(&lease.session, now);
            serde_json::json!({
                "session": lease.session,
                "agent": lease.agent,
                "project": lease.project,
                "active": lease.is_active(now),
                "seen_at": lease.seen_at,
                "acknowledged": ack.is_some(),
                "app_pid": ack.map(|ack| ack.app_pid),
            })
        })
        .collect();
    if let Some(out) = out.for_json() {
        out.write_value(serde_json::json!({
            "agents": rows,
            "apps": apps.iter().map(|beat| beat_json(beat)).collect::<Vec<_>>(),
            "this": current_session(current_dir, now),
        }))?;
        return Ok(());
    }
    let Some(out) = out.for_human() else {
        return Ok(());
    };
    if leases.is_empty() {
        writeln!(out, "No agents connected.")?;
        writeln!(
            out,
            "Agents connect on their own when they run `but`, or with `but agent hello`."
        )?;
        return Ok(());
    }
    for (lease, row) in leases.iter().zip(&rows) {
        let acked = row["acknowledged"].as_bool().unwrap_or(false);
        let activity = match lease.is_active(now) {
            true => "active",
            false => "idle",
        };
        let app = match acked {
            true => "connected to GitButler",
            false => "waiting for GitButler",
        };
        writeln!(
            out,
            "{} · {} · {activity} · {app}",
            lease.agent,
            lease.project.display()
        )?;
        writeln!(out, "  session  {}", lease.session)?;
    }
    Ok(())
}

fn beat_json(beat: &AppBeat) -> serde_json::Value {
    serde_json::json!({
        "pid": beat.pid,
        "projects": beat.projects,
        "updated_at": beat.updated_at,
    })
}

fn current_session(current_dir: &Path, now: u64) -> Option<serde_json::Value> {
    let agent = detected_agent()?;
    let (project, _) = worktree_of(current_dir)?;
    let tty = current_tty();
    let session = session_for(&agent, &project, tty.as_deref());
    let presence = Presence::default_location()?;
    let ack = presence.acknowledgement(&session, now);
    Some(serde_json::json!({
        "session": session,
        "acknowledged": ack.is_some(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_is_named_by_its_harness_and_terminal() {
        assert_eq!(
            session_for("claude-code", Path::new("/repo"), Some("/dev/ttys004")),
            "claude-code@/dev/ttys004",
            "calls in one terminal are one session"
        );
        assert_eq!(
            session_for("codex", Path::new("/repo"), None),
            "codex@/repo",
            "without a terminal the project names the session"
        );
        assert_eq!(
            session_for("codex", Path::new("/repo"), Some("")),
            "codex@/repo",
            "an empty terminal doesn't name a session"
        );
    }
}
