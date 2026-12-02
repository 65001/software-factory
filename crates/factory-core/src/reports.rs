use crate::domain::{DataClass, Invariant, LanguageProfile, Rigor, Stage};
use crate::ids::{InvariantId, RequestId, RunnerId, TaskId, WorkId, WorkerId};
use crate::routing::{Provider, RoutePlan};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub path: PathBuf,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestRef {
    pub file: PathBuf,
    pub test_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemovedTest {
    pub test_name: String,
    pub file: PathBuf,
    pub reason: String,
    pub replaced_by: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Assumption {
    pub summary: String,
    pub adr_path: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DepEcosystem {
    Rust,
    Npm,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DepRequest {
    pub ecosystem: DepEcosystem,
    pub name: String,
    pub version_req: String,
    pub features: Vec<String>,
    pub reason: String,
    pub alternatives_considered: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DepDecision {
    AutoApproved,
    OwnerApproved,
    OwnerApprovedIgnoreAge,
    Rejected,
    Pending,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageAge {
    pub ecosystem: DepEcosystem,
    pub name: String,
    pub version: String,
    pub published_at: DateTime<Utc>,
    pub allowlisted: bool,
    pub ignore_age_approved: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DepAttestation {
    pub lockfile_path: PathBuf,
    pub lockfile_sha256: String,
    pub packages: Vec<PackageAge>,
    pub all_allowlisted: bool,
    pub any_ignore_age: bool,
    pub generated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildReport {
    pub goal: String,
    pub what_changed: Vec<Change>,
    pub why: String,
    pub invariant_tests: Vec<(InvariantId, TestRef)>,
    pub removed_tests: Vec<RemovedTest>,
    pub declared_routes: Vec<String>,
    pub assumptions: Vec<Assumption>,
    pub dependency_requests: Vec<DepRequest>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuildJob {
    pub work_id: WorkId,
    pub task_id: TaskId,
    pub attempt: u32,
    pub invocation: u32,
    pub route: RoutePlan,
    pub goal: String,
    pub invariants: Vec<Invariant>,
    pub expected_files: Vec<PathBuf>,
    pub instructions: String,
    pub workspace_volume: String,
    pub base_sha: String,
    pub profile: LanguageProfile,
    pub rigor: Rigor,
    pub data_class: DataClass,
    pub steer_feedback: Option<String>,
    pub previous_failure_report: Option<String>,
    pub resume_session_id: Option<String>,
    pub schema_repair_only: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Tier {
    Policy = 0,
    Static = 1,
    Build = 2,
    Tests = 3,
    SupplyChain = 4,
    Ui = 5,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Passed,
    Failed,
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckResult {
    pub tier: Tier,
    pub name: String,
    pub status: CheckStatus,
    pub summary: String,
    pub details: String,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SensitiveHit {
    pub rule: String,
    pub file: PathBuf,
    pub line: Option<u32>,
    pub snippet: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GamingSignal {
    pub kind: String,
    pub file: PathBuf,
    pub details: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerificationReport {
    pub passed: bool,
    pub checks: Vec<CheckResult>,
    pub sensitive_hits: Vec<SensitiveHit>,
    pub gaming_signals: Vec<GamingSignal>,
    pub failing_tests: Vec<FailingTest>,
    pub diff_coverage_ratio: Option<f32>,
    pub secret_in_head: bool,
    pub secret_in_history_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailingTest {
    pub test_id: String,
    pub file: PathBuf,
    pub touched_by_task: bool,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SteerPacket {
    pub summary: String,
    pub findings: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BaseFailureKind {
    Flaky,
    ConsistentlyBroken,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaseFailure {
    pub test_id: String,
    pub file: PathBuf,
    pub kind: BaseFailureKind,
    pub failures_out_of: (u32, u32),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IntegrityCase {
    pub report: VerificationReport,
    pub signals: Vec<GamingSignal>,
    pub removed_tests: Vec<RemovedTest>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum VerifyOutcome {
    Pass(VerificationReport),
    Steer {
        report: VerificationReport,
        packet: SteerPacket,
    },
    Fail(VerificationReport),
    Blocked(BaseFailure),
    Escalate(IntegrityCase),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SizeEstimate {
    pub files: Vec<PathBuf>,
    pub est_changed_lines: u32,
    pub packages_touched: u32,
    pub needs_new_dependency: bool,
    pub changes_schema_or_public_api: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "disposition", rename_all = "snake_case")]
pub enum NoteDisposition {
    Comment,
    FollowUp {
        title: String,
        body: String,
        estimate: SizeEstimate,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub file: Option<PathBuf>,
    pub line: Option<u32>,
    pub message: String,
    pub disposition: NoteDisposition,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fix {
    pub file: Option<PathBuf>,
    pub line: Option<u32>,
    pub invariant: Option<InvariantId>,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Defect {
    pub invariant: Option<InvariantId>,
    pub file: Option<PathBuf>,
    pub line: Option<u32>,
    pub description: String,
}

impl Defect {
    /// Per SPEC.md: every Reject defect must cite an invariant or a file and line.
    pub fn is_valid(&self) -> bool {
        self.invariant.is_some() || (self.file.is_some() && self.line.is_some())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum ReviewVerdict {
    Approve {
        notes: Vec<Note>,
    },
    RequestChanges {
        fixes: Vec<Fix>,
        notes: Vec<Note>,
    },
    Reject {
        defects: Vec<Defect>,
    },
}

impl ReviewVerdict {
    pub fn is_valid(&self) -> bool {
        match self {
            ReviewVerdict::Approve { .. } => true,
            ReviewVerdict::RequestChanges { fixes, .. } => !fixes.is_empty(),
            ReviewVerdict::Reject { defects } => {
                !defects.is_empty() && defects.iter().all(Defect::is_valid)
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum RunEvent {
    Started {
        runner_id: RunnerId,
    },
    Log {
        line: String,
    },
    QuotaUpdate {
        provider: Provider,
        remaining_fraction: f32,
        resets_at: Option<DateTime<Utc>>,
    },
    TokenUsage {
        input_tokens: u64,
        output_tokens: u64,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunOutcome {
    pub report: Option<BuildReport>,
    pub raw_output: String,
    pub session_id: Option<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub duration_ms: u64,
    pub head_sha: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskFailure {
    pub reason: String,
    pub timed_out: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InfraFailure {
    QuotaExhausted {
        provider: Provider,
        resets_at: Option<DateTime<Utc>>,
        message: String,
    },
    RateLimited {
        provider: Provider,
        retry_after_secs: Option<u64>,
        message: String,
    },
    CliCrash {
        exit_code: Option<i32>,
        stderr: String,
    },
    ContainerError {
        message: String,
    },
    NetworkError {
        message: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum RunError {
    Task(TaskFailure),
    Infra(InfraFailure),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cost {
    pub provider: Provider,
    pub station: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Update {
    pub idempotency_key: String,
    pub title: Option<String>,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    pub stage: Stage,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    pub reason: String,
    pub terminal: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetryPolicy {
    pub retry_after: Option<Duration>,
    pub counts_as_attempt: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lease {
    pub work_id: WorkId,
    pub worker_id: WorkerId,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Health {
    pub healthy: bool,
    pub version: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelfTestCheck {
    pub name: String,
    pub passed: bool,
    pub details: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelfTestReport {
    pub all_passed: bool,
    pub checks: Vec<SelfTestCheck>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingActionKind {
    Clarification,
    DependencyApproval,
    SensitiveApproval,
    BudgetResume,
    HumanReview,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperatorInboxItem {
    pub work_id: WorkId,
    pub stage: Stage,
    pub kind: PendingActionKind,
    pub request_id: Option<RequestId>,
    pub summary: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum OperatorAction {
    Reply {
        work_id: WorkId,
        message: String,
    },
    Approve {
        work_id: WorkId,
    },
    DepApprove {
        request_id: RequestId,
        allowlist: bool,
        ignore_age: bool,
    },
    DepReject {
        request_id: RequestId,
        reason: String,
    },
    Cancel {
        work_id: WorkId,
    },
    Resume {
        work_id: WorkId,
    },
}
