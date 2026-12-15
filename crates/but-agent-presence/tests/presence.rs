use std::path::PathBuf;
use std::process;

use but_agent_presence::{APP_BEAT_STALE_MS, AppBeat, LEASE_TTL_MS, Lease, Presence, now_ms};

fn temp_presence() -> (tempfile::TempDir, Presence) {
    let dir = tempfile::tempdir().expect("temp dir");
    let presence = Presence::new(dir.path().join("agent-presence"));
    (dir, presence)
}

fn lease(session: &str, project: &str, seen_at: u64) -> Lease {
    Lease {
        session: session.to_owned(),
        agent: "claude-code".to_owned(),
        project: PathBuf::from(project),
        cwd: PathBuf::from(project),
        pid: None,
        tty: Some("/dev/ttys001".to_owned()),
        started_at: seen_at,
        seen_at,
    }
}

#[test]
fn announcing_refreshes_a_session_and_keeps_when_it_started() {
    let (_dir, presence) = temp_presence();
    let first = presence
        .announce(lease("claude-code@/dev/ttys001", "/repo", 1_000))
        .expect("announce");
    let second = presence
        .announce(lease("claude-code@/dev/ttys001", "/repo", 5_000))
        .expect("announce again");

    assert_eq!(first.started_at, 1_000, "the first announce starts the lease");
    assert_eq!(
        second.started_at, 1_000,
        "a later announce keeps when the session started"
    );
    assert_eq!(second.seen_at, 5_000, "a later announce updates when it was seen");
    let leases = presence.leases(5_000);
    assert_eq!(leases.len(), 1, "one session leaves one lease");
    assert_eq!(leases[0].seen_at, 5_000, "the read lease is the refreshed one");
}

#[test]
fn sessions_with_alike_names_stay_apart() {
    let (_dir, presence) = temp_presence();
    presence
        .announce(lease("claude-code@/dev/ttys001", "/repo", 1_000))
        .expect("announce first");
    presence
        .announce(lease("claude-code@/dev/ttys002", "/repo", 2_000))
        .expect("announce second");

    assert_eq!(presence.leases(2_000).len(), 2, "both sessions are listed");
}

#[test]
fn leases_expire_and_prune_removes_them() {
    let (_dir, presence) = temp_presence();
    presence
        .announce(lease("session", "/repo", 1_000))
        .expect("announce");

    assert_eq!(
        presence.leases(1_000 + LEASE_TTL_MS).len(),
        1,
        "a lease is live through its ttl"
    );
    assert!(
        presence.leases(1_001 + LEASE_TTL_MS).is_empty(),
        "a lease past its ttl is not listed"
    );
    presence
        .prune(1_001 + LEASE_TTL_MS)
        .expect("prune expired lease");
    assert!(
        presence.leases(2_000).is_empty(),
        "a pruned lease doesn't come back"
    );
}

#[test]
fn a_lease_whose_process_exited_is_not_live() {
    let (_dir, presence) = temp_presence();
    let mut dead = lease("dead-session", "/repo", 1_000);
    dead.pid = Some(u32::MAX);
    presence.announce(dead).expect("announce");

    let mut alive = lease("alive-session", "/repo", 1_000);
    alive.pid = Some(process::id());
    presence.announce(alive).expect("announce");

    let sessions: Vec<String> = (presence.leases(1_000).into_iter())
        .map(|lease| lease.session)
        .collect();
    assert_eq!(sessions, vec!["alive-session"], "only the live process's lease is listed");
}

#[test]
fn leaving_withdraws_the_lease_and_its_acknowledgement() {
    let (_dir, presence) = temp_presence();
    presence
        .announce(lease("session", "/repo", 1_000))
        .expect("announce");
    let pid = process::id();
    presence.write_beat(&beat(pid, &["/repo"], 1_000)).expect("beat");
    presence.acknowledge("session", pid, 1_000).expect("ack");

    presence.leave("session").expect("leave");

    assert!(presence.leases(1_000).is_empty(), "the lease is gone");
    assert!(
        presence.acknowledgement("session", 1_000).is_none(),
        "its acknowledgement is gone too"
    );
}

#[test]
fn an_app_acknowledges_agents_and_tells_them_it_is_there() {
    let (_dir, presence) = temp_presence();
    let app_pid = process::id();
    let now = 10_000;
    presence
        .announce(lease("claude-code@/dev/ttys001", "/repo", now))
        .expect("announce");
    presence
        .write_beat(&beat(app_pid, &["/repo"], now))
        .expect("beat");

    let connected = presence
        .connected_app(std::path::Path::new("/repo"), now)
        .expect("the app has the project open");
    assert_eq!(connected.pid, app_pid, "the app's beat names its process");

    presence
        .acknowledge("claude-code@/dev/ttys001", app_pid, now)
        .expect("ack");
    let ack = presence
        .acknowledgement("claude-code@/dev/ttys001", now)
        .expect("the agent sees the acknowledgement");
    assert_eq!(ack.app_pid, app_pid, "the acknowledgement names the app");
}

#[test]
fn an_acknowledgement_needs_an_app_that_is_still_running() {
    let (_dir, presence) = temp_presence();
    let app_pid = process::id();
    presence
        .announce(lease("session", "/repo", 1_000))
        .expect("announce");
    presence
        .acknowledge("session", app_pid, 1_000)
        .expect("ack without a beat");

    assert!(
        presence.acknowledgement("session", 1_000).is_none(),
        "an ack with no app beat is not a connection"
    );

    presence
        .write_beat(&beat(app_pid, &["/repo"], 1_000))
        .expect("beat");
    assert!(
        presence.acknowledgement("session", 1_000).is_some(),
        "the ack connects once the app is beating"
    );
    assert!(
        presence
            .acknowledgement("session", 1_000 + APP_BEAT_STALE_MS + 1)
            .is_none(),
        "a quiet app no longer connects"
    );
}

#[test]
fn a_beat_with_a_dead_process_is_not_running() {
    let (_dir, presence) = temp_presence();
    let pid = process::id();
    presence
        .write_beat(&beat(pid, &["/repo"], 1_000))
        .expect("beat");
    presence.remove_beat(pid).expect("remove beat");
    assert!(
        presence.apps(1_000).is_empty(),
        "a removed beat is gone"
    );

    presence
        .write_beat(&beat(u32::MAX, &["/repo"], 1_000))
        .expect("dead beat");
    assert!(
        presence.apps(1_000).is_empty(),
        "a beat from a process that exited is ignored"
    );
}

#[test]
fn corrupt_files_are_skipped() {
    let (_dir, presence) = temp_presence();
    presence
        .announce(lease("session", "/repo", 1_000))
        .expect("announce");
    std::fs::create_dir_all(presence.root().join("leases")).expect("leases dir");
    std::fs::write(presence.root().join("leases/garbage.json"), "{not json")
        .expect("write garbage");

    assert_eq!(presence.leases(1_000).len(), 1, "the valid lease is still read");
}

fn beat(pid: u32, projects: &[&str], updated_at: u64) -> AppBeat {
    AppBeat {
        pid,
        projects: projects.iter().map(PathBuf::from).collect(),
        updated_at,
    }
}

#[test]
fn now_is_after_the_epoch() {
    assert!(now_ms() > 1_700_000_000_000, "the clock is wall time in ms");
}
