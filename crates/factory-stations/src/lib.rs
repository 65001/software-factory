pub mod coordinator;
pub mod state;

pub use coordinator::*;
pub use state::*;

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveTime;
    use factory_core::*;
    use factory_policy::{HostConfig, PolicyConfig};
    use std::path::PathBuf;

    #[test]
    fn inv_0040_steers_and_builder_invocations_are_strictly_bounded() {
        let policy = PolicyConfig::default();
        let mut st = AttemptState::new(1, Rigor::Standard);
        st.builder_invocations = 1; // initial build

        let dummy_report = VerificationReport {
            passed: false,
            checks: vec![],
            sensitive_hits: vec![],
            gaming_signals: vec![],
            failing_tests: vec![],
            diff_coverage_ratio: Some(0.5),
            secret_in_head: false,
            secret_in_history_only: false,
        };
        let steer_outcome = VerifyOutcome::Steer {
            report: dummy_report.clone(),
            packet: SteerPacket {
                summary: "clippy warning".into(),
                findings: vec![],
            },
        };

        // 3 steers allowed (invocations 2, 3, 4)
        for _ in 0..3 {
            assert!(matches!(
                on_verify_report(&mut st, &policy, &dummy_report, &steer_outcome),
                Transition::ContinueBuild { .. }
            ));
        }
        // 4th steer fails the attempt
        assert!(matches!(
            on_verify_report(&mut st, &policy, &dummy_report, &steer_outcome),
            Transition::AttemptFailed { .. }
        ));
    }

    #[test]
    fn inv_0041_secret_in_head_forces_fresh_retry_while_history_only_squashes() {
        let policy = PolicyConfig::default();
        let mut st = AttemptState::new(1, Rigor::Standard);
        st.builder_invocations = 1;
        st.steers_used = 3; // already exhausted

        let head_secret = VerificationReport {
            passed: false,
            checks: vec![],
            sensitive_hits: vec![],
            gaming_signals: vec![],
            failing_tests: vec![],
            diff_coverage_ratio: None,
            secret_in_head: true,
            secret_in_history_only: false,
        };
        assert_eq!(
            on_verify_report(
                &mut st,
                &policy,
                &head_secret,
                &VerifyOutcome::Fail(head_secret.clone())
            ),
            Transition::AttemptFailed {
                reason: "steers exhausted (3): secret detected in HEAD tree; remove it immediately"
                    .into(),
                next_retry_base: RetryBase::Fresh,
            }
        );

        let mut st2 = AttemptState::new(1, Rigor::Standard);
        let hist_secret = VerificationReport {
            secret_in_head: false,
            secret_in_history_only: true,
            ..head_secret
        };
        assert_eq!(
            on_verify_report(
                &mut st2,
                &policy,
                &hist_secret,
                &VerifyOutcome::Pass(hist_secret.clone())
            ),
            Transition::SquashHistoryAndReverify
        );
    }

    #[test]
    fn inv_0042_vibe_promotes_to_standard_on_sensitive_hit() {
        let policy = PolicyConfig::default();
        let mut st = AttemptState::new(1, Rigor::Vibe);
        let report = VerificationReport {
            passed: true,
            checks: vec![],
            sensitive_hits: vec![SensitiveHit {
                rule: "rust_unsafe".into(),
                file: PathBuf::from("src/lib.rs"),
                line: Some(12),
                snippet: Some("unsafe {}".into()),
            }],
            gaming_signals: vec![],
            failing_tests: vec![],
            diff_coverage_ratio: None,
            secret_in_head: false,
            secret_in_history_only: false,
        };
        assert_eq!(
            on_verify_report(
                &mut st,
                &policy,
                &report,
                &VerifyOutcome::Pass(report.clone())
            ),
            Transition::PromotedToStandardAndVerify
        );
        assert_eq!(st.rigor, Some(Rigor::Standard));
    }

    #[test]
    fn inv_0043_untouched_failing_test_checks_base_first() {
        let policy = PolicyConfig::default();
        let mut st = AttemptState::new(1, Rigor::Standard);
        st.builder_invocations = 1;

        // Passes on base -> regression steer!
        assert!(matches!(
            classify_untouched_test_on_base(&mut st, &policy, "test_tax", true, 0, 5, 0),
            Transition::ContinueBuild { .. }
        ));

        // Fails on base -> Blocked for base-fix work item (flaky: 2/5)
        assert_eq!(
            classify_untouched_test_on_base(&mut st, &policy, "test_flaky", false, 2, 5, 0),
            Transition::BlockForBaseFix {
                test_id: "test_flaky".into(),
                kind: BaseFailureKind::Flaky,
            }
        );

        // Daily base-fix circuit breaker -> NeedsHuman
        assert!(matches!(
            classify_untouched_test_on_base(&mut st, &policy, "test_flaky", false, 5, 5, 1),
            Transition::NeedsHuman { .. }
        ));
    }

    #[test]
    fn inv_0044_circuit_breakers_defer_daily_and_escalate_item_cap() {
        let mut host = HostConfig::default();
        host.budget.max_runs_per_day = 50;
        host.budget.quiet_hours = Some("23:00-07:00".into());
        let policy = PolicyConfig::default();

        // Quiet hours -> Defer
        assert!(matches!(
            check_circuit_breakers(
                &host,
                &policy,
                10,
                5,
                0,
                NaiveTime::from_hms_opt(23, 30, 0).unwrap()
            ),
            Some(Transition::Defer { .. })
        ));
        // Daily cap -> Defer
        assert!(matches!(
            check_circuit_breakers(
                &host,
                &policy,
                50,
                5,
                0,
                NaiveTime::from_hms_opt(12, 0, 0).unwrap()
            ),
            Some(Transition::Defer { .. })
        ));
        // Work item cap -> NeedsHuman
        assert!(matches!(
            check_circuit_breakers(
                &host,
                &policy,
                10,
                40,
                0,
                NaiveTime::from_hms_opt(12, 0, 0).unwrap()
            ),
            Some(Transition::NeedsHuman { .. })
        ));
        // Extra budget granted via resume -> Proceed (None)
        assert_eq!(
            check_circuit_breakers(
                &host,
                &policy,
                10,
                40,
                40,
                NaiveTime::from_hms_opt(12, 0, 0).unwrap()
            ),
            None
        );
    }

    #[test]
    fn inv_0045_semantic_conflict_and_post_merge_ci_rules() {
        assert!(matches!(
            on_task_to_feature_merge(false, true, false),
            Transition::RunConflictFix { .. }
        ));
        assert!(matches!(
            on_task_to_feature_merge(false, true, true),
            Transition::NeedsHuman { .. }
        ));
        assert_eq!(
            on_post_merge_ci_failure(true, false, true),
            PostMergeCiAction::RetryCiOnceAndNotify
        );
        assert_eq!(
            on_post_merge_ci_failure(false, false, true),
            PostMergeCiAction::OpenCleanRevertPrAndNeedsHuman
        );
        assert_eq!(
            on_post_merge_ci_failure(false, false, false),
            PostMergeCiAction::PageNeedsHumanOnly
        );
    }
}
