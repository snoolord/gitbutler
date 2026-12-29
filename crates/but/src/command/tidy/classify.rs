//! Pure classification of tidy candidates, free of any repository access.

use serde::Serialize;

const SECONDS_PER_DAY: i64 = 86_400;

/// What a candidate is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Subject {
    /// An applied branch.
    Branch,
    /// A linked worktree.
    Worktree,
}

/// Why something is a candidate for cleanup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    /// The branch is fully merged upstream.
    MergedBranch,
    /// The branch has no commits.
    EmptyBranch,
    /// The branch has had no commits for a while.
    StaleBranch,
    /// The worktree's branch is merged upstream or gone.
    Worktree,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::MergedBranch => "merged",
            Kind::EmptyBranch => "empty",
            Kind::StaleBranch => "stale",
            Kind::Worktree => "worktree",
        }
    }
}

/// Plain facts about one branch or worktree.
#[derive(Debug, Clone)]
pub struct Facts {
    pub subject: Subject,
    pub name: String,
    /// The branch (of a worktree: its branch) landed in the target.
    pub merged: bool,
    /// A worktree whose branch no longer exists.
    pub gone: bool,
    /// The branch has no commits.
    pub empty: bool,
    /// There are uncommitted changes belonging to this branch or worktree.
    pub dirty: bool,
    /// There are commits that exist nowhere else.
    pub unpushed: bool,
    /// Seconds since the epoch of the newest commit or reflog activity.
    pub last_activity_secs: Option<i64>,
}

/// A classified cleanup candidate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    pub subject: Subject,
    pub kind: Kind,
    pub name: String,
    /// A short human description of the state.
    pub state: String,
    pub last_activity_secs: Option<i64>,
    pub dirty: bool,
    pub unpushed: bool,
    /// Removal cannot lose work.
    pub safe: bool,
}

impl Candidate {
    /// Whether the user must type the name to confirm removal.
    pub fn needs_typed_confirmation(&self) -> bool {
        !self.safe
    }
}

/// Classify `facts` as a cleanup candidate, or `None` if it should be left alone.
pub fn classify(facts: &Facts, now_secs: i64, stale_days: u32) -> Option<Candidate> {
    let (kind, mut state) = match facts.subject {
        Subject::Worktree => {
            let state = if facts.gone {
                "branch gone"
            } else if facts.merged {
                "branch merged"
            } else {
                return None;
            };
            (Kind::Worktree, state.to_owned())
        }
        Subject::Branch => {
            if facts.merged {
                (Kind::MergedBranch, "merged upstream".to_owned())
            } else if facts.empty {
                (Kind::EmptyBranch, "empty".to_owned())
            } else {
                let last = facts.last_activity_secs?;
                let age_days = now_secs.saturating_sub(last) / SECONDS_PER_DAY;
                if age_days < i64::from(stale_days) {
                    return None;
                }
                (Kind::StaleBranch, format!("no commits for {age_days}d"))
            }
        }
    };
    if facts.dirty {
        state.push_str(", uncommitted changes");
    }
    if facts.unpushed {
        state.push_str(", unpushed commits");
    }
    Some(Candidate {
        subject: facts.subject,
        kind,
        name: facts.name.clone(),
        state,
        last_activity_secs: facts.last_activity_secs,
        dirty: facts.dirty,
        unpushed: facts.unpushed,
        safe: !facts.dirty && !facts.unpushed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 100 * SECONDS_PER_DAY;

    fn branch() -> Facts {
        Facts {
            subject: Subject::Branch,
            name: "b".into(),
            merged: false,
            gone: false,
            empty: false,
            dirty: false,
            unpushed: false,
            last_activity_secs: Some(NOW - SECONDS_PER_DAY),
        }
    }

    #[test]
    fn merged_is_safe() {
        let c = classify(
            &Facts {
                merged: true,
                ..branch()
            },
            NOW,
            30,
        )
        .unwrap();
        assert_eq!(c.kind, Kind::MergedBranch);
        assert!(c.safe);
    }

    #[test]
    fn empty_is_safe() {
        let c = classify(
            &Facts {
                empty: true,
                last_activity_secs: None,
                ..branch()
            },
            NOW,
            30,
        )
        .unwrap();
        assert_eq!(c.kind, Kind::EmptyBranch);
        assert!(c.safe);
    }

    #[test]
    fn dirty_or_unpushed_is_not_safe() {
        for facts in [
            Facts {
                merged: true,
                dirty: true,
                ..branch()
            },
            Facts {
                empty: true,
                unpushed: true,
                ..branch()
            },
        ] {
            let c = classify(&facts, NOW, 30).unwrap();
            assert!(!c.safe);
            assert!(c.needs_typed_confirmation());
        }
    }

    #[test]
    fn stale_threshold() {
        let at = |days: i64| Facts {
            last_activity_secs: Some(NOW - days * SECONDS_PER_DAY),
            ..branch()
        };
        assert!(classify(&at(29), NOW, 30).is_none());
        assert_eq!(classify(&at(30), NOW, 30).unwrap().kind, Kind::StaleBranch);
        assert!(classify(&at(30), NOW, 31).is_none());
    }

    #[test]
    fn recent_branch_is_left_alone() {
        assert!(classify(&branch(), NOW, 30).is_none());
    }

    #[test]
    fn worktree_with_merged_or_gone_branch() {
        let wt = Facts {
            subject: Subject::Worktree,
            ..branch()
        };
        assert!(classify(&wt, NOW, 30).is_none());
        let merged = classify(
            &Facts {
                merged: true,
                ..wt.clone()
            },
            NOW,
            30,
        )
        .unwrap();
        assert_eq!(merged.kind, Kind::Worktree);
        assert!(merged.safe);
        let gone = classify(
            &Facts {
                gone: true,
                dirty: true,
                ..wt
            },
            NOW,
            30,
        )
        .unwrap();
        assert!(!gone.safe);
    }
}
