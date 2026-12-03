use crate::state::{Transition, check_circuit_breakers};
use anyhow::{Result, bail};
use chrono::{Local, Utc};
use factory_adapters::SqliteLedger;
use factory_core::{
    Complexity, DataClass, LanguageProfile, Outcome, PendingActionKind, RouteRequest, RouteResult,
    RouteRole, RunnerCaps, Stage, TaskClass, WorkId, WorkerId,
};
use factory_policy::{CapacityRouter, HostConfig, PolicyConfig};
use factory_traits::{
    IntakeAdapter, KeepAwake, Redactor, RoutingPolicy, Runner, Sandbox, Tracker, UsageMeter,
    WorkQueue,
};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast;
use tracing::{info, warn};

#[derive(Debug, Clone, serde::Serialize)]
pub struct LineEvent {
    pub work_id: WorkId,
    pub stage: Stage,
    pub message: String,
    pub timestamp: chrono::DateTime<Utc>,
}

pub struct Coordinator {
    pub host_cfg: HostConfig,
    pub default_policy: PolicyConfig,
    pub ledger: SqliteLedger,
    pub sandbox: Arc<dyn Sandbox>,
    pub router: CapacityRouter,
    pub runners: Vec<Arc<dyn Runner>>,
    pub intake_adapters: Vec<Arc<dyn IntakeAdapter>>,
    pub tracker: Option<Arc<dyn Tracker>>,
    pub keep_awake: Arc<dyn KeepAwake>,
    pub redactor: Arc<dyn Redactor>,
    pub events_tx: broadcast::Sender<LineEvent>,
}

impl Coordinator {
    pub fn runner_caps(&self) -> Vec<RunnerCaps> {
        self.runners.iter().map(|r| r.caps()).collect()
    }

    pub fn emit_event(&self, work_id: WorkId, stage: Stage, message: impl Into<String>) {
        let _ = self.events_tx.send(LineEvent {
            work_id,
            stage,
            message: message.into(),
            timestamp: Utc::now(),
        });
    }

    /// Runs the mandatory startup sequence from SPEC.md:
    /// 1. Startup reaper (ephemeral containers/networks/task volumes only)
    /// 2. Container sandbox self-test (refuse to start if any boundary check fails)
    /// 3. Startup reconciliation of open work items
    pub async fn startup_checks(&self) -> Result<()> {
        let reaped = self.sandbox.reap_orphans().await?;
        info!(reaped, "startup reaper finished");

        let report = self.sandbox.self_test().await?;
        if !report.all_passed {
            let failed: Vec<String> = report
                .checks
                .iter()
                .filter(|c| !c.passed)
                .map(|c| format!("{}: {}", c.name, c.details))
                .collect();
            bail!(
                "sandbox self-test failed; refusing to start coordinator: {}",
                failed.join("; ")
            );
        }
        info!("sandbox self-test passed");

        let open_items = self.ledger.list_work_items(200).await?;
        info!(
            open_count = open_items.len(),
            "startup reconciliation inspected open items"
        );
        Ok(())
    }

    /// Polls every configured Intake adapter and enqueues newly authorized items into SQLite.
    pub async fn poll_intake(&self) -> Result<usize> {
        let mut added = 0usize;
        for adapter in &self.intake_adapters {
            match adapter.poll_new_items().await {
                Ok(items) => {
                    for item in items {
                        if self.ledger.get_work_item(&item.id).await?.is_none() {
                            let id = self.ledger.enqueue(item).await?;
                            self.emit_event(
                                id,
                                Stage::Queued,
                                format!("enqueued by {}", adapter.name()),
                            );
                            added += 1;
                        }
                    }
                }
                Err(e) => {
                    warn!(adapter = adapter.name(), error = %e, "intake poll failed");
                }
            }
        }
        Ok(added)
    }

