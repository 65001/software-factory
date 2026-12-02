pub mod sandbox;

pub use sandbox::*;

use anyhow::Result;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use factory_core::{
    BuildJob, CheckResult, Cost, DepAttestation, Failure, Health, Lease, Outcome, Provider,
    QuotaReading, RetryPolicy, RouteRequest, RouteResult, RunError, RunEvent, RunOutcome,
    RunnerCaps, RunnerId, SensitiveHit, Stage, Update, UsageSnapshot, WorkId, WorkItem, WorkerId,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::sync::mpsc;

#[async_trait]
pub trait WorkQueue: Send + Sync {
    async fn enqueue(&self, item: WorkItem) -> Result<WorkId>;
    async fn claim(&self, worker: &WorkerId, lease: Duration) -> Result<Option<Lease>>;
    async fn heartbeat(&self, lease: &Lease) -> Result<()>;
    async fn complete(&self, lease: Lease, outcome: Outcome) -> Result<()>;
    async fn fail(&self, lease: Lease, err: Failure, retry: RetryPolicy) -> Result<()>;
}

#[async_trait]
pub trait Tracker: Send + Sync {
    async fn set_stage(&self, id: &WorkId, stage: Stage) -> Result<()>;
    async fn post_update(&self, id: &WorkId, update: Update) -> Result<()>;
    async fn record_cost(&self, id: &WorkId, cost: Cost) -> Result<()>;
}

#[async_trait]
pub trait IntakeAdapter: Send + Sync {
    fn name(&self) -> &str;
    async fn poll_new_items(&self) -> Result<Vec<WorkItem>>;
}

#[async_trait]
pub trait Runner: Send + Sync {
    fn id(&self) -> RunnerId;
    fn provider(&self) -> Provider;
    fn caps(&self) -> RunnerCaps;
    async fn health(&self) -> Result<Health>;
    async fn run(
        &self,
        job: BuildJob,
        sandbox: &dyn Sandbox,
        events: mpsc::Sender<RunEvent>,
    ) -> Result<RunOutcome, RunError>;
}

#[async_trait]
pub trait Check: Send + Sync {
    fn name(&self) -> &str;
    async fn execute(&self, workspace_volume: &str, sandbox: &dyn Sandbox) -> Result<CheckResult>;
}

pub trait RoutingPolicy: Send + Sync {
    /// Pure: same inputs, same decision. Inputs are logged so any decision can be replayed.
    fn route(
        &self,
        req: &RouteRequest,
        usage: &UsageSnapshot,
        caps: &[RunnerCaps],
    ) -> RouteResult;
}

/// RAII guard that releases the OS keep-awake hold on Drop.
pub struct AwakeGuard {
    on_drop: Option<Box<dyn FnOnce() + Send>>,
}

impl AwakeGuard {
    pub fn new(on_drop: impl FnOnce() + Send + 'static) -> Self {
        Self {
            on_drop: Some(Box::new(on_drop)),
        }
    }
}

impl Drop for AwakeGuard {
    fn drop(&mut self) {
        if let Some(release) = self.on_drop.take() {
            release();
        }
    }
}

pub trait KeepAwake: Send + Sync {
    /// Returns `Ok(None)` on battery; holds awake while returned guard lives.
    fn acquire(&self, reason: &str) -> Result<Option<AwakeGuard>>;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedactionResult {
    pub redacted: String,
    pub hits_count: usize,
    pub recheck_passed: bool,
}

pub trait Redactor: Send + Sync {
    fn redact(&self, input: &str) -> RedactionResult;
    fn has_pii(&self, input: &str) -> bool;
}

#[async_trait]
pub trait UsageMeter: Send + Sync {
    async fn snapshot(&self, now: DateTime<Utc>) -> Result<UsageSnapshot>;
    async fn record_reported(
        &self,
        provider: Provider,
        remaining_fraction: f32,
        resets_at: Option<DateTime<Utc>>,
    ) -> Result<()>;
    async fn record_cooldown(
        &self,
        provider: Provider,
        resets_at: Option<DateTime<Utc>>,
    ) -> Result<()>;
    async fn record_tokens(
        &self,
        provider: Provider,
        station: &str,
        input_tokens: u64,
        output_tokens: u64,
    ) -> Result<()>;
    async fn reading_for(&self, provider: Provider, now: DateTime<Utc>) -> Result<QuotaReading>;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffFile {
    pub path: PathBuf,
    pub added_lines: Vec<(u32, String)>,
    pub removed_lines: Vec<(u32, String)>,
}

pub trait SensitiveDetector: Send + Sync {
    fn detect(
        &self,
        files: &[DiffFile],
        attestation: Option<&DepAttestation>,
        is_base_fix: bool,
        replaced_test_names: &[String],
    ) -> Vec<SensitiveHit>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretLocation {
    Head,
    HistoryOnly,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretFinding {
    pub rule: String,
    pub file: PathBuf,
    pub line: Option<u32>,
    pub location: SecretLocation,
}

pub trait SecretScanner: Send + Sync {
    fn scan_text(&self, file: &Path, content: &str, location: SecretLocation) -> Vec<SecretFinding>;
}
