//! The item state machine (docs/FACTORY.md section 3).
//!
//! Pure: [`next`] takes a state and an event and returns the new state, so
//! every runner (desktop, CLI, cloud) moves items the same way.

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemState {
    Queued,
    Claimed,
    Context,
    Acting,
    Verifying,
    InReview,
    Merging,
    Shipped,
    NeedsYou,
    Closed,
}

impl ItemState {
    pub const ALL: [ItemState; 10] = [
        ItemState::Queued,
        ItemState::Claimed,
        ItemState::Context,
        ItemState::Acting,
        ItemState::Verifying,
        ItemState::InReview,
        ItemState::Merging,
        ItemState::Shipped,
        ItemState::NeedsYou,
        ItemState::Closed,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ItemState::Queued => "queued",
            ItemState::Claimed => "claimed",
            ItemState::Context => "context",
            ItemState::Acting => "acting",
            ItemState::Verifying => "verifying",
            ItemState::InReview => "in_review",
            ItemState::Merging => "merging",
            ItemState::Shipped => "shipped",
            ItemState::NeedsYou => "needs_you",
            ItemState::Closed => "closed",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        ItemState::ALL.into_iter().find(|st| st.as_str() == s)
    }

    /// A loop holds the item (claimed through verifying).
    pub fn is_running(self) -> bool {
        matches!(
            self,
            ItemState::Claimed | ItemState::Context | ItemState::Acting | ItemState::Verifying
        )
    }

    pub fn is_final(self) -> bool {
        matches!(self, ItemState::Shipped | ItemState::Closed)
    }
}

/// Something that happened to an item.
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum ItemEvent {
    /// A free loop took the item.
    Claim {
        by: String,
    },
    /// Branch and worktree exist; context is being built.
    BuildContext,
    /// The harness starts the first try.
    StartAct,
    /// The harness ended its turn.
    ActDone,
    /// Every command and criterion passed; the PR or MR is open.
    VerifyPassed {
        review_url: Option<String>,
    },
    /// A command or criterion failed. Retries while tries remain.
    VerifyFailed {
        reason: String,
    },
    /// The agent reviewer found something at or above `send_back_on`.
    /// Counts as a failed try.
    SendBack {
        reason: String,
    },
    /// A person approved.
    Approve {
        note: Option<String>,
        by: String,
    },
    /// A person asked for changes: the item goes back to the queue.
    RequestChanges {
        note: String,
        by: String,
    },
    /// A person rejected: closed, or back to the queue when `requeue`.
    Reject {
        note: Option<String>,
        by: String,
        requeue: bool,
    },
    MergeSucceeded,
    MergeFailed {
        reason: String,
    },
    /// Spend, time or tries ran out, or the loop was stuck twice.
    LimitHit {
        reason: String,
    },
    /// Another loop touched the same files: run again later.
    Conflict,
    /// The user sends a `needs_you` item back to the queue.
    Requeue,
    /// Closed at the source, or by the user.
    Close {
        reason: String,
    },
}

impl ItemEvent {
    pub fn name(&self) -> &'static str {
        match self {
            ItemEvent::Claim { .. } => "claim",
            ItemEvent::BuildContext => "build_context",
            ItemEvent::StartAct => "start_act",
            ItemEvent::ActDone => "act_done",
            ItemEvent::VerifyPassed { .. } => "verify_passed",
            ItemEvent::VerifyFailed { .. } => "verify_failed",
            ItemEvent::SendBack { .. } => "send_back",
            ItemEvent::Approve { .. } => "approve",
            ItemEvent::RequestChanges { .. } => "request_changes",
            ItemEvent::Reject { .. } => "reject",
            ItemEvent::MergeSucceeded => "merge_succeeded",
            ItemEvent::MergeFailed { .. } => "merge_failed",
            ItemEvent::LimitHit { .. } => "limit_hit",
            ItemEvent::Conflict => "conflict",
            ItemEvent::Requeue => "requeue",
            ItemEvent::Close { .. } => "close",
        }
    }
}

#[derive(Debug, Error, PartialEq)]
#[error("cannot {event} an item that is {state}")]
pub struct TransitionError {
    pub state: &'static str,
    pub event: &'static str,
}

