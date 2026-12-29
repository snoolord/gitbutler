//! Agent sessions using `but` in the projects the app has open, and the handshake that
//! identifies them: the agent announces itself, and the app acknowledges it while it keeps an
//! up-to-date beat of its own.

use std::path::PathBuf;
use std::time::Duration;

use but_agent_presence::{ACTIVE_WINDOW_MS, AppBeat, Presence, now_ms, same_path};
use gpui::{Context, Task};

use super::{ProjectId, Store};
use crate::backend;

/// How often the leases are read while the window shows.
const POLL: Duration = Duration::from_secs(2);

/// How often they are read while no part of the window shows: the app keeps saying it is
/// here, but no agent should turn the screen's worth of work on for a hidden window.
const HIDDEN_POLL: Duration = Duration::from_secs(15);

/// An agent session connected to the app, working in one of its projects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentConnection {
    pub session: String,
    pub agent: String,
    /// The open project the agent works in.
    pub project: ProjectId,
    /// The worktree inside it the agent works in.
    pub worktree: PathBuf,
    /// When the agent last ran `but`, in milliseconds since the epoch.
    pub seen_at: u64,
}

impl AgentConnection {
    /// Whether the agent ran `but` recently enough to show as active rather than idle.
    pub fn is_active(&self, now_ms: u64) -> bool {
        now_ms.saturating_sub(self.seen_at) <= ACTIVE_WINDOW_MS
    }
}

pub struct Agents {
    /// The acknowledged sessions in the open projects, freshest first.
    pub connected: Vec<AgentConnection>,
    _poll: Task<()>,
}

impl Agents {
    pub(super) fn start(cx: &mut Context<Store>) -> Self {
        Self {
            connected: Vec::new(),
            _poll: Store::poll_agents(cx),
        }
    }
}

impl Drop for Agents {
    fn drop(&mut self) {
        // The app is going away: agents shouldn't wait for a beat that no longer exists.
        if let Some(presence) = Presence::default_location() {
            let _ = presence.remove_beat(std::process::id());
        }
    }
}

impl Store {
    fn poll_agents(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                let Ok((hidden, projects)) =
                    this.update(cx, |store, _| (store.hidden, store.agent_projects()))
                else {
                    return;
                };
                let pid = std::process::id();
                let now = now_ms();
                let read = backend::run(move || poll(&projects, pid, now)).await;
                match read {
                    Ok(connected) => {
                        let changed = this.update(cx, |store, cx| {
                            if store.agents.connected != connected {
                                store.agents.connected = connected;
                                cx.notify();
                            }
                        });
                        if changed.is_err() {
                            return;
                        }
                    }
                    Err(err) => tracing::debug!("couldn't read agent presence: {err:#}"),
                }
                let wait = match hidden {
                    true => HIDDEN_POLL,
                    false => POLL,
                };
                cx.background_executor().timer(wait).await;
            }
        })
    }

    /// Each open project's main checkout and linked worktrees, which agents can work in.
    fn agent_projects(&self) -> Vec<(ProjectId, Vec<PathBuf>)> {
        (self.projects.iter())
            .map(|entry| {
                let mut paths = vec![entry.project.path.clone()];
                if let Some(workspace) = &entry.workspace {
                    paths.extend(
                        (workspace.worktrees.iter()).map(|worktree| worktree.path.clone()),
                    );
                }
                (entry.id.clone(), paths)
            })
            .collect()
    }
}

/// One pass of presence: write the app's beat, clear what expired, and acknowledge every live
/// agent session working in one of `projects`.
fn poll(
    projects: &[(ProjectId, Vec<PathBuf>)],
    app_pid: u32,
    now: u64,
) -> anyhow::Result<Vec<AgentConnection>> {
    let Some(presence) = Presence::default_location() else {
        return Ok(Vec::new());
    };
    presence.prune(now)?;
    let open = (projects.iter())
        .flat_map(|(_, paths)| paths.iter().cloned())
        .collect();
    presence.write_beat(&AppBeat {
        pid: app_pid,
        projects: open,
        updated_at: now,
    })?;
    let mut connected = Vec::new();
    for lease in presence.leases(now) {
        let Some((project, _)) = (projects.iter()).find(|(_, paths)| {
            (paths.iter()).any(|path| same_path(path, &lease.project))
        }) else {
            continue;
        };
        presence.acknowledge(&lease.session, app_pid, now)?;
        connected.push(AgentConnection {
            session: lease.session,
            agent: lease.agent,
            project: project.clone(),
            worktree: lease.project,
            seen_at: lease.seen_at,
        });
    }
    Ok(connected)
}
