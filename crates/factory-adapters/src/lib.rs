pub mod github;
pub mod keepawake;
pub mod runners;
pub mod sqlite;

pub use github::*;
pub use keepawake::*;
pub use runners::*;
pub use sqlite::*;

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration as ChronoDuration, Utc};
    use factory_core::*;
    use factory_traits::{UsageMeter, WorkQueue};
    use std::time::Duration;

    #[tokio::test]
    async fn inv_0030_sqlite_queue_drain_first_priority_and_operator_actions() {
        let ledger = SqliteLedger::connect_in_memory().await.unwrap();

        let w1 = WorkItem {
            id: WorkId::new("wk-spec"),
            origin: Origin::Hermes {
                message_id: "m1".into(),
            },
            author: ActorId::new("owner"),
            target_repo: RepoRef::new("me", "repo", "main", true),
            goal: "Spec work".into(),
            body: "body".into(),
            data_class: DataClass::Public,
            rigor: Some(Rigor::Standard),
        };
        let w2 = WorkItem {
            id: WorkId::new("wk-review"),
            ..w1.clone()
        };

        ledger.enqueue(w1).await.unwrap();
        ledger.enqueue(w2).await.unwrap();
        ledger
            .set_stage(&WorkId::new("wk-review"), Stage::InReview)
            .await
            .unwrap();

        // Drain-first priority must claim `in-review` ahead of `queued`.
        let lease = ledger
            .claim(&WorkerId::new("broker"), Duration::from_secs(60))
            .await
            .unwrap()
            .expect("should claim work");
        assert_eq!(lease.work_id, WorkId::new("wk-review"));

        // Inbox + operator resume action
        ledger
            .enqueue_inbox_item(
                &WorkId::new("wk-spec"),
                Stage::NeedsHuman,
                PendingActionKind::BudgetResume,
                None,
                "Work item hit budget cap",
            )
            .await
            .unwrap();
        assert_eq!(ledger.list_inbox().await.unwrap().len(), 1);
        ledger
            .apply_operator_action(
                &OperatorAction::Resume {
                    work_id: WorkId::new("wk-spec"),
                },
                40,
            )
            .await
            .unwrap();
        assert!(ledger.list_inbox().await.unwrap().is_empty());
        let rec = ledger
            .get_work_item(&WorkId::new("wk-spec"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(rec.extra_run_budget, 40);
    }

    fn test_item(id: &str) -> WorkItem {
        WorkItem {
            id: WorkId::new(id),
            origin: Origin::Hermes {
                message_id: format!("m-{id}"),
            },
            author: ActorId::new("owner"),
            target_repo: RepoRef::new("me", "repo", "main", true),
            goal: "goal".into(),
            body: "body".into(),
            data_class: DataClass::Public,
            rigor: Some(Rigor::Standard),
        }
    }

    #[tokio::test]
    async fn inv_0060_run_counts_exclude_meter_and_cost_rows() {
        let ledger = SqliteLedger::connect_in_memory().await.unwrap();
        let wid = WorkId::new("wk-runs");
        ledger.enqueue(test_item("wk-runs")).await.unwrap();
        let run = |work: WorkId, outcome: &'static str| {
            let ledger = ledger.clone();
            async move {
                ledger
                    .record_run(
                        &work,
                        None,
                        "build",
                        "claude",
                        Provider::Anthropic,
                        1,
                        outcome,
                        10,
                        10,
                        1000,
                    )
                    .await
                    .unwrap()
            }
        };
        run(wid.clone(), "success").await;
        run(wid.clone(), "task_failure").await;
        run(wid.clone(), "cost").await;
        run(wid.clone(), "tokens").await;
        run(WorkId::new("meter"), "tokens").await;
        run(WorkId::new("meter"), "success").await;

        assert_eq!(ledger.runs_for_work_item(&wid).await.unwrap(), 2);
        assert_eq!(ledger.runs_last_24h().await.unwrap(), 2);
    }

    #[tokio::test]
    async fn inv_0061_release_keeps_stage_and_delays_claim_and_requeue_resets() {
        let ledger = SqliteLedger::connect_in_memory().await.unwrap();
        let wid = WorkId::new("wk-release");
        ledger.enqueue(test_item("wk-release")).await.unwrap();
        ledger.set_stage(&wid, Stage::Building).await.unwrap();

        let worker = WorkerId::new("w");
        let lease = ledger
            .claim(&worker, Duration::from_secs(60))
            .await
            .unwrap()
            .expect("claimable");
        ledger
            .release(
                lease,
                Stage::Building,
                Some(Utc::now() + ChronoDuration::minutes(10)),
                "pipeline not implemented",
            )
            .await
            .unwrap();

        let rec = ledger.get_work_item(&wid).await.unwrap().unwrap();
        assert_eq!(rec.stage, Stage::Building);
        // The retry delay hides it from claims.
        assert!(
            ledger
                .claim(&worker, Duration::from_secs(60))
                .await
                .unwrap()
                .is_none()
        );

        // Requeue resets the stage and clears the delay.
        assert!(ledger.requeue(&wid).await.unwrap());
        assert!(!ledger.requeue(&WorkId::new("nope")).await.unwrap());
        let rec = ledger.get_work_item(&wid).await.unwrap().unwrap();
        assert_eq!(rec.stage, Stage::Queued);
        let lease = ledger
            .claim(&worker, Duration::from_secs(60))
            .await
            .unwrap()
            .expect("claimable after requeue");
        assert_eq!(lease.work_id, wid);
    }

    #[tokio::test]
    async fn inv_0062_tracker_updates_use_their_own_idempotency_key() {
        let ledger = SqliteLedger::connect_in_memory().await.unwrap();
        assert!(!ledger.has_idempotency_key("w1:spec:1").await.unwrap());
        ledger.mark_idempotency_key("w1:spec:1").await.unwrap();
        assert!(ledger.has_idempotency_key("w1:spec:1").await.unwrap());
        // A later update for the same work item is not suppressed by the first one.
        assert!(!ledger.has_idempotency_key("w1:build:1").await.unwrap());

        let a = crate::github::comment_marker("w1:spec:1");
        let b = crate::github::comment_marker("w1:build:1");
        assert_ne!(a, b);
        assert!(a.starts_with("<!--") && a.ends_with("-->") && a.contains("w1:spec:1"));
    }

    #[tokio::test]
    async fn inv_0031_usage_meter_downgrades_stale_reports_to_estimated() {
        let ledger = SqliteLedger::connect_in_memory().await.unwrap();
        ledger
            .record_reported(
                Provider::Anthropic,
                0.75,
                Some(Utc::now() + ChronoDuration::hours(3)),
            )
            .await
            .unwrap();

        let fresh = ledger
            .reading_for(Provider::Anthropic, Utc::now())
            .await
            .unwrap();
        assert!(matches!(fresh.source, QuotaSource::Reported { .. }));
        assert!((fresh.remaining_fraction - 0.75).abs() < 0.01);

        let stale = ledger
            .reading_for(Provider::Anthropic, Utc::now() + ChronoDuration::minutes(6))
            .await
            .unwrap();
        assert_eq!(stale.source, QuotaSource::Estimated);
    }

    #[test]
    fn inv_0032_claude_stream_json_parses_rate_limit_and_report() {
        let stream = r#"
{"type":"system","session_id":"sess-42"}
{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","unifiedWindows":{"five_hour":{"utilization":0.35,"resetsAt":"2026-12-02T23:00:00Z"}}}}
{"type":"result","usage":{"input_tokens":1200,"output_tokens":450},"result":"```json\n{\"goal\":\"g\",\"what_changed\":[],\"why\":\"w\",\"invariant_tests\":[],\"removed_tests\":[],\"declared_routes\":[],\"assumptions\":[],\"dependency_requests\":[]}\n```"}
"#;
        let parsed = parse_claude_stream_json(stream);
        assert_eq!(parsed.session_id.as_deref(), Some("sess-42"));
        assert_eq!(parsed.input_tokens, 1200);
        assert_eq!(parsed.output_tokens, 450);
        let (rem, resets) = parsed.quota_remaining.expect("quota parsed");
        assert!((rem - 0.65).abs() < 0.01);
        assert!(resets.is_some());
        let report = extract_build_report(&parsed.final_result_text).expect("report parsed");
        assert_eq!(report.goal, "g");
    }

    #[test]
    fn inv_0052_copilot_jsonl_parses_session_usage_and_report() {
        let stream = r#"
{"type":"session.start","data":{"sessionId":"cp-77"}}
{"type":"user.message","data":{"content":"```json\n{\"goal\":\"from-prompt\",\"what_changed\":[],\"why\":\"w\",\"invariant_tests\":[],\"removed_tests\":[],\"declared_routes\":[],\"assumptions\":[],\"dependency_requests\":[]}\n```"}}
{"type":"assistant.message","data":{"content":"Working on it."}}
not json at all
{"type":"assistant.message","data":{"content":"```json\n{\"goal\":\"g\",\"what_changed\":[],\"why\":\"w\",\"invariant_tests\":[],\"removed_tests\":[],\"declared_routes\":[],\"assumptions\":[],\"dependency_requests\":[]}\n```"},"usage":{"inputTokens":900,"outputTokens":300}}
"#;
        let parsed = parse_copilot_jsonl(stream);
        assert_eq!(parsed.session_id.as_deref(), Some("cp-77"));
        assert_eq!(parsed.input_tokens, 900);
        assert_eq!(parsed.output_tokens, 300);
        assert!(!parsed.rate_limited);
        // The user prompt is skipped, so its report never wins.
        let report = parsed
            .texts
            .iter()
            .rev()
            .find_map(|t| extract_build_report(t))
            .expect("report parsed");
        assert_eq!(report.goal, "g");

        let limited =
            parse_copilot_jsonl(r#"{"type":"error","message":"Rate limit exceeded (429)"}"#);
        assert!(limited.rate_limited);
    }

    #[test]
    fn inv_0053_copilot_argv_and_model_family() {
        use factory_traits::Runner;
        let runner = CopilotRunner::new(
            "factory/copilot:v0.1",
            "claude-sonnet-x",
            vec![],
            None,
            None,
        );
        let argv = runner.argv("do it".into(), Some("cp-1"));
        assert_eq!(&argv[..3], &["copilot", "-p", "do it"]);
        for flag in [
            "--allow-all-tools",
            "--no-ask-user",
            "--no-auto-update",
            "--model=claude-sonnet-x",
            "--resume=cp-1",
        ] {
            assert!(argv.iter().any(|a| a == flag), "missing {flag}");
        }
        assert!(!argv.iter().any(|a| a == "--allow-all"
            || a == "--yolo"
            || a.starts_with("--allow-all-paths")
            || a.starts_with("--allow-all-urls")));
        assert_eq!(runner.caps().provider, Provider::GitHub);
        assert_eq!(runner.caps().model_family.as_deref(), Some("claude"));

        assert_eq!(model_family_for("gpt-5.5").as_deref(), Some("gpt"));
        assert_eq!(model_family_for("o4-mini").as_deref(), Some("gpt"));
        assert_eq!(model_family_for("Gemini-4-Pro").as_deref(), Some("gemini"));
        assert_eq!(model_family_for("auto"), None);
        assert_eq!(model_family_for("opus"), None);
    }
}
