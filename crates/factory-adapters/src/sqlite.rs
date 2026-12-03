use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use factory_core::{
    ActorId, DataClass, DepDecision, Failure, Lease, OperatorAction, OperatorInboxItem, Origin,
    Outcome, PendingActionKind, Provider, QuotaReading, QuotaSource, RepoRef, RequestId,
    RetryPolicy, Rigor, RouteRequest, RouteResult, Stage, UsageSnapshot, WorkId, WorkItem,
    WorkerId,
};
use factory_traits::{UsageMeter, WorkQueue};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use sqlx::{Row, SqlitePool};
use std::collections::HashMap;
use std::path::Path;
use std::str::FromStr;
use std::sync::Mutex;
use std::time::Duration;

/// Filters `runs` to agent invocations: excludes usage-meter token rows (written
/// under `work_id = 'meter'`) and tracker cost rows, which would otherwise inflate
/// the circuit breakers' run counts.
const AGENT_RUNS_ONLY: &str = "work_id <> 'meter' AND outcome NOT IN ('tokens', 'cost')";

#[derive(Debug, Clone)]
pub struct WorkItemRecord {
    pub item: WorkItem,
    pub stage: Stage,
    pub extra_run_budget: u32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone)]
pub struct SqliteLedger {
    pool: SqlitePool,
}

impl SqliteLedger {
    pub async fn connect(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let url = format!("sqlite://{}", path.to_string_lossy().replace('\\', "/"));
        Self::connect_url(&url).await
    }

    pub async fn connect_in_memory() -> Result<Self> {
        Self::connect_url("sqlite::memory:").await
    }

