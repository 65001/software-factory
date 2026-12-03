pub mod config;
pub mod deps;
pub mod followups;
pub mod pii;
pub mod router;
pub mod secrets;
pub mod sensitive;

pub use config::*;
pub use deps::*;
pub use followups::*;
pub use pii::*;
pub use router::*;
pub use secrets::*;
pub use sensitive::*;

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration as ChronoDuration, Utc};
    use factory_core::*;
    use factory_traits::{
        DiffFile, Redactor, RoutingPolicy, SecretLocation, SecretScanner, SensitiveDetector,
    };
    use semver::Version;
    use std::path::PathBuf;

    #[test]
    fn inv_0010_pii_redactor_masks_and_passes_recheck() {
        let redactor = DeterministicRedactor::new();
        let text = "Email alice@example.com, SSN 123-45-6789, IP 10.20.30.40";
        let res = redactor.redact(text);
        assert!(res.recheck_passed);
        assert_eq!(res.hits_count, 3);
        assert!(!res.redacted.contains("alice@example.com"));
        assert!(!res.redacted.contains("123-45-6789"));
        assert!(!res.redacted.contains("10.20.30.40"));
    }

    #[test]
    fn inv_0011_intake_classifier_fails_closed_on_pii() {
        let redactor = DeterministicRedactor::new();
        assert_eq!(
            classify_intake_data_class(
                &redactor,
                "Fix login",
                "Contact bob@corp.io",
                &[],
                false,
                None
            ),
            DataClass::PiiData
        );
        assert_eq!(
            classify_intake_data_class(
                &redactor,
                "Refactor CLI",
                "Add --json flag",
                &[],
                false,
                None
            ),
            DataClass::Public
        );
    }

    #[test]
    fn inv_0012_sensitive_detector_respects_allowlisted_attestation_and_test_deletions() {
        let det = DeterministicSensitiveDetector::new(&["src/auth/**".into()]).unwrap();
        let files = vec![
            DiffFile {
                path: PathBuf::from("Cargo.lock"),
                added_lines: vec![(1, "name = \"serde\"".into())],
                removed_lines: vec![],
            },
            DiffFile {
                path: PathBuf::from("src/lib.rs"),
                added_lines: vec![(10, "let _ = tokio::process::Command::new(\"ls\");".into())],
                removed_lines: vec![(5, "#[test]".into()), (6, "fn old_test() {}".into())],
            },
        ];

        let allowlisted_att = DepAttestation {
            lockfile_path: PathBuf::from("Cargo.lock"),
            lockfile_sha256: "abc".into(),
            packages: vec![],
            all_allowlisted: true,
            any_ignore_age: false,
            generated_at: Utc::now(),
        };

        // With allowlisted attestation + replaced_by, Cargo.lock and old_test are not sensitive,
        // but tokio::process::Command still is.
        let hits = det.detect(&files, Some(&allowlisted_att), false, &["old_test".into()]);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].rule, "exec_tokio_command");

        // In base-fix mode, even replaced test deletion is sensitive.
        let hits_base = det.detect(&files, Some(&allowlisted_att), true, &["old_test".into()]);
        assert!(hits_base.iter().any(|h| h.rule == "base_fix_test_deletion"));
    }

    #[test]
    fn inv_0013_router_enforces_independence_and_local_pii() {
        let host = HostConfig::from_toml(
            r#"
            [owners]
            github = [1]
            [[local.endpoints]]
            name = "pc"
            base_url = "http://gaming-pc.tailnet:1234/v1"
            [local.pii]
            planner = { endpoint = "pc", model = "qwen3-32b" }
            builder = { endpoint = "pc", model = "qwen3-32b" }
            reviewer = { endpoint = "pc", model = "llama3-70b" }
            min_context = 32000
            "#,
        )
        .unwrap();
        let policy = PolicyConfig::default();
        let router = CapacityRouter::from_configs(&host, &policy);

        let caps = vec![
            RunnerCaps {
                runner_id: RunnerId::new("claude"),
                provider: Provider::Anthropic,
                profiles: vec![LanguageProfile::Rust],
                is_local: false,
                model_family: None,
                context_tokens: Some(200_000),
                supports_images: true,
                supports_resume: true,
            },
            RunnerCaps {
                runner_id: RunnerId::new("codex"),
                provider: Provider::OpenAi,
                profiles: vec![LanguageProfile::Rust],
                is_local: false,
                model_family: None,
                context_tokens: Some(200_000),
                supports_images: true,
                supports_resume: false,
            },
            RunnerCaps {
                runner_id: RunnerId::new("local:pc:qwen3-32b"),
                provider: Provider::Local,
                profiles: vec![LanguageProfile::Rust],
                is_local: true,
                model_family: Some("qwen".into()),
                context_tokens: Some(64_000),
                supports_images: false,
                supports_resume: false,
            },
            RunnerCaps {
                runner_id: RunnerId::new("local:pc:llama3-70b"),
                provider: Provider::Local,
                profiles: vec![LanguageProfile::Rust],
                is_local: true,
                model_family: Some("llama".into()),
                context_tokens: Some(64_000),
                supports_images: false,
                supports_resume: false,
            },
        ];

        let mut usage = UsageSnapshot {
            now: Utc::now(),
            ..Default::default()
        };
        usage.readings.insert(
            Provider::Anthropic,
            QuotaReading {
                provider: Provider::Anthropic,
                remaining_fraction: 0.9,
                resets_at: Some(Utc::now() + ChronoDuration::hours(4)),
                source: QuotaSource::Reported { at: Utc::now() },
                cooling_down: false,
            },
        );
        usage.readings.insert(
            Provider::OpenAi,
            QuotaReading {
                provider: Provider::OpenAi,
                remaining_fraction: 0.5,
                resets_at: Some(Utc::now() + ChronoDuration::hours(4)),
                source: QuotaSource::Estimated,
                cooling_down: false,
            },
        );

        // Frontier builder picks Anthropic (0.9 > 0.5)
        let req_build = RouteRequest {
            role: RouteRole::Builder {
                attempt: 1,
                previous_builder: None,
            },
            profile: LanguageProfile::Rust,
            complexity: Complexity::Normal,
            task_class: TaskClass::RustLib,
            data_class: DataClass::Public,
            allowed_runners: None,
        };
        match router.route(&req_build, &usage, &caps) {
            RouteResult::Assigned(plan) => assert_eq!(plan.runner_id, RunnerId::new("claude")),
            other => panic!("expected Assigned, got {:?}", other),
        }

        // Reviewer excluding claude picks codex
        let req_rev = RouteRequest {
            role: RouteRole::Reviewer {
                exclude: vec![RunnerId::new("claude")],
                allow_fallback_overlap: false,
            },
            ..req_build.clone()
        };
        match router.route(&req_rev, &usage, &caps) {
            RouteResult::Assigned(plan) => assert_eq!(plan.runner_id, RunnerId::new("codex")),
            other => panic!("expected Assigned, got {:?}", other),
        }

        // PiiData reviewer uses local llama (independent model family from qwen)
        let req_pii_rev = RouteRequest {
            role: RouteRole::Reviewer {
                exclude: vec![RunnerId::new("local:pc:qwen3-32b")],
                allow_fallback_overlap: false,
            },
            data_class: DataClass::PiiData,
            ..req_build
        };
        match router.route(&req_pii_rev, &usage, &caps) {
            RouteResult::Assigned(plan) => {
                assert_eq!(plan.runner_id, RunnerId::new("local:pc:llama3-70b"))
            }
            other => panic!("expected local PII reviewer, got {:?}", other),
        }
    }

    #[test]
    fn inv_0063_router_ignores_unregistered_local_roles() {
        let host = HostConfig::from_toml(
            r#"
            [owners]
            github = [1]
            [[local.endpoints]]
            name = "lms"
            base_url = "http://localhost:1234/v1"
            [local.trivial]
            builder = { endpoint = "lms", model = "gemma" }
            reviewer = { endpoint = "lms", model = "nemotron" }
            min_context = 32768
            "#,
        )
        .unwrap();
        let mut router = CapacityRouter::from_configs(&host, &PolicyConfig::default());
        let caps = vec![RunnerCaps {
            runner_id: RunnerId::new("claude"),
            provider: Provider::Anthropic,
            profiles: vec![LanguageProfile::Rust],
            is_local: false,
            model_family: Some("claude".into()),
            context_tokens: Some(200_000),
            supports_images: true,
            supports_resume: true,
        }];
        let usage = UsageSnapshot {
            now: Utc::now(),
            ..Default::default()
        };
        let req = RouteRequest {
            role: RouteRole::Builder {
                attempt: 1,
                previous_builder: None,
            },
            profile: LanguageProfile::Rust,
            complexity: Complexity::Trivial,
            task_class: TaskClass::RustLib,
            data_class: DataClass::Public,
            allowed_runners: None,
        };

        // Configured but unregistered local roles block Trivial work...
        assert!(matches!(
            router.route(&req, &usage, &caps),
            RouteResult::Block(_)
        ));
        // ...until they are disabled, after which Trivial falls through to frontier.
        let dropped = router.disable_unavailable_local_roles(&caps);
        assert_eq!(dropped.len(), 2);
        assert!(router.local_trivial_builder.is_none());
        assert!(router.local_trivial_reviewer.is_none());
        match router.route(&req, &usage, &caps) {
            RouteResult::Assigned(plan) => assert_eq!(plan.runner_id, RunnerId::new("claude")),
            other => panic!("expected frontier fallback, got {other:?}"),
        }
        // Calling again is a no-op.
        assert!(router.disable_unavailable_local_roles(&caps).is_empty());
    }

    #[test]
    fn inv_0014_dep_policy_enforces_range_features_and_age() {
        let deps = DepsConfig::from_toml(
            r#"
            [policy]
            min_release_age = "72h"
            [rust]
            tokio = { version = "^1", features = ["rt-multi-thread", "macros"] }
            "#,
        )
        .unwrap();

        let ok_req = DepRequest {
            ecosystem: DepEcosystem::Rust,
            name: "tokio".into(),
            version_req: "^1".into(),
            features: vec!["macros".into()],
            reason: "async".into(),
            alternatives_considered: vec![],
        };
        assert!(matches!(
            evaluate_dep_request(&deps, &ok_req, &Version::new(1, 40, 0)).unwrap(),
            DepPolicyEvaluation::Allowlisted { .. }
        ));

        let bad_feat = DepRequest {
            features: vec!["full".into()],
            ..ok_req
        };
        assert!(matches!(
            evaluate_dep_request(&deps, &bad_feat, &Version::new(1, 40, 0)).unwrap(),
            DepPolicyEvaluation::RequiresHumanApproval { .. }
        ));
    }

    #[test]
    fn inv_0015_secret_scanner_detects_keys() {
        let scanner = RegexSecretScanner::new();
        let fake_key = format!("sk-ant-{}", "a".repeat(32));
        let hits = scanner.scan_text(
            &PathBuf::from("src/config.rs"),
            &format!("let k = \"{fake_key}\";"),
            SecretLocation::Head,
        );
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].rule, "anthropic_key");
    }
}
