//! Arguments for `tidy`.

/// Interactively clean up merged, empty and stale branches and leftover worktrees.
///
/// Lists applied branches that are merged upstream, empty branches, stale branches (no commits
/// newer than `--stale-days`), and linked worktrees whose branch is merged or gone. Select what
/// to remove with space, then press enter. Safe candidates are preselected.
///
/// Candidates with uncommitted or unpushed work are never marked safe, and removing them
/// requires typing their name to confirm.
///
/// Every action is performed with the regular `but` commands (`but branch delete`,
/// `but unapply`, `but worktree remove`), so `but undo` can revert it.
///
/// Without a terminal, or with `--dry-run`, the candidates are only printed.
#[derive(Debug, clap::Parser)]
#[cfg_attr(feature = "raw-clap-docs", clap(verbatim_doc_comment))]
pub struct Platform {
    /// Consider a branch stale if it has no commits newer than this many days.
    #[clap(long, default_value_t = 30, value_name = "DAYS")]
    pub stale_days: u32,
    /// Only print the candidates, without prompting or changing anything.
    #[clap(long)]
    pub dry_run: bool,
}