    async fn connect_url(url: &str) -> Result<Self> {
        let opts = SqliteConnectOptions::from_str(url)?
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .foreign_keys(true)
            .busy_timeout(Duration::from_secs(10));

        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(opts)
            .await
            .with_context(|| format!("failed to open SQLite ledger at {url}"))?;

        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .context("failed to run SQLite migrations")?;

        Ok(Self { pool })
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    pub async fn get_work_item(&self, id: &WorkId) -> Result<Option<WorkItemRecord>> {
        let row = sqlx::query(
            "SELECT id, origin_json, author, repo_owner, repo_name, default_branch, repo_private,
                    goal, body, data_class, rigor, stage, extra_run_budget, created_at, updated_at
             FROM work_items WHERE id = ?",
        )
        .bind(id.as_str())
        .fetch_optional(&self.pool)
        .await?;

        row.map(Self::row_to_record).transpose()
    }

    pub async fn list_work_items(&self, limit: i64) -> Result<Vec<WorkItemRecord>> {
        let rows = sqlx::query(
            "SELECT id, origin_json, author, repo_owner, repo_name, default_branch, repo_private,
                    goal, body, data_class, rigor, stage, extra_run_budget, created_at, updated_at
             FROM work_items ORDER BY updated_at DESC LIMIT ?",
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter().map(Self::row_to_record).collect()
    }

    fn row_to_record(row: sqlx::sqlite::SqliteRow) -> Result<WorkItemRecord> {
        let id: String = row.try_get("id")?;
        let origin_json: String = row.try_get("origin_json")?;
        let author: String = row.try_get("author")?;
        let repo_owner: String = row.try_get("repo_owner")?;
        let repo_name: String = row.try_get("repo_name")?;
        let default_branch: String = row.try_get("default_branch")?;
        let repo_private: i64 = row.try_get("repo_private")?;
        let goal: String = row.try_get("goal")?;
        let body: String = row.try_get("body")?;
        let data_class_str: String = row.try_get("data_class")?;
        let rigor_str: Option<String> = row.try_get("rigor")?;
        let stage_str: String = row.try_get("stage")?;
        let extra_run_budget: i64 = row.try_get("extra_run_budget")?;
        let created_at_str: String = row.try_get("created_at")?;
        let updated_at_str: String = row.try_get("updated_at")?;

        let origin: Origin = serde_json::from_str(&origin_json)?;
        let data_class: DataClass = serde_json::from_str(&format!("\"{data_class_str}\""))?;
        let rigor: Option<Rigor> = match rigor_str {
            Some(s) => Some(serde_json::from_str(&format!("\"{s}\""))?),
            None => None,
        };
        let stage: Stage = serde_json::from_str(&format!("\"{stage_str}\""))?;

        Ok(WorkItemRecord {
            item: WorkItem {
                id: WorkId::new(id),
                origin,
                author: ActorId::new(author),
                target_repo: RepoRef::new(repo_owner, repo_name, default_branch, repo_private != 0),
                goal,
                body,
                data_class,
                rigor,
            },
            stage,
            extra_run_budget: extra_run_budget.max(0) as u32,
            created_at: DateTime::parse_from_rfc3339(&created_at_str)?.with_timezone(&Utc),
            updated_at: DateTime::parse_from_rfc3339(&updated_at_str)?.with_timezone(&Utc),
        })
    }

    pub async fn set_stage(&self, work_id: &WorkId, stage: Stage) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let stage_str = stage.as_label();
        let prio = stage.scheduling_priority() as i64;
        sqlx::query("UPDATE work_items SET stage = ?, priority = ?, updated_at = ? WHERE id = ?")
            .bind(stage_str)
            .bind(prio)
            .bind(&now)
            .bind(work_id.as_str())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn record_run(
        &self,
        work_id: &WorkId,
        task_id: Option<&str>,
        station: &str,
        runner_id: &str,
        provider: Provider,
        attempt: u32,
        outcome: &str,
        input_tokens: u64,
        output_tokens: u64,
        duration_ms: u64,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT INTO runs (work_id, task_id, station, runner_id, provider, attempt, outcome, input_tokens, output_tokens, duration_ms, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(work_id.as_str())
        .bind(task_id)
        .bind(station)
        .bind(runner_id)
        .bind(provider.as_str())
        .bind(attempt as i64)
        .bind(outcome)
        .bind(input_tokens as i64)
        .bind(output_tokens as i64)
        .bind(duration_ms as i64)
        .bind(&now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn runs_last_24h(&self) -> Result<u32> {
        let since = (Utc::now() - ChronoDuration::hours(24)).to_rfc3339();
        let row = sqlx::query(&format!(
            "SELECT COUNT(*) as cnt FROM runs WHERE created_at >= ? AND {AGENT_RUNS_ONLY}"
        ))
        .bind(&since)
        .fetch_one(&self.pool)
        .await?;
        let cnt: i64 = row.try_get("cnt")?;
        Ok(cnt.max(0) as u32)
    }

    pub async fn runs_for_work_item(&self, work_id: &WorkId) -> Result<u32> {
        let row = sqlx::query(&format!(
            "SELECT COUNT(*) as cnt FROM runs WHERE work_id = ? AND {AGENT_RUNS_ONLY}"
        ))
        .bind(work_id.as_str())
        .fetch_one(&self.pool)
        .await?;
        let cnt: i64 = row.try_get("cnt")?;
        Ok(cnt.max(0) as u32)
    }

    pub async fn record_route_decision(
        &self,
        work_id: &WorkId,
        task_id: Option<&str>,
        req: &RouteRequest,
        res: &RouteResult,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT INTO route_decisions (work_id, task_id, request_json, result_json, created_at)
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(work_id.as_str())
        .bind(task_id)
        .bind(serde_json::to_string(req)?)
        .bind(serde_json::to_string(res)?)
        .bind(&now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn enqueue_inbox_item(
        &self,
        work_id: &WorkId,
        stage: Stage,
        kind: PendingActionKind,
        request_id: Option<&RequestId>,
        summary: &str,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let kind_str = serde_json::to_string(&kind)?.trim_matches('"').to_owned();
        sqlx::query(
            "INSERT INTO inbox_items (work_id, stage, kind, request_id, summary, resolved, created_at)
             VALUES (?, ?, ?, ?, ?, 0, ?)",
        )
        .bind(work_id.as_str())
        .bind(stage.as_label())
        .bind(kind_str)
        .bind(request_id.map(RequestId::as_str))
        .bind(summary)
        .bind(&now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn list_inbox(&self) -> Result<Vec<OperatorInboxItem>> {
        let rows = sqlx::query(
            "SELECT work_id, stage, kind, request_id, summary, created_at
             FROM inbox_items WHERE resolved = 0 ORDER BY created_at ASC",
        )
        .fetch_all(&self.pool)
        .await?;

        let mut out = Vec::new();
        for row in rows {
            let work_id: String = row.try_get("work_id")?;
            let stage_str: String = row.try_get("stage")?;
            let kind_str: String = row.try_get("kind")?;
            let request_id: Option<String> = row.try_get("request_id")?;
            let summary: String = row.try_get("summary")?;
            let created_at_str: String = row.try_get("created_at")?;

            out.push(OperatorInboxItem {
                work_id: WorkId::new(work_id),
                stage: serde_json::from_str(&format!("\"{stage_str}\""))?,
                kind: serde_json::from_str(&format!("\"{kind_str}\""))?,
                request_id: request_id.map(RequestId::new),
                summary,
                created_at: DateTime::parse_from_rfc3339(&created_at_str)?.with_timezone(&Utc),
            });
        }
        Ok(out)
    }

    /// Applies a local operator command directly to SQLite (owner-only local channel).
    pub async fn apply_operator_action(
        &self,
        action: &OperatorAction,
        base_budget: u32,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let res_json = serde_json::to_string(action)?;
        match action {
            OperatorAction::Reply { work_id, .. } => {
                sqlx::query(
                    "UPDATE inbox_items SET resolved = 1, resolution_json = ?, resolved_at = ?
                     WHERE work_id = ? AND kind = 'clarification' AND resolved = 0",
                )
                .bind(&res_json)
                .bind(&now)
                .bind(work_id.as_str())
                .execute(&self.pool)
                .await?;
                self.set_stage(work_id, Stage::Spec).await?;
            }
            OperatorAction::Approve { work_id } => {
                sqlx::query(
                    "UPDATE inbox_items SET resolved = 1, resolution_json = ?, resolved_at = ?
                     WHERE work_id = ? AND resolved = 0",
                )
                .bind(&res_json)
                .bind(&now)
                .bind(work_id.as_str())
                .execute(&self.pool)
                .await?;
                self.set_stage(work_id, Stage::Ready).await?;
            }
            OperatorAction::DepApprove {
                request_id,
                allowlist,
                ignore_age,
            } => {
                let decision = if *ignore_age {
                    DepDecision::OwnerApprovedIgnoreAge
                } else {
                    DepDecision::OwnerApproved
                };
                let dec_str = serde_json::to_string(&decision)?
                    .trim_matches('"')
                    .to_owned();
                sqlx::query(
                    "UPDATE dep_requests SET decision = ?, allowlist_requested = ?, ignore_age = ?, updated_at = ?
                     WHERE request_id = ?",
                )
                .bind(dec_str)
                .bind(if *allowlist { 1i64 } else { 0i64 })
                .bind(if *ignore_age { 1i64 } else { 0i64 })
                .bind(&now)
                .bind(request_id.as_str())
                .execute(&self.pool)
                .await?;
                sqlx::query(
                    "UPDATE inbox_items SET resolved = 1, resolution_json = ?, resolved_at = ?
                     WHERE request_id = ? AND resolved = 0",
                )
                .bind(&res_json)
                .bind(&now)
                .bind(request_id.as_str())
                .execute(&self.pool)
                .await?;
            }
            OperatorAction::DepReject { request_id, reason } => {
                sqlx::query(
                    "UPDATE dep_requests SET decision = 'rejected', decision_reason = ?, updated_at = ?
                     WHERE request_id = ?",
                )
                .bind(reason)
                .bind(&now)
                .bind(request_id.as_str())
                .execute(&self.pool)
                .await?;
                sqlx::query(
                    "UPDATE inbox_items SET resolved = 1, resolution_json = ?, resolved_at = ?
                     WHERE request_id = ? AND resolved = 0",
                )
                .bind(&res_json)
                .bind(&now)
                .bind(request_id.as_str())
                .execute(&self.pool)
                .await?;
            }
            OperatorAction::Cancel { work_id } => {
                sqlx::query(
                    "UPDATE inbox_items SET resolved = 1, resolution_json = ?, resolved_at = ?
                     WHERE work_id = ? AND resolved = 0",
                )
                .bind(&res_json)
                .bind(&now)
                .bind(work_id.as_str())
                .execute(&self.pool)
                .await?;
                self.set_stage(work_id, Stage::Cancelled).await?;
            }
            OperatorAction::Resume { work_id } => {
                sqlx::query(
                    "UPDATE work_items SET extra_run_budget = extra_run_budget + ?, stage = 'queued', updated_at = ?
                     WHERE id = ?",
                )
                .bind(base_budget as i64)
                .bind(&now)
                .bind(work_id.as_str())
                .execute(&self.pool)
                .await?;
                sqlx::query(
                    "UPDATE inbox_items SET resolved = 1, resolution_json = ?, resolved_at = ?
                     WHERE work_id = ? AND resolved = 0",
                )
                .bind(&res_json)
                .bind(&now)
                .bind(work_id.as_str())
                .execute(&self.pool)
                .await?;
            }
        }
        Ok(())
    }

    /// True when `key` was already marked (the action it guards has been done).
    pub async fn has_idempotency_key(&self, key: &str) -> Result<bool> {
        let row = sqlx::query("SELECT 1 FROM idempotency_keys WHERE key = ?")
            .bind(key)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.is_some())
    }

    /// Releases a lease without advancing the item: keeps or sets `stage` and, when
    /// given, delays the next claim until `retry_after`. Used for infra retries and
    /// for steps that must wait, where `WorkQueue::fail` (which resets to `queued`)
    /// would lose pipeline position.
    pub async fn release(
        &self,
        lease: Lease,
        stage: Stage,
        retry_after: Option<DateTime<Utc>>,
        summary: &str,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE work_items
             SET stage = ?, priority = ?, claimed_by = NULL, lease_expires_at = NULL,
                 retry_after = ?, updated_at = ?
             WHERE id = ?",
        )
        .bind(stage.as_label())
        .bind(stage.scheduling_priority() as i64)
        .bind(retry_after.map(|t| t.to_rfc3339()))
        .bind(&now)
        .bind(lease.work_id.as_str())
        .execute(&self.pool)
        .await?;
        tracing::debug!(work_id = %lease.work_id, stage = stage.as_label(), summary, "released lease");
        Ok(())
    }

    /// Operator reset: puts a work item back to `queued` with no lease or retry delay
    /// and resolves its open inbox items. Returns false if the item doesn't exist.
    pub async fn requeue(&self, work_id: &WorkId) -> Result<bool> {
        let now = Utc::now().to_rfc3339();
        let stage = Stage::Queued;
        let res = sqlx::query(
            "UPDATE work_items
             SET stage = ?, priority = ?, claimed_by = NULL, lease_expires_at = NULL,
                 retry_after = NULL, updated_at = ?
             WHERE id = ?",
        )
        .bind(stage.as_label())
        .bind(stage.scheduling_priority() as i64)
        .bind(&now)
        .bind(work_id.as_str())
        .execute(&self.pool)
        .await?;
        if res.rows_affected() == 0 {
            return Ok(false);
        }
        sqlx::query(
            "UPDATE inbox_items SET resolved = 1, resolution_json = ?, resolved_at = ?
             WHERE work_id = ? AND resolved = 0",
        )
        .bind(r#"{"action":"requeue"}"#)
        .bind(&now)
        .bind(work_id.as_str())
        .execute(&self.pool)
        .await?;
        Ok(true)
    }

    pub async fn mark_idempotency_key(&self, key: &str) -> Result<bool> {
        let now = Utc::now().to_rfc3339();
        let res =
            sqlx::query("INSERT OR IGNORE INTO idempotency_keys (key, created_at) VALUES (?, ?)")
                .bind(key)
                .bind(&now)
                .execute(&self.pool)
                .await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn get_etag(&self, url: &str) -> Result<Option<String>> {
        let row = sqlx::query("SELECT etag FROM poll_etags WHERE url = ?")
            .bind(url)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.and_then(|r| r.try_get::<String, _>("etag").ok()))
    }

    pub async fn set_etag(&self, url: &str, etag: &str) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT INTO poll_etags (url, etag, updated_at) VALUES (?, ?, ?)
             ON CONFLICT(url) DO UPDATE SET etag = excluded.etag, updated_at = excluded.updated_at",
        )
        .bind(url)
        .bind(etag)
        .bind(&now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn base_fix_count_last_24h(&self, repo: &str, test_id: &str) -> Result<u32> {
        let since = (Utc::now() - ChronoDuration::hours(24)).to_rfc3339();
        let row = sqlx::query(
            "SELECT COUNT(*) as cnt FROM base_fix_history WHERE repo = ? AND test_id = ? AND created_at >= ?",
        )
        .bind(repo)
        .bind(test_id)
        .bind(&since)
        .fetch_one(&self.pool)
        .await?;
        let cnt: i64 = row.try_get("cnt")?;
        Ok(cnt.max(0) as u32)
    }

    pub async fn record_base_fix(
        &self,
        repo: &str,
        test_id: &str,
        base_fix_work_id: &WorkId,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT INTO base_fix_history (repo, test_id, base_fix_work_id, created_at) VALUES (?, ?, ?, ?)",
        )
        .bind(repo)
        .bind(test_id)
        .bind(base_fix_work_id.as_str())
        .bind(&now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

#[async_trait]
impl WorkQueue for SqliteLedger {
    async fn enqueue(&self, item: WorkItem) -> Result<WorkId> {
        let now = Utc::now().to_rfc3339();
        let origin_json = serde_json::to_string(&item.origin)?;
        let data_class_str = serde_json::to_string(&item.data_class)?
            .trim_matches('"')
            .to_owned();
        let rigor_str = match item.rigor {
            Some(r) => Some(serde_json::to_string(&r)?.trim_matches('"').to_owned()),
            None => None,
        };
        let stage = Stage::Queued;

        sqlx::query(
            "INSERT OR IGNORE INTO work_items
             (id, origin_json, author, repo_owner, repo_name, default_branch, repo_private,
              goal, body, data_class, rigor, stage, priority, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(item.id.as_str())
        .bind(origin_json)
        .bind(item.author.as_str())
        .bind(&item.target_repo.owner)
        .bind(&item.target_repo.name)
        .bind(&item.target_repo.default_branch)
        .bind(if item.target_repo.is_private {
            1i64
        } else {
            0i64
        })
        .bind(&item.goal)
        .bind(&item.body)
        .bind(data_class_str)
        .bind(rigor_str)
        .bind(stage.as_label())
        .bind(stage.scheduling_priority() as i64)
        .bind(&now)
        .bind(&now)
        .execute(&self.pool)
        .await?;

        Ok(item.id)
    }

    async fn claim(&self, worker: &WorkerId, lease: Duration) -> Result<Option<Lease>> {
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let expires = now + ChronoDuration::from_std(lease)?;
        let expires_str = expires.to_rfc3339();

        // Drain-first priority: higher `priority` (Merge > Review > Verify > Build > Decompose > Spec) first.
        let row = sqlx::query(
            "SELECT id FROM work_items
             WHERE stage IN ('queued', 'spec', 'decompose', 'building', 'verifying', 'in-review', 'merging', 'ready')
               AND (lease_expires_at IS NULL OR lease_expires_at <= ?)
               AND (retry_after IS NULL OR retry_after <= ?)
             ORDER BY priority DESC, created_at ASC
             LIMIT 1",
        )
        .bind(&now_str)
        .bind(&now_str)
        .fetch_optional(&self.pool)
        .await?;

        let Some(row) = row else {
            return Ok(None);
        };
        let work_id: String = row.try_get("id")?;

        let res = sqlx::query(
            "UPDATE work_items SET claimed_by = ?, lease_expires_at = ?, updated_at = ?
             WHERE id = ? AND (lease_expires_at IS NULL OR lease_expires_at <= ?)",
        )
        .bind(worker.as_str())
        .bind(&expires_str)
        .bind(&now_str)
        .bind(&work_id)
        .bind(&now_str)
        .execute(&self.pool)
        .await?;

        if res.rows_affected() == 0 {
            return Ok(None);
        }

        Ok(Some(Lease {
            work_id: WorkId::new(work_id),
            worker_id: worker.clone(),
            expires_at: expires,
        }))
    }

    async fn heartbeat(&self, lease: &Lease) -> Result<()> {
        let now = Utc::now();
        let expires = now + ChronoDuration::minutes(5);
        sqlx::query(
            "UPDATE work_items SET lease_expires_at = ?, updated_at = ?
             WHERE id = ? AND claimed_by = ?",
        )
        .bind(expires.to_rfc3339())
        .bind(now.to_rfc3339())
        .bind(lease.work_id.as_str())
        .bind(lease.worker_id.as_str())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn complete(&self, lease: Lease, outcome: Outcome) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE work_items
             SET stage = ?, priority = ?, claimed_by = NULL, lease_expires_at = NULL,
                 retry_after = NULL, updated_at = ?
             WHERE id = ?",
        )
        .bind(outcome.stage.as_label())
        .bind(outcome.stage.scheduling_priority() as i64)
        .bind(&now)
        .bind(lease.work_id.as_str())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn fail(&self, lease: Lease, err: Failure, retry: RetryPolicy) -> Result<()> {
        let now = Utc::now();
        let next_stage = if err.terminal {
            Stage::NeedsHuman
        } else {
            Stage::Queued
        };
        let retry_after = retry
            .retry_after
            .and_then(|d| ChronoDuration::from_std(d).ok())
            .map(|d| (now + d).to_rfc3339());

        sqlx::query(
            "UPDATE work_items
             SET stage = ?, priority = ?, claimed_by = NULL, lease_expires_at = NULL, retry_after = ?, updated_at = ?
             WHERE id = ?",
        )
        .bind(next_stage.as_label())
        .bind(next_stage.scheduling_priority() as i64)
        .bind(retry_after)
        .bind(now.to_rfc3339())
        .bind(lease.work_id.as_str())
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

#[async_trait]
impl UsageMeter for SqliteLedger {
    async fn snapshot(&self, now: DateTime<Utc>) -> Result<UsageSnapshot> {
        let mut readings = HashMap::new();
        for p in Provider::ALL {
            readings.insert(p, self.reading_for(p, now).await?);
        }
        Ok(UsageSnapshot {
            now,
            readings,
            p90_seconds: HashMap::new(),
        })
    }

    async fn record_reported(
        &self,
        provider: Provider,
        remaining_fraction: f32,
        resets_at: Option<DateTime<Utc>>,
    ) -> Result<()> {
        let now = Utc::now();
        let source = QuotaSource::Reported { at: now };
        let cooling_down = remaining_fraction <= 0.01;
        sqlx::query(
            "INSERT INTO usage_readings (provider, remaining_fraction, resets_at, source_json, cooling_down, updated_at)
             VALUES (?, ?, ?, ?, ?, ?)
             ON CONFLICT(provider) DO UPDATE SET
               remaining_fraction = excluded.remaining_fraction,
               resets_at = excluded.resets_at,
               source_json = excluded.source_json,
               cooling_down = excluded.cooling_down,
               updated_at = excluded.updated_at",
        )
        .bind(provider.as_str())
        .bind(remaining_fraction as f64)
        .bind(resets_at.map(|r| r.to_rfc3339()))
        .bind(serde_json::to_string(&source)?)
        .bind(if cooling_down { 1i64 } else { 0i64 })
        .bind(now.to_rfc3339())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn record_cooldown(
        &self,
        provider: Provider,
        resets_at: Option<DateTime<Utc>>,
    ) -> Result<()> {
        let now = Utc::now();
        let resets = resets_at.unwrap_or_else(|| now + ChronoDuration::minutes(30));
        sqlx::query(
            "INSERT INTO usage_readings (provider, remaining_fraction, resets_at, source_json, cooling_down, updated_at)
             VALUES (?, 0.0, ?, ?, 1, ?)
             ON CONFLICT(provider) DO UPDATE SET
               remaining_fraction = 0.0,
               resets_at = excluded.resets_at,
               source_json = excluded.source_json,
               cooling_down = 1,
               updated_at = excluded.updated_at",
        )
        .bind(provider.as_str())
        .bind(resets.to_rfc3339())
        .bind(serde_json::to_string(&QuotaSource::CooldownOnly)?)
        .bind(now.to_rfc3339())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn record_tokens(
        &self,
        provider: Provider,
        station: &str,
        input_tokens: u64,
        output_tokens: u64,
    ) -> Result<()> {
        self.record_run(
            &WorkId::new("meter"),
            None,
            station,
            provider.as_str(),
            provider,
            0,
            "tokens",
            input_tokens,
            output_tokens,
            0,
        )
        .await
    }

    async fn reading_for(&self, provider: Provider, now: DateTime<Utc>) -> Result<QuotaReading> {
        let row = sqlx::query(
            "SELECT remaining_fraction, resets_at, source_json, cooling_down
             FROM usage_readings WHERE provider = ?",
        )
        .bind(provider.as_str())
        .fetch_optional(&self.pool)
        .await?;

        let Some(row) = row else {
            return Ok(QuotaReading {
                provider,
                remaining_fraction: 1.0,
                resets_at: None,
                source: QuotaSource::Estimated,
                cooling_down: false,
            });
        };

        let rem: f64 = row.try_get("remaining_fraction")?;
        let resets_str: Option<String> = row.try_get("resets_at")?;
        let source_json: String = row.try_get("source_json")?;
        let cooling_flag: i64 = row.try_get("cooling_down")?;

        let resets_at = resets_str
            .and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
            .map(|dt| dt.with_timezone(&Utc));

        let mut source: QuotaSource = serde_json::from_str(&source_json)?;
        // SPEC.md L465: reported readings older than 5 minutes are downgraded to Estimated.
        if let QuotaSource::Reported { at } = source {
            if now.signed_duration_since(at) > ChronoDuration::minutes(5) {
                source = QuotaSource::Estimated;
            }
        }

        let still_cooling = cooling_flag != 0 && resets_at.map(|r| r > now).unwrap_or(true);

        Ok(QuotaReading {
            provider,
            remaining_fraction: if still_cooling { 0.0 } else { rem as f32 },
            resets_at,
            source,
            cooling_down: still_cooling,
        })
    }
}

/// In-memory WorkQueue backend for unit tests and dry runs.
#[derive(Default)]
pub struct InMemoryQueue {
    items: Mutex<Vec<(WorkItem, Stage)>>,
}

impl InMemoryQueue {
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl WorkQueue for InMemoryQueue {
    async fn enqueue(&self, item: WorkItem) -> Result<WorkId> {
        let id = item.id.clone();
        self.items.lock().unwrap().push((item, Stage::Queued));
        Ok(id)
    }

    async fn claim(&self, worker: &WorkerId, lease: Duration) -> Result<Option<Lease>> {
        let mut guard = self.items.lock().unwrap();
        if let Some((item, stage)) = guard.iter_mut().find(|(_, s)| *s == Stage::Queued) {
            *stage = Stage::Building;
            return Ok(Some(Lease {
                work_id: item.id.clone(),
                worker_id: worker.clone(),
                expires_at: Utc::now() + ChronoDuration::from_std(lease)?,
            }));
        }
        Ok(None)
    }

    async fn heartbeat(&self, _lease: &Lease) -> Result<()> {
        Ok(())
    }

    async fn complete(&self, lease: Lease, outcome: Outcome) -> Result<()> {
        let mut guard = self.items.lock().unwrap();
        if let Some((_, stage)) = guard.iter_mut().find(|(i, _)| i.id == lease.work_id) {
            *stage = outcome.stage;
        }
        Ok(())
    }

    async fn fail(&self, lease: Lease, err: Failure, _retry: RetryPolicy) -> Result<()> {
        let mut guard = self.items.lock().unwrap();
        if let Some((_, stage)) = guard.iter_mut().find(|(i, _)| i.id == lease.work_id) {
            *stage = if err.terminal {
                Stage::NeedsHuman
            } else {
                Stage::Queued
            };
        }
        Ok(())
    }
}
