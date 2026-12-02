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
        ledger.set_stage(&WorkId::new("wk-review"), Stage::InReview).await.unwrap();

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
        let rec = ledger.get_work_item(&WorkId::new("wk-spec")).await.unwrap().unwrap();
        assert_eq!(rec.extra_run_budget, 40);
    }

    #[tokio::test]
    async fn inv_0031_usage_meter_downgrades_stale_reports_to_estimated() {
        let ledger = SqliteLedger::connect_in_memory().await.unwrap();
        ledger
            .record_reported(Provider::Anthropic, 0.75, Some(Utc::now() + ChronoDuration::hours(3)))
            .await
            .unwrap();

        let fresh = ledger.reading_for(Provider::Anthropic, Utc::now()).await.unwrap();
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
}
