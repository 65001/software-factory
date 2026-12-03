pub mod domain;
pub mod ids;
pub mod reports;
pub mod routing;

pub use domain::*;
pub use ids::*;
pub use reports::*;
pub use routing::*;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::path::PathBuf;

    fn sample_invariants() -> Vec<Invariant> {
        vec![
            Invariant {
                id: InvariantId::new("INV-0001"),
                description: "Parses valid config".into(),
                assumed: false,
            },
            Invariant {
                id: InvariantId::new("INV-0002"),
                description: "Rejects invalid config".into(),
                assumed: false,
            },
        ]
    }

    #[test]
    fn inv_0001_task_graph_validates_dag_and_ready_tasks() {
        let graph = TaskGraph {
            tasks: vec![
                Task {
                    id: TaskId::new("t1"),
                    title: "Core".into(),
                    invariants: vec![InvariantId::new("INV-0001")],
                    expected_files: vec![PathBuf::from("src/lib.rs")],
                    complexity: Complexity::Normal,
                    class: TaskClass::RustLib,
                    profile: LanguageProfile::Rust,
                },
                Task {
                    id: TaskId::new("t2"),
                    title: "Validation".into(),
                    invariants: vec![InvariantId::new("INV-0002")],
                    expected_files: vec![PathBuf::from("src/validate.rs")],
                    complexity: Complexity::Trivial,
                    class: TaskClass::RustLib,
                    profile: LanguageProfile::Rust,
                },
            ],
            edges: vec![(TaskId::new("t1"), TaskId::new("t2"))],
        };

        assert!(graph.validate(&sample_invariants(), 10).is_ok());

        let completed = HashSet::new();
        let in_flight = HashSet::new();
        let ready = graph.ready_tasks(&completed, &in_flight);
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].id, TaskId::new("t1"));
    }

    #[test]
    fn inv_0002_task_graph_rejects_cycles_and_orphans() {
        let cyclic = TaskGraph {
            tasks: vec![
                Task {
                    id: TaskId::new("t1"),
                    title: "A".into(),
                    invariants: vec![InvariantId::new("INV-0001")],
                    expected_files: vec![PathBuf::from("a.rs")],
                    complexity: Complexity::Normal,
                    class: TaskClass::RustLib,
                    profile: LanguageProfile::Rust,
                },
                Task {
                    id: TaskId::new("t2"),
                    title: "B".into(),
                    invariants: vec![InvariantId::new("INV-0002")],
                    expected_files: vec![PathBuf::from("b.rs")],
                    complexity: Complexity::Normal,
                    class: TaskClass::RustLib,
                    profile: LanguageProfile::Rust,
                },
            ],
            edges: vec![
                (TaskId::new("t1"), TaskId::new("t2")),
                (TaskId::new("t2"), TaskId::new("t1")),
            ],
        };
        assert_eq!(
            cyclic.validate(&sample_invariants(), 10),
            Err(TaskGraphError::CycleDetected)
        );

        let orphan = TaskGraph {
            tasks: vec![Task {
                id: TaskId::new("t1"),
                title: "A".into(),
                invariants: vec![InvariantId::new("INV-0001")],
                expected_files: vec![PathBuf::from("a.rs")],
                complexity: Complexity::Normal,
                class: TaskClass::RustLib,
                profile: LanguageProfile::Rust,
            }],
            edges: vec![],
        };
        assert_eq!(
            orphan.validate(&sample_invariants(), 10),
            Err(TaskGraphError::OrphanedInvariants(vec![InvariantId::new(
                "INV-0002"
            )]))
        );
    }

    #[test]
    fn inv_0003_reject_verdict_requires_invariant_or_file_and_line() {
        let invalid = ReviewVerdict::Reject {
            defects: vec![Defect {
                invariant: None,
                file: Some(PathBuf::from("src/lib.rs")),
                line: None,
                description: "Missing line".into(),
            }],
        };
        assert!(!invalid.is_valid());

        let valid_by_line = ReviewVerdict::Reject {
            defects: vec![Defect {
                invariant: None,
                file: Some(PathBuf::from("src/lib.rs")),
                line: Some(42),
                description: "Panics on empty input".into(),
            }],
        };
        assert!(valid_by_line.is_valid());

        let valid_by_inv = ReviewVerdict::Reject {
            defects: vec![Defect {
                invariant: Some(InvariantId::new("INV-0001")),
                file: None,
                line: None,
                description: "Does not satisfy INV-0001".into(),
            }],
        };
        assert!(valid_by_inv.is_valid());
    }

    #[test]
    fn inv_0004_idempotency_key_includes_task_and_seq() {
        let key = IdempotencyKey::new(
            WorkId::new("wk-1"),
            Some(TaskId::new("t-2")),
            "review",
            1,
            3,
        );
        assert_eq!(key.raw(), "wk-1:t-2:review:1:3");
        assert_eq!(
            key.html_marker(),
            "<!-- factory:key=wk-1:t-2:review:1:3 -->"
        );
    }

    fn caps(provider: Provider, family: Option<&str>) -> RunnerCaps {
        RunnerCaps {
            runner_id: RunnerId::new(provider.as_str()),
            provider,
            profiles: vec![LanguageProfile::Rust],
            is_local: provider == Provider::Local,
            model_family: family.map(str::to_owned),
            context_tokens: None,
            supports_images: false,
            supports_resume: false,
        }
    }

    #[test]
    fn inv_0051_copilot_independence_compares_model_families() {
        let claude = caps(Provider::Anthropic, Some("claude"));
        let codex = caps(Provider::OpenAi, Some("gpt"));
        let copilot_claude = caps(Provider::GitHub, Some("claude"));
        let copilot_gpt = caps(Provider::GitHub, Some("gpt"));
        let copilot_auto = caps(Provider::GitHub, None);

        // Single-vendor providers: unchanged rule.
        assert!(claude.is_independent_from(&codex));
        assert!(!claude.is_independent_from(&claude));
        // Copilot on either side: model family decides, in both directions.
        assert!(!copilot_claude.is_independent_from(&claude));
        assert!(!claude.is_independent_from(&copilot_claude));
        assert!(copilot_claude.is_independent_from(&codex));
        assert!(copilot_gpt.is_independent_from(&copilot_claude));
        assert!(!copilot_gpt.is_independent_from(&codex));
        // Unknown family is independent of nothing.
        assert!(!copilot_auto.is_independent_from(&claude));
        assert!(!codex.is_independent_from(&copilot_auto));
        // Local pairs keep their rule; Local vs single-vendor frontier stays independent.
        assert!(
            caps(Provider::Local, Some("qwen"))
                .is_independent_from(&caps(Provider::Local, Some("llama")))
        );
        assert!(caps(Provider::Local, None).is_independent_from(&claude));
        // Antigravity (Google) also serves Claude and GPT models: family decides there too.
        let agy_gemini = caps(Provider::Google, Some("gemini"));
        let agy_claude = caps(Provider::Google, Some("claude"));
        let agy_unknown = caps(Provider::Google, None);
        assert!(Provider::Google.is_multi_vendor());
        assert!(!Provider::Anthropic.is_multi_vendor());
        assert!(agy_gemini.is_independent_from(&claude));
        assert!(claude.is_independent_from(&agy_gemini));
        assert!(!agy_claude.is_independent_from(&claude));
        assert!(!claude.is_independent_from(&agy_claude));
        assert!(!agy_unknown.is_independent_from(&claude));
        assert!(!agy_gemini.is_independent_from(&caps(Provider::GitHub, Some("gemini"))));
        assert_eq!(
            serde_json::to_string(&Provider::GitHub).unwrap(),
            "\"github\""
        );
        assert_eq!(Provider::GitHub.auth_volume_name(), "factory-auth-github");
    }
}
