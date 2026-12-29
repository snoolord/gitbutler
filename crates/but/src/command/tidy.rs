//! `but tidy`: find and remove merged, empty and stale branches and leftover worktrees.

use std::fmt::Write as _;
use std::{
    path::Path,
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, bail};
use bstr::ByteSlice as _;
use but_api::commit::json::ChangesSource;
use but_ctx::Context;
use but_workspace::ui::PushStatus;
use nonempty::NonEmpty;
use serde::Serialize;

use crate::{
    args::{atoms::AllowMergedArg, tidy::Platform},
    tui::PickerOptions,
    utils::{
        Confirm, ConfirmDefault, OutputChannel, WriteWithUtils, merged_upstream::MergedUpstream,
        time::format_relative_time,
    },
};

mod classify;
use classify::{Candidate, Facts, Subject, classify};

/// The existing `but` operation that removes a candidate.
#[derive(Debug, Clone)]
enum Action {
    /// `but branch delete <name>`
    DeleteBranch(String),
    /// `but unapply <name>`
    Unapply(String),
    /// `but worktree remove [--force] <name>`
    RemoveWorktree { name: String, force: bool },
}

impl Action {
    fn args(&self) -> Vec<&str> {
        match self {
            Action::DeleteBranch(name) => vec!["branch", "delete", name],
            Action::Unapply(name) => vec!["unapply", name],
            Action::RemoveWorktree { name, force: true } => {
                vec!["worktree", "remove", "--force", name]
            }
            Action::RemoveWorktree { name, force: false } => vec!["worktree", "remove", name],
        }
    }
}

struct Item {
    candidate: Candidate,
    action: Action,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct JsonOutput<'a> {
    candidates: Vec<&'a Candidate>,
}

pub fn run(
    ctx: &mut Context,
    current_dir: &Path,
    platform: Platform,
    out: &mut OutputChannel,
) -> anyhow::Result<()> {
    let Platform {
        stale_days,
        dry_run,
    } = platform;
    let now = SystemTime::now();
    let now_secs = now.duration_since(UNIX_EPOCH)?.as_secs() as i64;
    let items = gather(ctx, now_secs, stale_days)?;

    if let Some(out) = out.for_json() {
        out.write_value(JsonOutput {
            candidates: items.iter().map(|item| &item.candidate).collect(),
        })?;
        return Ok(());
    }

    let interactive = !dry_run && !items.is_empty();
    let Some(mut inout) = interactive
        .then(|| out.prepare_for_terminal_input())
        .flatten()
    else {
        if let Some(out) = out.for_human() {
            write_table(out, &items, now)?;
            if items.is_empty() {
                writeln!(out, "Nothing to tidy.")?;
            } else if !dry_run {
                writeln!(out, "\nRun `but tidy` in a terminal to remove them.")?;
            }
        }
        return Ok(());
    };

    let rows: Vec<(String, usize)> = items
        .iter()
        .enumerate()
        .map(|(idx, item)| (row_label(&item.candidate, now), idx))
        .collect();
    let default_selected: Vec<usize> = items
        .iter()
        .enumerate()
        .filter(|(_, item)| item.candidate.safe)
        .map(|(idx, _)| idx)
        .collect();
    let rows = NonEmpty::from_vec(rows).context("BUG: candidates are not empty")?;
    let picks = crate::tui::run_picker(
        &mut inout,
        "Select what to remove (space toggles, enter applies, q cancels; safe items preselected)",
        &rows,
        PickerOptions {
            allow_multiple: true,
            default_selected,
            disabled: Vec::new(),
        },
    )?;
    let selected: Vec<usize> = picks
        .map(|picks| picks.into_iter().copied().collect())
        .unwrap_or_default();
    if selected.is_empty() {
        writeln!(inout, "Nothing selected.")?;
        return Ok(());
    }

    let (safe, risky): (Vec<usize>, Vec<usize>) = selected
        .into_iter()
        .partition(|idx| !items[*idx].candidate.needs_typed_confirmation());
    let mut to_apply = Vec::new();
    if !safe.is_empty() {
        let prompt = format!("Remove {} selected item(s)?", safe.len());
        if inout.confirm(prompt, ConfirmDefault::Yes)? == Confirm::Yes {
            to_apply.extend(safe);
        }
    }
    for idx in risky {
        let candidate = &items[idx].candidate;
        let answer = inout.prompt_single_line(format!(
            "'{}' has {}. Type its name to remove it, or leave empty to skip:",
            candidate.name, candidate.state
        ))?;
        if answer.as_deref().map(str::trim) == Some(candidate.name.as_str()) {
            to_apply.push(idx);
        } else {
            writeln!(inout, "Skipped {}.", candidate.name)?;
        }
    }
    if to_apply.is_empty() {
        writeln!(inout, "Nothing removed.")?;
        return Ok(());
    }

    let mut removed = 0;
    let mut failed = 0;
    for idx in to_apply {
        let item = &items[idx];
        match run_but(current_dir, &item.action.args()) {
            Ok(()) => {
                removed += 1;
                writeln!(
                    inout,
                    "Removed {} ({})",
                    item.candidate.name,
                    item.candidate.kind.label()
                )?;
            }
            Err(err) => {
                failed += 1;
                writeln!(inout, "Failed to remove {}: {err}", item.candidate.name)?;
            }
        }
    }
    writeln!(inout, "\nTidied {removed} item(s), {failed} failed.")?;
    if removed > 0 {
        writeln!(
            inout,
            "Run `but undo` to revert the last removal, or `but oplog` to restore an earlier state."
        )?;
    }
    Ok(())
}