    /// Executes one deterministic scheduler tick:
    /// - checks global circuit breakers
    /// - claims the highest-priority work item (drain-first)
    /// - routes the next role and records the route decision in the ledger
    pub async fn tick_once(&self, worker: &WorkerId) -> Result<bool> {
        let Some(lease) = self.ledger.claim(worker, Duration::from_secs(300)).await? else {
            return Ok(false);
        };

        let Some(rec) = self.ledger.get_work_item(&lease.work_id).await? else {
            return Ok(false);
        };

        // Hold RAII KeepAwake guard only while work is actively running and host is on AC power.
        let _awake_guard = self.keep_awake.acquire("factory active tick")?;

        let runs_24h = self.ledger.runs_last_24h().await?;
        let runs_item = self.ledger.runs_for_work_item(&rec.item.id).await?;
        let local_now = Local::now().time();

        if let Some(breaker) = check_circuit_breakers(
            &self.host_cfg,
            &self.default_policy,
            runs_24h,
            runs_item,
            rec.extra_run_budget,
            local_now,
        ) {
            match breaker {
                Transition::Defer { reason } => {
                    info!(work_id = %rec.item.id, %reason, "circuit breaker deferred work");
                    self.ledger
                        .complete(
                            lease,
                            Outcome {
                                stage: rec.stage,
                                summary: reason,
                            },
                        )
                        .await?;
                    return Ok(true);
                }
                Transition::NeedsHuman { reason } => {
                    warn!(work_id = %rec.item.id, %reason, "work-item run cap tripped");
                    self.ledger
                        .enqueue_inbox_item(
                            &rec.item.id,
                            Stage::NeedsHuman,
                            PendingActionKind::BudgetResume,
                            None,
                            &reason,
                        )
                        .await?;
                    self.ledger
                        .complete(
                            lease,
                            Outcome {
                                stage: Stage::NeedsHuman,
                                summary: reason.clone(),
                            },
                        )
                        .await?;
                    self.emit_event(rec.item.id, Stage::NeedsHuman, reason);
                    return Ok(true);
                }
                _ => {}
            }
        }

        // Enforce PiiData public-repo guard before routing Build/Merge.
        if rec.item.data_class == DataClass::PiiData && !rec.item.target_repo.is_private {
            let msg = "PiiData item targets a public repo; refusing automatic push (kept local)";
            self.ledger
                .enqueue_inbox_item(
                    &rec.item.id,
                    Stage::NeedsHuman,
                    PendingActionKind::HumanReview,
                    None,
                    msg,
                )
                .await?;
            self.ledger
                .complete(
                    lease,
                    Outcome {
                        stage: Stage::NeedsHuman,
                        summary: msg.into(),
                    },
                )
                .await?;
            self.emit_event(rec.item.id, Stage::NeedsHuman, msg);
            return Ok(true);
        }

        // Route the next stage role deterministically and log the routing decision.
        let role = match rec.stage {
            Stage::Queued | Stage::Spec | Stage::Decompose => RouteRole::Planner,
            Stage::InReview => RouteRole::Reviewer {
                exclude: vec![],
                allow_fallback_overlap: false,
            },
            _ => RouteRole::Builder {
                attempt: 1,
                previous_builder: None,
            },
        };

        let route_req = RouteRequest {
            role,
            profile: LanguageProfile::Rust,
            complexity: Complexity::Normal,
            task_class: TaskClass::RustLib,
            data_class: rec.item.data_class,
            allowed_runners: None,
        };
        let snapshot = self.ledger.snapshot(Utc::now()).await?;
        let route_res = self
            .router
            .route(&route_req, &snapshot, &self.runner_caps());
        self.ledger
            .record_route_decision(&rec.item.id, None, &route_req, &route_res)
            .await?;

        match route_res {
            RouteResult::Assigned(plan) => {
                let next_stage = match rec.stage {
                    Stage::Queued => Stage::Spec,
                    Stage::Spec => Stage::Decompose,
                    Stage::Decompose => Stage::Building,
                    Stage::Building => Stage::Verifying,
                    Stage::Verifying => Stage::InReview,
                    Stage::InReview => Stage::Ready,
                    other => other,
                };
                self.ledger
                    .complete(
                        lease,
                        Outcome {
                            stage: next_stage,
                            summary: format!("routed to {} ({})", plan.runner_id, plan.reason),
                        },
                    )
                    .await?;
                if let Some(ref tracker) = self.tracker {
                    let _ = tracker.set_stage(&rec.item.id, next_stage).await;
                }
                self.emit_event(
                    rec.item.id,
                    next_stage,
                    format!("assigned to {}", plan.runner_id),
                );
            }
            RouteResult::Defer { reason, .. } => {
                self.ledger
                    .complete(
                        lease,
                        Outcome {
                            stage: rec.stage,
                            summary: reason,
                        },
                    )
                    .await?;
            }
            RouteResult::Block(q) => {
                self.ledger
                    .enqueue_inbox_item(
                        &rec.item.id,
                        Stage::NeedsHuman,
                        PendingActionKind::HumanReview,
                        None,
                        &q.prompt,
                    )
                    .await?;
                self.ledger
                    .complete(
                        lease,
                        Outcome {
                            stage: Stage::NeedsHuman,
                            summary: q.prompt.clone(),
                        },
                    )
                    .await?;
                self.emit_event(rec.item.id, Stage::NeedsHuman, q.prompt);
            }
        }

        Ok(true)
    }
}
