//! The handshake between AI coding agents using `but` and a running GitButler app.
//!
//! An agent announces itself with a [`Lease`] in the app's data directory whenever it runs
//! `but`. A running app watches that directory, acknowledges the leases whose project it has
//! open with an [`Ack`], and keeps an [`AppBeat`] of its own so the agent can tell whether an
//! app is there to see it. Leases expire, and a lease or app whose process is gone is ignored
//! at once.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// How long an agent stays connected without running `but` again.
pub const LEASE_TTL_MS: u64 = 10 * 60 * 1000;

/// How recently an agent ran `but` for it to show as active rather than idle.
pub const ACTIVE_WINDOW_MS: u64 = 45 * 1000;

/// How old an app's beat may be while its process is alive and still count.
pub const APP_BEAT_STALE_MS: u64 = 5 * 60 * 1000;

const DIR_NAME: &str = "agent-presence";

/// An agent session using `but` in a project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lease {
    /// The session's id, stable across the `but` invocations it makes.
    pub session: String,
    /// The harness, like `claude-code`.
    pub agent: String,
    /// The worktree the agent works in, canonicalized.
    pub project: PathBuf,
    /// The folder the agent ran `but` from, canonicalized when it existed.
    pub cwd: PathBuf,
    /// The agent process, when known, so the lease ends when it does.
    #[serde(default)]
    pub pid: Option<u32>,
    /// The terminal the session runs in, when it has one.
    #[serde(default)]
    pub tty: Option<String>,
    /// When the first `but` call of the session was seen, in milliseconds since the epoch.
    pub started_at: u64,
    /// When the latest `but` call of the session was seen.
    pub seen_at: u64,
}

impl Lease {
    /// Whether the agent ran `but` within [`ACTIVE_WINDOW_MS`] of `now_ms`.
    pub fn is_active(&self, now_ms: u64) -> bool {
        now_ms.saturating_sub(self.seen_at) <= ACTIVE_WINDOW_MS
    }
}

/// A running GitButler app, and the projects it has open.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppBeat {
    pub pid: u32,
    /// The projects' main checkouts and linked worktrees, canonicalized.
    pub projects: Vec<PathBuf>,
    /// When the app last wrote this, in milliseconds since the epoch.
    pub updated_at: u64,
}

/// An app's acknowledgement of an agent session's lease.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ack {
    pub session: String,
    pub app_pid: u32,
    /// When the app acknowledged it, in milliseconds since the epoch.
    pub at: u64,
}

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_millis() as u64)
        .unwrap_or_default()
}

/// The terminal this process is attached to, if any.
#[cfg(unix)]
pub fn current_tty() -> Option<String> {
    for fd in [libc::STDIN_FILENO, libc::STDOUT_FILENO, libc::STDERR_FILENO] {
        // SAFETY: `ttyname` returns a pointer to a string it owns, or null.
        let ptr = unsafe { libc::ttyname(fd) };
        if ptr.is_null() {
            continue;
        }
        // SAFETY: `ptr` is a valid, null-terminated string for as long as the process keeps it.
        let name = unsafe { std::ffi::CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned();
        if !name.is_empty() {
            return Some(name);
        }
    }
    None
}

/// The terminal this process is attached to, if any.
#[cfg(not(unix))]
pub fn current_tty() -> Option<String> {
    None
}

/// Whether `pid` names a process that exists.
#[cfg(unix)]
pub fn is_process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // SAFETY: signal 0 checks that the process exists without touching it.
    match unsafe { libc::kill(pid, 0) } {
        0 => true,
        _ => std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM),
    }
}

/// Whether `pid` names a process that exists.
#[cfg(not(unix))]
pub fn is_process_alive(pid: u32) -> bool {
    pid != 0
}

/// Whether `a` and `b` name the same folder, resolving links when both still exist.
pub fn same_path(a: &Path, b: &Path) -> bool {
    let resolve = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    resolve(a) == resolve(b)
}

/// The directory the leases, acks and app beats are kept in.
#[derive(Debug, Clone)]
pub struct Presence {
    root: PathBuf,
}