/// Run an existing `but` command in this project so that it is recorded in the oplog.
fn run_but(current_dir: &Path, args: &[&str]) -> anyhow::Result<()> {
    let output = Command::new(std::env::current_exe()?)
        .arg("-C")
        .arg(current_dir)
        .args(args)
        .output()
        .context("failed to run `but`")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let message = if stderr.trim().is_empty() {
            stdout
        } else {
            stderr
        };
        bail!("{}", message.trim());
    }
    Ok(())
}

fn is_unpushed(status: &PushStatus) -> bool {
    matches!(
        status,
        PushStatus::UnpushedCommits
            | PushStatus::UnpushedCommitsRequiringForce
            | PushStatus::CompletelyUnpushed
    )
}

fn gather(ctx: &mut Context, now_secs: i64, stale_days: u32) -> anyhow::Result<Vec<Item>> {
    let head_info = but_api::legacy::workspace::head_info(ctx)?;
    let merged = {
        let repo = ctx.repo.get()?;
        MergedUpstream::new(
            &repo,
            &ctx.project_meta()?,
            &head_info,
            AllowMergedArg::default(),
        )
    };

    let dirty_stacks: Vec<_> = but_api::diff::changes_in_worktree(ctx, ChangesSource::Head, true)?
        .assignments
        .into_iter()
        .filter_map(|assignment| assignment.stack_id)
        .collect();

    let mut items = Vec::new();
    for stack in &head_info.stacks {
        let dirty = stack.id.is_some_and(|id| dirty_stacks.contains(&id));
        for segment in &stack.segments {
            let Some(ref_info) = &segment.ref_info else {
                continue;
            };
            let name = ref_info.ref_name.shorten().to_string();
            let empty = segment.commits.is_empty();
            let facts = Facts {
                subject: Subject::Branch,
                name: name.clone(),
                merged: merged.contains_segment(segment),
                gone: false,
                empty,
                dirty,
                unpushed: !empty && is_unpushed(&segment.push_status),
                last_activity_secs: segment
                    .commits
                    .first()
                    .map(|commit| commit.inner.committer.time.seconds),
            };
            if let Some(candidate) = classify(&facts, now_secs, stale_days) {
                let action = match candidate.kind {
                    classify::Kind::StaleBranch => Action::Unapply(name),
                    _ => Action::DeleteBranch(name),
                };
                items.push(Item { candidate, action });
            }
        }
    }

    let listing = {
        let guard = ctx.shared_worktree_access();
        but_api::worktrees::worktrees_list_with_perm(ctx, guard.read_permission())?
    };
    for worktree in listing.active {
        let name = worktree.name.to_str_lossy().into_owned();
        let Some(ref_name) = &worktree.ref_name else {
            continue;
        };
        let gone = ctx
            .repo
            .get()?
            .try_find_reference(ref_name.as_ref())?
            .is_none();
        let info = head_info
            .worktrees
            .iter()
            .find(|info| info.name == worktree.name);
        let merged_branch = info.is_some_and(|info| {
            info.segments
                .iter()
                .any(|segment| merged.contains_segment(segment))
                || (info.commits().next().is_none() && merged.contains_commit(info.head))
        });
        let unpushed = info.is_some_and(|info| {
            info.segments
                .iter()
                .any(|segment| !segment.commits.is_empty() && is_unpushed(&segment.push_status))
        });
        // If we cannot tell whether there are changes, assume there are.
        let dirty =
            but_api::diff::changes_in_worktree(ctx, ChangesSource::Worktree(name.clone()), false)
                .map(|changes| !changes.worktree_changes.changes.is_empty())
                .unwrap_or(true);
        let facts = Facts {
            subject: Subject::Worktree,
            name: name.clone(),
            merged: merged_branch,
            gone,
            empty: false,
            dirty,
            unpushed,
            last_activity_secs: worktree.updated_at_ms.map(|ms| ms / 1000),
        };
        if let Some(candidate) = classify(&facts, now_secs, stale_days) {
            let force = candidate.dirty;
            items.push(Item {
                candidate,
                action: Action::RemoveWorktree { name, force },
            });
        }
    }
    Ok(items)
}

fn activity(candidate: &Candidate, now: SystemTime) -> String {
    candidate
        .last_activity_secs
        .map_or_else(|| "-".to_owned(), |secs| format_relative_time(now, secs))
}

fn row_label(candidate: &Candidate, now: SystemTime) -> String {
    format!(
        "{:<9} {}  [{}]  {}  {}",
        candidate.kind.label(),
        candidate.name,
        candidate.state,
        activity(candidate, now),
        if candidate.safe { "safe" } else { "CAUTION" }
    )
}

fn write_table(
    out: &mut dyn WriteWithUtils,
    items: &[Item],
    now: SystemTime,
) -> anyhow::Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    let name_width = items
        .iter()
        .map(|item| item.candidate.name.chars().count())
        .max()
        .unwrap_or(0)
        .max("NAME".len());
    let state_width = items
        .iter()
        .map(|item| item.candidate.state.chars().count())
        .max()
        .unwrap_or(0)
        .max("STATE".len());
    writeln!(
        out,
        "{:<9} {:<name_width$} {:<state_width$} {:<12} SAFE",
        "KIND", "NAME", "STATE", "LAST ACTIVITY"
    )?;
    for item in items {
        let c = &item.candidate;
        writeln!(
            out,
            "{:<9} {:<name_width$} {:<state_width$} {:<12} {}",
            c.kind.label(),
            c.name,
            c.state,
            activity(c, now),
            if c.safe { "yes" } else { "no" }
        )?;
    }
    Ok(())
}
