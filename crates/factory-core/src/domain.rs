use crate::ids::{ActorId, InvariantId, RepoRef, TaskId, WorkId};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Origin {
    GitHub {
        issue_number: u64,
        url: String,
    },
    Jira {
        issue_key: String,
        url: String,
    },
    SpecDoc {
        path: PathBuf,
    },
    Hermes {
        message_id: String,
    },
    FollowUp {
        parent: WorkId,
        depth: u32,
    },
    BaseFix {
        repo: String,
        test_id: String,
        blocked_work_id: WorkId,
    },
}

impl Origin {
    pub fn followup_depth(&self) -> u32 {
        match self {
            Origin::FollowUp { depth, .. } => *depth,
            _ => 0,
        }
    }

    pub fn is_base_fix(&self) -> bool {
        matches!(self, Origin::BaseFix { .. })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DataClass {
    Public,
    PiiHandling,
    PiiData,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rigor {
    Vibe,
    Standard,
    Strict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Stage {
    Queued,
    Spec,
    NeedsClarification,
    Decompose,
    NeedsTriage,
    Building,
    AwaitingDependency,
    Verifying,
    InReview,
    Merging,
    Ready,
    Done,
    Blocked,
    NeedsHuman,
    Cancelled,
}

impl Stage {
    pub fn as_label(&self) -> &'static str {
        match self {
            Stage::Queued => "queued",
            Stage::Spec => "spec",
            Stage::NeedsClarification => "needs-clarification",
            Stage::Decompose => "decompose",
            Stage::NeedsTriage => "needs-triage",
            Stage::Building => "building",
            Stage::AwaitingDependency => "awaiting-dependency",
            Stage::Verifying => "verifying",
            Stage::InReview => "in-review",
            Stage::Merging => "merging",
            Stage::Ready => "ready",
            Stage::Done => "done",
            Stage::Blocked => "blocked",
            Stage::NeedsHuman => "needs-human",
            Stage::Cancelled => "cancelled",
        }
    }

    /// Drain-first scheduling priority (higher number runs first):
    /// Merge and fix passes > Review > Verify > Build > Decompose > Spec.
    pub fn scheduling_priority(&self) -> u8 {
        match self {
            Stage::Merging | Stage::Ready => 60,
            Stage::InReview => 50,
            Stage::Verifying => 40,
            Stage::Building => 30,
            Stage::Decompose => 20,
            Stage::Spec | Stage::Queued => 10,
            _ => 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LanguageProfile {
    Rust,
    TypescriptVue,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkItem {
    pub id: WorkId,
    pub origin: Origin,
    pub author: ActorId,
    pub target_repo: RepoRef,
    pub goal: String,
    pub body: String,
    pub data_class: DataClass,
    pub rigor: Option<Rigor>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AmbiguityKind {
    Reversible,
    Blocking,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ambiguity {
    pub id: String,
    pub kind: AmbiguityKind,
    pub category: String,
    pub question: String,
    pub proposed_default: Option<String>,
    pub answer: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Invariant {
    pub id: InvariantId,
    pub description: String,
    pub assumed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Adr {
    pub number: u32,
    pub slug: String,
    pub title: String,
    pub decision: String,
    pub rationale: String,
}

impl Adr {
    pub fn filename(&self) -> String {
        format!("docs/decisions/{:04}-{}.md", self.number, self.slug)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvariantSet {
    pub work_id: WorkId,
    pub invariants: Vec<Invariant>,
    pub adrs: Vec<Adr>,
    pub ambiguities: Vec<Ambiguity>,
}

impl InvariantSet {
    pub fn open_blocking_ambiguities(&self) -> Vec<&Ambiguity> {
        self.ambiguities
            .iter()
            .filter(|a| a.kind == AmbiguityKind::Blocking && a.answer.is_none())
            .collect()
    }

    pub fn open_reversible_ambiguities(&self) -> Vec<&Ambiguity> {
        self.ambiguities
            .iter()
            .filter(|a| a.kind == AmbiguityKind::Reversible && a.answer.is_none())
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Complexity {
    Trivial,
    Normal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskClass {
    RustLib,
    RustCli,
    VueUi,
    Refactor,
    Bugfix,
    ConflictFix,
    IntegrationFix,
    BaseFix,
}

impl TaskClass {
    pub fn is_fix_pass(&self) -> bool {
        matches!(self, TaskClass::ConflictFix | TaskClass::IntegrationFix)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Task {
    pub id: TaskId,
    pub title: String,
    pub invariants: Vec<InvariantId>,
    pub expected_files: Vec<PathBuf>,
    pub complexity: Complexity,
    pub class: TaskClass,
    pub profile: LanguageProfile,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskGraph {
    pub tasks: Vec<Task>,
    /// Directed dependency edges: `(dependency, dependent)`
    pub edges: Vec<(TaskId, TaskId)>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum TaskGraphError {
    #[error("task graph is empty")]
    Empty,
    #[error("duplicate task id: {0}")]
    DuplicateTask(TaskId),
    #[error("edge references unknown task id: {0}")]
    UnknownEdgeTask(TaskId),
    #[error("self-dependency on task: {0}")]
    SelfLoop(TaskId),
    #[error("task graph contains a cycle")]
    CycleDetected,
    #[error("orphaned invariants not assigned to any task: {0:?}")]
    OrphanedInvariants(Vec<InvariantId>),
    #[error("task {0} has no invariants assigned")]
    TaskMissingInvariants(TaskId),
    #[error("task {0} has no expected files listed")]
    TaskMissingExpectedFiles(TaskId),
    #[error("task {0} exceeds max expected files ({1} > {2})")]
    TaskTooLarge(TaskId, usize, usize),
}

impl TaskGraph {
    /// Deterministic exit gate for Decompose:
    /// - non-empty, unique task IDs
    /// - acyclic (Kahn's algorithm)
    /// - every invariant in `invariant_set` assigned to at least one task
    /// - every task has >= 1 invariant, >= 1 expected file, and <= `max_files_per_task`
    pub fn validate(
        &self,
        invariants: &[Invariant],
        max_files_per_task: usize,
    ) -> Result<(), TaskGraphError> {
        if self.tasks.is_empty() {
            return Err(TaskGraphError::Empty);
        }

        let mut task_ids = HashSet::new();
        let mut covered_invariants = HashSet::new();
        for task in &self.tasks {
            if !task_ids.insert(task.id.clone()) {
                return Err(TaskGraphError::DuplicateTask(task.id.clone()));
            }
            if task.invariants.is_empty() {
                return Err(TaskGraphError::TaskMissingInvariants(task.id.clone()));
            }
            if task.expected_files.is_empty() {
                return Err(TaskGraphError::TaskMissingExpectedFiles(task.id.clone()));
            }
            if task.expected_files.len() > max_files_per_task {
                return Err(TaskGraphError::TaskTooLarge(
                    task.id.clone(),
                    task.expected_files.len(),
                    max_files_per_task,
                ));
            }
            for inv in &task.invariants {
                covered_invariants.insert(inv.clone());
            }
        }

        let mut indegree: HashMap<TaskId, usize> =
            self.tasks.iter().map(|t| (t.id.clone(), 0)).collect();
        let mut adj: HashMap<TaskId, Vec<TaskId>> = HashMap::new();

        for (dep, dependent) in &self.edges {
            if dep == dependent {
                return Err(TaskGraphError::SelfLoop(dep.clone()));
            }
            if !task_ids.contains(dep) {
                return Err(TaskGraphError::UnknownEdgeTask(dep.clone()));
            }
            if !task_ids.contains(dependent) {
                return Err(TaskGraphError::UnknownEdgeTask(dependent.clone()));
            }
            adj.entry(dep.clone()).or_default().push(dependent.clone());
            *indegree.entry(dependent.clone()).or_insert(0) += 1;
        }

        let mut queue: VecDeque<TaskId> = indegree
            .iter()
            .filter_map(|(id, &deg)| if deg == 0 { Some(id.clone()) } else { None })
            .collect();
        let mut visited = 0usize;
        while let Some(node) = queue.pop_front() {
            visited += 1;
            if let Some(neighbors) = adj.get(&node) {
                for next in neighbors {
                    if let Some(deg) = indegree.get_mut(next) {
                        *deg -= 1;
                        if *deg == 0 {
                            queue.push_back(next.clone());
                        }
                    }
                }
            }
        }
        if visited != self.tasks.len() {
            return Err(TaskGraphError::CycleDetected);
        }

        let orphaned: Vec<InvariantId> = invariants
            .iter()
            .filter(|inv| !covered_invariants.contains(&inv.id))
            .map(|inv| inv.id.clone())
            .collect();
        if !orphaned.is_empty() {
            return Err(TaskGraphError::OrphanedInvariants(orphaned));
        }

        Ok(())
    }

    /// Returns tasks whose dependencies are all in `completed` and that are not yet in `completed` or `in_flight`.
    pub fn ready_tasks(
        &self,
        completed: &HashSet<TaskId>,
        in_flight: &HashSet<TaskId>,
    ) -> Vec<&Task> {
        self.tasks
            .iter()
            .filter(|task| !completed.contains(&task.id) && !in_flight.contains(&task.id))
            .filter(|task| {
                self.edges
                    .iter()
                    .filter(|(_, dependent)| dependent == &task.id)
                    .all(|(dep, _)| completed.contains(dep))
            })
            .collect()
    }

    /// All unique expected files across the graph.
    pub fn all_expected_files(&self) -> Vec<PathBuf> {
        let mut seen = HashSet::new();
        let mut files = Vec::new();
        for task in &self.tasks {
            for f in &task.expected_files {
                if seen.insert(f.clone()) {
                    files.push(f.clone());
                }
            }
        }
        files
    }
}
