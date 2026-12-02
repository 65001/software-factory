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
        assert_eq!(key.html_marker(), "<!-- factory:key=wk-1:t-2:review:1:3 -->");
    }
}
