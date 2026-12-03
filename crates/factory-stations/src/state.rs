use chrono::NaiveTime;
use factory_core::{
    BaseFailure, BaseFailureKind, RetryBase, ReviewVerdict, Rigor, Stage, VerificationReport,
    VerifyOutcome,
};
use factory_policy::{HostConfig, PolicyConfig};
use serde::{Deserialize, Serialize};

/// Per-attempt counters enforcing SPEC.md failure accounting.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AttemptState {
    pub attempt: u32,
    pub steers_used: u32,
    pub builder_invocations: u32,
    pub request_changes_rounds: u32,
    pub invalid_reviews: u32,
    pub malformed_reports: u32,
    pub dep_rounds: u32,
    pub secret_tainted: bool,
    pub rigor: Option<Rigor>,
}

impl AttemptState {
    pub fn new(attempt: u32, rigor: Rigor) -> Self {
        Self {
            attempt,
            rigor: Some(rigor),
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Transition {
    ContinueBuild {
        steer_reason: Option<String>,
        schema_repair_only: bool,
    },
    RunVerify,
    SquashHistoryAndReverify,
    RunReview,
    RunIntegrityReview {
        fallback_to_human_if_no_third_provider: bool,
    },
    PauseAwaitingDependency,
    BlockForBaseFix {
        test_id: String,
        kind: BaseFailureKind,
    },
    AttemptFailed {
        reason: String,
        next_retry_base: RetryBase,
    },
    MergeToFeature,
    RunConflictFix {
        reason: String,
    },
    RunIntegrationFix {
        reason: String,
    },
    NeedsHuman {
        reason: String,
    },
    NeedsTriage {
        reason: String,
    },
    Defer {
        reason: String,
    },
    PromotedToStandardAndVerify,
}

/// Evaluates global (`max_runs_per_day`, `quiet_hours`) and per-work-item circuit breakers.
pub fn check_circuit_breakers(
    host: &HostConfig,
    policy: &PolicyConfig,
    runs_last_24h: u32,
    runs_for_item: u32,
    extra_item_budget: u32,
    local_time: NaiveTime,
) -> Option<Transition> {
    if host.is_in_quiet_hours(local_time) {
        return Some(Transition::Defer {
            reason: "inside host quiet_hours window".into(),
        });
    }
    if runs_last_24h >= host.budget.max_runs_per_day {
        return Some(Transition::Defer {
            reason: format!(
                "global daily run cap reached ({}/{})",
                runs_last_24h, host.budget.max_runs_per_day
            ),
        });
    }
    let item_limit = policy.budget.max_runs_per_work_item + extra_item_budget;
    if runs_for_item >= item_limit {
        return Some(Transition::NeedsHuman {
            reason: format!(
                "work-item run cap reached ({runs_for_item}/{item_limit}); use /factory resume to grant more budget"
            ),
        });
    }
    None
}

/// Handles malformed `BuildReport` when commits are otherwise valid:
/// 1 free schema-repair retry, 2nd malformed report counts as an attempt failure.
pub fn on_malformed_build_report(state: &mut AttemptState, policy: &PolicyConfig) -> Transition {
    state.malformed_reports += 1;
    if state.malformed_reports == 1 {
        Transition::ContinueBuild {
            steer_reason: Some(
                "BuildReport JSON was missing or malformed; return valid JSON".into(),
            ),
            schema_repair_only: true,
        }
    } else {
        Transition::AttemptFailed {
            reason: "malformed BuildReport after schema-repair retry".into(),
            next_retry_base: effective_retry_base(state, policy),
        }
    }
}

/// Handles a builder exiting cleanly with a `DepRequest`.
pub fn on_dep_request(state: &mut AttemptState, policy: &PolicyConfig) -> Transition {
    state.dep_rounds += 1;
    if state.dep_rounds > policy.deps.max_dep_rounds_per_task {
        Transition::NeedsHuman {
            reason: format!(
                "exceeded max_dep_rounds_per_task ({})",
                policy.deps.max_dep_rounds_per_task
            ),
        }
    } else {
        Transition::PauseAwaitingDependency
    }
}

/// Deterministic transition after Verify finishes on a task branch.
pub fn on_verify_report(
    state: &mut AttemptState,
    policy: &PolicyConfig,
    report: &VerificationReport,
    outcome: &VerifyOutcome,
) -> Transition {
    // 1. Vibe promotion: any sensitive hit promotes Vibe -> Standard immediately.
    if state.rigor == Some(Rigor::Vibe) && !report.sensitive_hits.is_empty() {
        state.rigor = Some(Rigor::Standard);
        return Transition::PromotedToStandardAndVerify;
    }

    // 2. Secrets in history vs HEAD (SPEC.md L306-L310).
    if report.secret_in_head {
        state.secret_tainted = true;
        return consume_steer_or_fail(
            state,
            policy,
            "secret detected in HEAD tree; remove it immediately",
        );
    }
    if report.secret_in_history_only {
        return Transition::SquashHistoryAndReverify;
    }

    // 3. Normal VerifyOutcome dispatch.
    match outcome {
        VerifyOutcome::Pass(_) => {
            if state.rigor == Some(Rigor::Vibe) {
                Transition::MergeToFeature
            } else {
                Transition::RunReview
            }
        }
        VerifyOutcome::Steer { packet, .. } => {
            consume_steer_or_fail(state, policy, &packet.summary)
        }
        VerifyOutcome::Fail(_) => Transition::AttemptFailed {
            reason: "verify failed".into(),
            next_retry_base: effective_retry_base(state, policy),
        },
        VerifyOutcome::Blocked(BaseFailure { test_id, kind, .. }) => Transition::BlockForBaseFix {
            test_id: test_id.clone(),
            kind: *kind,
        },
        VerifyOutcome::Escalate(_) => Transition::RunIntegrityReview {
            fallback_to_human_if_no_third_provider: true,
        },
    }
}

/// Evaluates an untouched failing test after running it on the base commit.
pub fn classify_untouched_test_on_base(
    state: &mut AttemptState,
    policy: &PolicyConfig,
    test_id: &str,
    passes_on_base: bool,
    base_rerun_failures: u32,
    base_rerun_total: u32,
    base_fixes_in_24h: u32,
) -> Transition {
    if passes_on_base {
        // Task caused a regression -> normal Verify steer.
        return consume_steer_or_fail(
            state,
            policy,
            &format!("regression in untouched test '{test_id}' (passes on base)"),
        );
    }

    if base_fixes_in_24h >= policy.verify.max_base_fix_tasks_per_test_per_day {
        return Transition::NeedsHuman {
            reason: format!(
                "base test '{test_id}' failed on base and already hit daily base-fix circuit breaker"
            ),
        };
    }

    let kind = if base_rerun_failures >= base_rerun_total {
        BaseFailureKind::ConsistentlyBroken
    } else {
        BaseFailureKind::Flaky
    };

    Transition::BlockForBaseFix {
        test_id: test_id.to_owned(),
        kind,
    }
}

/// Deterministic transition after Review returns a verdict (or invalid verdict).
pub fn on_review_verdict(
    state: &mut AttemptState,
    policy: &PolicyConfig,
    verdict: &ReviewVerdict,
) -> Transition {
    if !verdict.is_valid() {
        state.invalid_reviews += 1;
        if state.invalid_reviews > policy.review.max_invalid_reviews {
            return Transition::NeedsHuman {
                reason: format!(
                    "exceeded max_invalid_reviews ({})",
                    policy.review.max_invalid_reviews
                ),
            };
        }
        return Transition::RunReview;
    }

    match verdict {
        ReviewVerdict::Approve { .. } => Transition::MergeToFeature,
        ReviewVerdict::RequestChanges { fixes, .. } => {
            state.request_changes_rounds += 1;
            if state.request_changes_rounds > policy.review.max_request_changes_rounds {
                return Transition::AttemptFailed {
                    reason: format!(
                        "exceeded max_request_changes_rounds ({}); treated as Reject",
                        policy.review.max_request_changes_rounds
                    ),
                    next_retry_base: effective_retry_base(state, policy),
                };
            }
            if state.builder_invocations >= policy.verify.max_builder_invocations_per_attempt {
                return Transition::AttemptFailed {
                    reason: format!(
                        "exceeded max_builder_invocations_per_attempt ({})",
                        policy.verify.max_builder_invocations_per_attempt
                    ),
                    next_retry_base: effective_retry_base(state, policy),
                };
            }
            state.builder_invocations += 1;
            let summary = fixes
                .iter()
                .map(|f| f.description.as_str())
                .collect::<Vec<_>>()
                .join("; ");
            Transition::ContinueBuild {
                steer_reason: Some(summary),
                schema_repair_only: false,
            }
        }
        ReviewVerdict::Reject { defects } => {
            let summary = defects
                .iter()
                .map(|d| d.description.as_str())
                .collect::<Vec<_>>()
                .join("; ");
            Transition::AttemptFailed {
                reason: format!("reviewer rejected: {summary}"),
                next_retry_base: effective_retry_base(state, policy),
            }
        }
    }
}

/// Handles Task -> Feature merge outcome (both git conflict and semantic conflict where re-Verify fails).
pub fn on_task_to_feature_merge(
    git_conflict: bool,
    reverify_failed: bool,
    conflict_fix_already_ran: bool,
) -> Transition {
    if !git_conflict && !reverify_failed {
        return Transition::MergeToFeature;
    }
    if conflict_fix_already_ran {
        return Transition::NeedsHuman {
            reason: "ConflictFix pass failed; escalating to owner".into(),
        };
    }
    Transition::RunConflictFix {
        reason: if git_conflict {
            "git merge conflict merging feature into task".into()
        } else {
            "semantic conflict: clean merge failed re-Verify".into()
        },
    }
}

/// Handles Feature -> Default branch merge / feature Verify / feature Review.
pub fn on_feature_integration(
    conflict_or_failed: bool,
    integration_fix_already_ran: bool,
) -> Transition {
    if !conflict_or_failed {
        return Transition::MergeToFeature;
    }
    if integration_fix_already_ran {
        return Transition::NeedsHuman {
            reason: "IntegrationFix pass failed; keeping branches for owner".into(),
        };
    }
    Transition::RunIntegrationFix {
        reason: "feature-level merge conflict or Verify/Review failure".into(),
    }
}

/// Post-merge CI failure classifier per SPEC.md L388.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PostMergeCiAction {
    RetryCiOnceAndNotify,
    OpenCleanRevertPrAndNeedsHuman,
    PageNeedsHumanOnly,
}

pub fn on_post_merge_ci_failure(
    is_infra_or_timeout: bool,
    already_retried_ci: bool,
    revert_applies_cleanly: bool,
) -> PostMergeCiAction {
    if is_infra_or_timeout {
        if !already_retried_ci {
            PostMergeCiAction::RetryCiOnceAndNotify
        } else {
            PostMergeCiAction::PageNeedsHumanOnly
        }
    } else if revert_applies_cleanly {
        PostMergeCiAction::OpenCleanRevertPrAndNeedsHuman
    } else {
        PostMergeCiAction::PageNeedsHumanOnly
    }
}

/// Determines whether a task's total attempt failures should escalate to `NeedsHuman`.
pub fn next_stage_after_attempt_failure(attempts_failed: u32, policy: &PolicyConfig) -> Stage {
    if attempts_failed >= policy.retry.max_task_failures {
        Stage::NeedsHuman
    } else {
        Stage::Building
    }
}

fn consume_steer_or_fail(
    state: &mut AttemptState,
    policy: &PolicyConfig,
    reason: &str,
) -> Transition {
    if state.steers_used >= policy.verify.max_steers {
        return Transition::AttemptFailed {
            reason: format!("steers exhausted ({}): {reason}", policy.verify.max_steers),
            next_retry_base: effective_retry_base(state, policy),
        };
    }
    if state.builder_invocations >= policy.verify.max_builder_invocations_per_attempt {
        return Transition::AttemptFailed {
            reason: format!(
                "builder invocations exhausted ({}): {reason}",
                policy.verify.max_builder_invocations_per_attempt
            ),
            next_retry_base: effective_retry_base(state, policy),
        };
    }
    state.steers_used += 1;
    state.builder_invocations += 1;
    Transition::ContinueBuild {
        steer_reason: Some(reason.to_owned()),
        schema_repair_only: false,
    }
}

fn effective_retry_base(state: &AttemptState, policy: &PolicyConfig) -> RetryBase {
    // SPEC.md L230: if attempt 1 ended with a secret anywhere in its branch, attempt 2 is ALWAYS Fresh.
    if state.secret_tainted {
        RetryBase::Fresh
    } else {
        policy.retry.base
    }
}