/// The state after `event`, and the try count after it.
///
/// `tries` counts tries started; a retry starts a new one. `max_tries` is
/// `loops.max_tries`.
pub fn next(
    state: ItemState,
    tries: u32,
    max_tries: u32,
    event: &ItemEvent,
) -> Result<(ItemState, u32), TransitionError> {
    use ItemEvent as E;
    use ItemState as S;
    let retry = |tries: u32| {
        if tries < max_tries {
            (S::Acting, tries + 1)
        } else {
            (S::NeedsYou, tries)
        }
    };
    let out = match (state, event) {
        (S::Queued, E::Claim { .. }) => (S::Claimed, tries),
        (S::Claimed, E::BuildContext) => (S::Context, tries),
        (S::Context, E::StartAct) => (S::Acting, tries + 1),
        (S::Acting, E::ActDone) => (S::Verifying, tries),
        (S::Verifying, E::VerifyPassed { .. }) => (S::InReview, tries),
        (S::Verifying, E::VerifyFailed { .. }) => retry(tries),
        (S::InReview, E::SendBack { .. }) => retry(tries),
        (S::InReview, E::Approve { .. }) => (S::Merging, tries),
        (S::InReview, E::RequestChanges { .. }) => (S::Queued, 0),
        (S::InReview, E::Reject { requeue: true, .. }) => (S::Queued, 0),
        (S::InReview, E::Reject { requeue: false, .. }) => (S::Closed, tries),
        (S::Merging, E::MergeSucceeded) => (S::Shipped, tries),
        (S::Merging, E::MergeFailed { .. }) => (S::NeedsYou, tries),
        (s, E::LimitHit { .. }) if s.is_running() => (S::NeedsYou, tries),
        (s, E::Conflict) if s.is_running() => (S::Queued, 0),
        (S::NeedsYou, E::Requeue) => (S::Queued, 0),
        (s, E::Close { .. }) if !s.is_final() => (S::Closed, tries),
        (s, e) => {
            return Err(TransitionError {
                state: s.as_str(),
                event: e.name(),
            })
        }
    };
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ItemEvent as E;
    use ItemState as S;

    fn run(events: &[E], max: u32) -> Result<(S, u32), TransitionError> {
        events
            .iter()
            .try_fold((S::Queued, 0), |(s, t), e| next(s, t, max, e))
    }

    fn failed() -> E {
        E::VerifyFailed {
            reason: "tests".into(),
        }
    }

    #[test]
    fn happy_path_ships() {
        let path = [
            E::Claim {
                by: "loop-1".into(),
            },
            E::BuildContext,
            E::StartAct,
            E::ActDone,
            E::VerifyPassed { review_url: None },
            E::Approve {
                note: None,
                by: "you".into(),
            },
            E::MergeSucceeded,
        ];
        assert_eq!(run(&path, 3), Ok((S::Shipped, 1)));
    }

    #[test]
    fn failed_verify_retries_until_max_tries() {
        let start = [
            E::Claim { by: "l".into() },
            E::BuildContext,
            E::StartAct,
            E::ActDone,
        ];
        let mut ev = start.to_vec();
        ev.push(failed());
        assert_eq!(run(&ev, 3), Ok((S::Acting, 2)));
        ev.extend([E::ActDone, failed(), E::ActDone]);
        assert_eq!(run(&ev, 3), Ok((S::Verifying, 3)));
        ev.push(failed());
        assert_eq!(run(&ev, 3), Ok((S::NeedsYou, 3)));
        assert_eq!(
            run(&[start.as_slice(), &[failed()]].concat(), 1),
            Ok((S::NeedsYou, 1))
        );
    }

    #[test]
    fn agent_send_back_counts_as_a_try() {
        assert_eq!(
            next(
                S::InReview,
                1,
                3,
                &E::SendBack {
                    reason: "critical".into()
                }
            ),
            Ok((S::Acting, 2))
        );
        assert_eq!(
            next(
                S::InReview,
                3,
                3,
                &E::SendBack {
                    reason: "critical".into()
                }
            ),
            Ok((S::NeedsYou, 3))
        );
    }

    #[test]
    fn human_decisions() {
        let changes = E::RequestChanges {
            note: "n".into(),
            by: "you".into(),
        };
        assert_eq!(next(S::InReview, 2, 3, &changes), Ok((S::Queued, 0)));
        let reject = |requeue| E::Reject {
            note: None,
            by: "you".into(),
            requeue,
        };
        assert_eq!(next(S::InReview, 2, 3, &reject(true)), Ok((S::Queued, 0)));
        assert_eq!(next(S::InReview, 2, 3, &reject(false)), Ok((S::Closed, 2)));
        assert_eq!(
            next(
                S::Merging,
                1,
                3,
                &E::MergeFailed {
                    reason: "conflict".into()
                }
            ),
            Ok((S::NeedsYou, 1))
        );
        assert_eq!(next(S::NeedsYou, 3, 3, &E::Requeue), Ok((S::Queued, 0)));
    }

    #[test]
    fn limits_and_conflicts_only_while_running() {
        for s in [S::Claimed, S::Context, S::Acting, S::Verifying] {
            assert_eq!(
                next(
                    s,
                    1,
                    3,
                    &E::LimitHit {
                        reason: "budget".into()
                    }
                ),
                Ok((S::NeedsYou, 1))
            );
            assert_eq!(next(s, 1, 3, &E::Conflict), Ok((S::Queued, 0)));
        }
        assert!(next(S::InReview, 1, 3, &E::LimitHit { reason: "x".into() }).is_err());
        assert!(next(S::Queued, 0, 3, &E::Conflict).is_err());
    }

    #[test]
    fn decisions_need_review_and_final_states_stay_final() {
        assert_eq!(
            next(
                S::Acting,
                1,
                3,
                &E::Approve {
                    note: None,
                    by: "x".into()
                }
            ),
            Err(TransitionError {
                state: "acting",
                event: "approve"
            })
        );
        for s in [S::Shipped, S::Closed] {
            for e in [
                E::Close { reason: "x".into() },
                E::Requeue,
                E::Claim { by: "l".into() },
            ] {
                assert!(next(s, 1, 3, &e).is_err());
            }
        }
        assert_eq!(
            next(
                S::InReview,
                1,
                3,
                &E::Close {
                    reason: "closed in Jira".into()
                }
            ),
            Ok((S::Closed, 1))
        );
    }

    #[test]
    fn state_names_round_trip() {
        for s in ItemState::ALL {
            assert_eq!(ItemState::parse(s.as_str()), Some(s));
            assert_eq!(
                serde_json::to_value(s).unwrap(),
                serde_json::json!(s.as_str())
            );
        }
    }
}