impl Presence {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The presence directory of this build's app channel, if its data directory is known.
    pub fn default_location() -> Option<Self> {
        but_path::app_data_dir()
            .ok()
            .map(|dir| Self::new(dir.join(DIR_NAME)))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn leases_dir(&self) -> PathBuf {
        self.root.join("leases")
    }

    fn acks_dir(&self) -> PathBuf {
        self.root.join("acks")
    }

    fn apps_dir(&self) -> PathBuf {
        self.root.join("apps")
    }

    /// Write `lease`, keeping the `started_at` of an existing lease for the same session,
    /// agent and project.
    pub fn announce(&self, mut lease: Lease) -> Result<Lease> {
        let path = self.lease_path(&lease.session);
        if let Some(existing) = read_json::<Lease>(&path)
            && existing.agent == lease.agent
            && existing.project == lease.project
        {
            lease.started_at = existing.started_at;
        }
        write_json(&self.leases_dir(), &file_name(&lease.session), &lease)?;
        Ok(lease)
    }

    /// Remove the lease and acknowledgement of `session`.
    pub fn leave(&self, session: &str) -> Result<()> {
        remove_if_exists(&self.lease_path(session))?;
        remove_if_exists(&self.ack_path(session))?;
        Ok(())
    }

    /// Every lease still in force at `now_ms`, freshest first.
    pub fn leases(&self, now_ms: u64) -> Vec<Lease> {
        let mut leases: Vec<Lease> = read_json_dir(&self.leases_dir())
            .into_iter()
            .filter(|lease: &Lease| lease_is_live(lease, now_ms))
            .collect();
        leases.sort_by(|a, b| {
            b.seen_at
                .cmp(&a.seen_at)
                .then_with(|| a.session.cmp(&b.session))
        });
        leases
    }

    /// Remove leases that expired or whose process is gone, acknowledgements without a lease,
    /// and beats from apps that exited or went quiet.
    pub fn prune(&self, now_ms: u64) -> Result<()> {
        let mut live_sessions = HashSet::new();
        for (name, lease) in read_json_dir_named::<Lease>(&self.leases_dir()) {
            if lease_is_live(&lease, now_ms) {
                live_sessions.insert(lease.session);
            } else {
                remove_if_exists(&self.leases_dir().join(name))?;
            }
        }
        for (name, ack) in read_json_dir_named::<Ack>(&self.acks_dir()) {
            if !live_sessions.contains(&ack.session) {
                remove_if_exists(&self.acks_dir().join(name))?;
            }
        }
        for (name, beat) in read_json_dir_named::<AppBeat>(&self.apps_dir()) {
            if !beat_is_live(&beat, now_ms) {
                remove_if_exists(&self.apps_dir().join(name))?;
            }
        }
        Ok(())
    }

    /// Acknowledge `session` for the app `app_pid`. Rewriting a fresh acknowledgement is skipped.
    pub fn acknowledge(&self, session: &str, app_pid: u32, now_ms: u64) -> Result<Ack> {
        let path = self.ack_path(session);
        if let Some(existing) = read_json::<Ack>(&path)
            && existing.app_pid == app_pid
            && now_ms.saturating_sub(existing.at) < 10_000
        {
            return Ok(existing);
        }
        let ack = Ack {
            session: session.to_owned(),
            app_pid,
            at: now_ms,
        };
        write_json(&self.acks_dir(), &file_name(session), &ack)?;
        Ok(ack)
    }

    /// The acknowledgement of `session` by an app still running at `now_ms`, if there is one.
    pub fn acknowledgement(&self, session: &str, now_ms: u64) -> Option<Ack> {
        let ack = read_json::<Ack>(&self.ack_path(session))?;
        let beat = read_json::<AppBeat>(&self.apps_dir().join(format!("{}.json", ack.app_pid)))?;
        (beat.pid == ack.app_pid && beat_is_live(&beat, now_ms)).then_some(ack)
    }

    /// Write the beat of a running app.
    pub fn write_beat(&self, beat: &AppBeat) -> Result<()> {
        write_json(
            &self.apps_dir(),
            &format!("{}.json", beat.pid),
            beat,
        )
    }

    /// Remove the beat of the app `pid`, as it exits.
    pub fn remove_beat(&self, pid: u32) -> Result<()> {
        remove_if_exists(&self.apps_dir().join(format!("{pid}.json")))
    }

    /// The apps still running at `now_ms`.
    pub fn apps(&self, now_ms: u64) -> Vec<AppBeat> {
        let mut beats: Vec<AppBeat> = read_json_dir(&self.apps_dir())
            .into_iter()
            .filter(|beat: &AppBeat| beat_is_live(beat, now_ms))
            .collect();
        beats.sort_by(|a, b| a.pid.cmp(&b.pid));
        beats
    }

    /// The app still running at `now_ms` that has `project` open, if any.
    pub fn connected_app(&self, project: &Path, now_ms: u64) -> Option<AppBeat> {
        (self.apps(now_ms).into_iter()).find(|beat| {
            (beat.projects.iter()).any(|open| same_path(open, project))
        })
    }

    fn lease_path(&self, session: &str) -> PathBuf {
        self.leases_dir().join(file_name(session))
    }

    fn ack_path(&self, session: &str) -> PathBuf {
        self.acks_dir().join(file_name(session))
    }
}

fn lease_is_live(lease: &Lease, now_ms: u64) -> bool {
    now_ms.saturating_sub(lease.seen_at) <= LEASE_TTL_MS
        && lease.pid.is_none_or(is_process_alive)
}

fn beat_is_live(beat: &AppBeat, now_ms: u64) -> bool {
    now_ms.saturating_sub(beat.updated_at) <= APP_BEAT_STALE_MS && is_process_alive(beat.pid)
}

/// A filename for `session`: its safe characters, cut short, then a hash so sessions that
/// sanitize alike stay apart.
fn file_name(session: &str) -> String {
    let mut stem: String = (session.bytes())
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' => byte as char,
            _ => '-',
        })
        .take(64)
        .collect();
    if stem.is_empty() {
        stem.push('_');
    }
    // FNV-1a, enough to tell two session ids apart in one directory.
    let hash = (session.bytes()).fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    format!("{stem}-{hash:016x}.json")
}

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn write_json<T: Serialize>(dir: &Path, name: &str, value: &T) -> Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("couldn't create {}", dir.display()))?;
    let unique = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".{name}.{}.{unique}.tmp", process::id()));
    fs::write(&tmp, serde_json::to_vec(value)?)
        .with_context(|| format!("couldn't write {}", tmp.display()))?;
    let to = dir.join(name);
    if let Err(err) = fs::rename(&tmp, &to) {
        remove_if_exists(&tmp)?;
        return Err(err).with_context(|| format!("couldn't move into {}", to.display()));
    }
    Ok(())
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Option<T> {
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn read_json_dir_named<T: DeserializeOwned>(dir: &Path) -> Vec<(String, T)> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    (entries.flatten())
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            if !name.ends_with(".json") || name.starts_with('.') {
                return None;
            }
            let value = read_json::<T>(&entry.path())?;
            Some((name, value))
        })
        .collect()
}

fn read_json_dir<T: DeserializeOwned>(dir: &Path) -> Vec<T> {
    read_json_dir_named(dir)
        .into_iter()
        .map(|(_, value)| value)
        .collect()
}

fn remove_if_exists(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err).with_context(|| format!("couldn't remove {}", path.display())),
    }
}
