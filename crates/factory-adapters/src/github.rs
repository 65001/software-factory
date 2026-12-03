use crate::sqlite::SqliteLedger;
use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use factory_core::{
    ActorId, Cost, DataClass, Origin, RepoRef, Rigor, Stage, Update, WorkId, WorkItem,
};
use factory_policy::{GitHubAppConfig, HostConfig, classify_intake_data_class};
use factory_traits::{IntakeAdapter, Redactor, Tracker};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use reqwest::header::{ACCEPT, AUTHORIZATION, ETAG, IF_NONE_MATCH, USER_AGENT};
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::Mutex;
use tracing::{debug, info, warn};

#[derive(Debug, Serialize)]
struct AppJwtClaims {
    iat: i64,
    exp: i64,
    iss: String,
}

#[derive(Debug, Clone)]
struct CachedToken {
    token: String,
    expires_at: DateTime<Utc>,
}

/// Least-privilege GitHub App client per SPEC.md L391:
/// Permissions: contents(rw), pull_requests(rw), issues(rw), actions(rw), checks(r), metadata(r).
/// Deliberately omits `workflows: write`.
pub struct GitHubAppClient {
    http: Client,
    cfg: GitHubAppConfig,
    pem_bytes: Vec<u8>,
    token_cache: Mutex<Option<CachedToken>>,
}

impl GitHubAppClient {
    pub fn from_config(cfg: GitHubAppConfig) -> Result<Self> {
        let pem_bytes = std::fs::read(&cfg.private_key_path).with_context(|| {
            format!(
                "failed to read GitHub App private key at {}",
                cfg.private_key_path.display()
            )
        })?;
        let http = Client::builder().build()?;
        Ok(Self {
            http,
            cfg,
            pem_bytes,
            token_cache: Mutex::new(None),
        })
    }

    pub fn make_app_jwt(&self) -> Result<String> {
        let now = Utc::now().timestamp();
        let claims = AppJwtClaims {
            iat: now - 60,
            exp: now + 9 * 60,
            iss: self.cfg.app_id.to_string(),
        };
        let key = EncodingKey::from_rsa_pem(&self.pem_bytes)
            .context("invalid GitHub App RSA private key PEM")?;
        encode(&Header::new(Algorithm::RS256), &claims, &key).context("failed to sign GitHub JWT")
    }

    pub async fn installation_token(&self) -> Result<String> {
        let mut cache = self.token_cache.lock().await;
        if let Some(ref cached) = *cache {
            if cached.expires_at > Utc::now() + ChronoDuration::minutes(5) {
                return Ok(cached.token.clone());
            }
        }
        let jwt = self.make_app_jwt()?;
        let url = format!(
            "{}/app/installations/{}/access_tokens",
            self.cfg.api_base.trim_end_matches('/'),
            self.cfg.installation_id
        );
        #[derive(Deserialize)]
        struct TokenResp {
            token: String,
            expires_at: DateTime<Utc>,
        }
        let resp = self
            .http
            .post(&url)
            .header(AUTHORIZATION, format!("Bearer {jwt}"))
            .header(ACCEPT, "application/vnd.github+json")
            .header(USER_AGENT, "software-factory/0.1")
            .send()
            .await?
            .error_for_status()?
            .json::<TokenResp>()
            .await?;

        *cache = Some(CachedToken {
            token: resp.token.clone(),
            expires_at: resp.expires_at,
        });
        Ok(resp.token)
    }

    /// Conditional GET using ETag / If-None-Match so `304 Not Modified` does not consume rate limit.
    pub async fn get_json_conditional<T: for<'de> Deserialize<'de>>(
        &self,
        ledger: &SqliteLedger,
        url: &str,
    ) -> Result<Option<T>> {
        let token = self.installation_token().await?;
        let mut req = self
            .http
            .get(url)
            .header(AUTHORIZATION, format!("Bearer {token}"))
            .header(ACCEPT, "application/vnd.github+json")
            .header(USER_AGENT, "software-factory/0.1");

        if let Some(etag) = ledger.get_etag(url).await? {
            req = req.header(IF_NONE_MATCH, etag);
        }

        let resp = req.send().await?;
        if resp.status() == StatusCode::NOT_MODIFIED {
            debug!(url, "GitHub 304 Not Modified (0 rate limit spent)");
            return Ok(None);
        }
        let resp = resp.error_for_status()?;
        if let Some(etag) = resp.headers().get(ETAG).and_then(|v| v.to_str().ok()) {
            ledger.set_etag(url, etag).await?;
        }
        Ok(Some(resp.json::<T>().await?))
    }

    /// Posts `body` as an issue comment unless a comment carrying `key_raw`'s marker
    /// already exists. Returns true if it posted. Checks every page of comments, so the
    /// dedup still holds on long threads.
    pub async fn post_comment_idempotent(
        &self,
        repo: &RepoRef,
        issue_number: u64,
        key_raw: &str,
        body: &str,
    ) -> Result<bool> {
        let marker = comment_marker(key_raw);
        let token = self.installation_token().await?;
        let comments_url = format!(
            "{}/repos/{}/{}/issues/{}/comments",
            self.cfg.api_base.trim_end_matches('/'),
            repo.owner,
            repo.name,
            issue_number
        );

        #[derive(Deserialize)]
        struct GhComment {
            body: Option<String>,
        }
        const PER_PAGE: usize = 100;
        for page in 1.. {
            let existing: Vec<GhComment> = self
                .http
                .get(&comments_url)
                .query(&[
                    ("per_page", PER_PAGE.to_string()),
                    ("page", page.to_string()),
                ])
                .header(AUTHORIZATION, format!("Bearer {token}"))
                .header(ACCEPT, "application/vnd.github+json")
                .header(USER_AGENT, "software-factory/0.1")
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            if existing
                .iter()
                .any(|c| c.body.as_deref().unwrap_or("").contains(&marker))
            {
                debug!(
                    key = key_raw,
                    "idempotent GitHub comment already exists; skipping"
                );
                return Ok(false);
            }
            if existing.len() < PER_PAGE {
                break;
            }
        }

        let full_body = format!("{body}\n\n{marker}");
        self.http
            .post(&comments_url)
            .header(AUTHORIZATION, format!("Bearer {token}"))
            .header(ACCEPT, "application/vnd.github+json")
            .header(USER_AGENT, "software-factory/0.1")
            .json(&serde_json::json!({ "body": full_body }))
            .send()
            .await?
            .error_for_status()?;

        Ok(true)
    }

    pub async fn rerun_failed_workflow(&self, repo: &RepoRef, run_id: u64) -> Result<()> {
        let token = self.installation_token().await?;
        let url = format!(
            "{}/repos/{}/{}/actions/runs/{}/rerun-failed-jobs",
            self.cfg.api_base.trim_end_matches('/'),
            repo.owner,
            repo.name,
            run_id
        );
        self.http
            .post(&url)
            .header(AUTHORIZATION, format!("Bearer {token}"))
            .header(ACCEPT, "application/vnd.github+json")
            .header(USER_AGENT, "software-factory/0.1")
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    /// Checks whether an owner ID applied `factory:ready` in the issue event history.
    pub async fn owner_applied_ready_label(
        &self,
        repo_full: &str,
        issue_number: u64,
        owner_ids: &[u64],
    ) -> Result<bool> {
        let token = self.installation_token().await?;
        let url = format!(
            "{}/repos/{}/issues/{}/events",
            self.cfg.api_base.trim_end_matches('/'),
            repo_full,
            issue_number
        );
        #[derive(Deserialize)]
        struct GhActor {
            id: u64,
        }
        #[derive(Deserialize)]
        struct GhLabel {
            name: String,
        }
        #[derive(Deserialize)]
        struct GhEvent {
            event: String,
            actor: Option<GhActor>,
            label: Option<GhLabel>,
        }
        let events: Vec<GhEvent> = self
            .http
            .get(&url)
            .header(AUTHORIZATION, format!("Bearer {token}"))
            .header(ACCEPT, "application/vnd.github+json")
            .header(USER_AGENT, "software-factory/0.1")
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;

        Ok(events.iter().any(|ev| {
            ev.event == "labeled"
                && ev
                    .label
                    .as_ref()
                    .map(|l| l.name == "factory:ready")
                    .unwrap_or(false)
                && ev
                    .actor
                    .as_ref()
                    .map(|a| owner_ids.contains(&a.id))
                    .unwrap_or(false)
        }))
    }
}

#[derive(Debug, Deserialize)]
struct GhIssue {
    number: u64,
    html_url: String,
    title: String,
    body: Option<String>,
    user: GhUser,
    labels: Vec<GhLabelName>,
    pull_request: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct GhUser {
    id: u64,
}

#[derive(Debug, Deserialize)]
struct GhLabelName {
    name: String,
}

#[derive(Debug, Deserialize)]
struct GhRepoMeta {
    default_branch: String,
    private: bool,
}

pub struct GitHubIntakeAdapter {
    client: Arc<GitHubAppClient>,
    host_cfg: HostConfig,
    ledger: SqliteLedger,
    redactor: Arc<dyn Redactor>,
}

impl GitHubIntakeAdapter {
    pub fn new(
        client: Arc<GitHubAppClient>,
        host_cfg: HostConfig,
        ledger: SqliteLedger,
        redactor: Arc<dyn Redactor>,
    ) -> Self {
        Self {
            client,
            host_cfg,
            ledger,
            redactor,
        }
    }
}

#[async_trait]
impl IntakeAdapter for GitHubIntakeAdapter {
    fn name(&self) -> &str {
        "github"
    }

    async fn poll_new_items(&self) -> Result<Vec<WorkItem>> {
        let Some(ref gh) = self.host_cfg.github else {
            return Ok(Vec::new());
        };
        let mut items = Vec::new();
        for full_repo in &gh.repos {
            let Some((owner, name)) = full_repo.split_once('/') else {
                warn!(repo = %full_repo, "skipping malformed repo name");
                continue;
            };

            let repo_url = format!(
                "{}/repos/{}/{}",
                gh.api_base.trim_end_matches('/'),
                owner,
                name
            );
            let meta = self
                .client
                .get_json_conditional::<GhRepoMeta>(&self.ledger, &repo_url)
                .await?;
            let (default_branch, is_private) = meta
                .map(|m| (m.default_branch, m.private))
                .unwrap_or_else(|| ("main".to_owned(), true));

            let issues_url = format!(
                "{}/repos/{}/{}/issues?state=open&per_page=50",
                gh.api_base.trim_end_matches('/'),
                owner,
                name
            );
            let Some(issues) = self
                .client
                .get_json_conditional::<Vec<GhIssue>>(&self.ledger, &issues_url)
                .await?
            else {
                continue;
            };

            for issue in issues {
                if issue.pull_request.is_some() {
                    continue;
                }
                let labels: Vec<String> = issue.labels.iter().map(|l| l.name.clone()).collect();
                let authored_by_owner = self.host_cfg.is_github_owner(issue.user.id);
                let authorized = if authored_by_owner {
                    true
                } else if labels.iter().any(|l| l == "factory:ready") {
                    self.client
                        .owner_applied_ready_label(
                            full_repo,
                            issue.number,
                            &self.host_cfg.owners.github,
                        )
                        .await
                        .unwrap_or(false)
                } else {
                    false
                };

                if !authorized {
                    debug!(repo = %full_repo, issue = issue.number, "ignoring unauthorized external issue");
                    continue;
                }

                let body = issue.body.unwrap_or_default();
                let data_class = classify_intake_data_class(
                    self.redactor.as_ref(),
                    &issue.title,
                    &body,
                    &labels,
                    false,
                    None,
                );
                let rigor = if labels
                    .iter()
                    .any(|l| l.eq_ignore_ascii_case("rigor:vibe") || l == "vibe")
                {
                    Some(Rigor::Vibe)
                } else if labels
                    .iter()
                    .any(|l| l.eq_ignore_ascii_case("rigor:strict"))
                {
                    Some(Rigor::Strict)
                } else if labels
                    .iter()
                    .any(|l| l.eq_ignore_ascii_case("rigor:standard"))
                {
                    Some(Rigor::Standard)
                } else {
                    None
                };

                let work_id = WorkId::new(format!("gh-{owner}-{name}-{}", issue.number));
                info!(work_id = %work_id, data_class = ?data_class, "intake accepted GitHub issue");
                items.push(WorkItem {
                    id: work_id,
                    origin: Origin::GitHub {
                        issue_number: issue.number,
                        url: issue.html_url,
                    },
                    author: ActorId::new(issue.user.id.to_string()),
                    target_repo: RepoRef::new(owner, name, &default_branch, is_private),
                    goal: issue.title,
                    body,
                    data_class,
                    rigor,
                });
            }
        }
        Ok(items)
    }
}

/// The hidden HTML marker that identifies a factory comment by its idempotency key.
/// Same format as `IdempotencyKey::html_marker`.
pub fn comment_marker(key_raw: &str) -> String {
    format!("<!-- factory:key={key_raw} -->")
}

pub struct GitHubTracker {
    client: Arc<GitHubAppClient>,
    host_cfg: HostConfig,
    ledger: SqliteLedger,
    redactor: Arc<dyn Redactor>,
}

impl GitHubTracker {
    pub fn new(
        client: Arc<GitHubAppClient>,
        host_cfg: HostConfig,
        ledger: SqliteLedger,
        redactor: Arc<dyn Redactor>,
    ) -> Self {
        Self {
            client,
            host_cfg,
            ledger,
            redactor,
        }
    }

    fn allowed_to_mirror(&self, item: &WorkItem) -> bool {
        if item.data_class != DataClass::PiiData {
            return true;
        }
        let full = item.target_repo.full_name();
        item.target_repo.is_private && self.host_cfg.pii.mirror_to.iter().any(|r| r == &full)
    }
}

#[async_trait]
impl Tracker for GitHubTracker {
    async fn set_stage(&self, id: &WorkId, stage: Stage) -> Result<()> {
        self.ledger.set_stage(id, stage).await
    }

    async fn post_update(&self, id: &WorkId, update: Update) -> Result<()> {
        let Some(rec) = self.ledger.get_work_item(id).await? else {
            return Ok(());
        };
        if !self.allowed_to_mirror(&rec.item) {
            debug!(work_id = %id, "skipping external tracker post for unmirrored PiiData item");
            return Ok(());
        }
        let Origin::GitHub { issue_number, .. } = rec.item.origin else {
            return Ok(());
        };
        let redacted = self.redactor.redact(&update.body);
        if !redacted.recheck_passed {
            bail!("PII redaction recheck failed; refusing to post to GitHub");
        }
        // Each update carries its own key (work, task, stage, attempt, seq), so distinct
        // updates all post and a repeated update posts once. The ledger remembers keys
        // already posted, which skips the GitHub lookup on repeats.
        let key = &update.idempotency_key;
        if self.ledger.has_idempotency_key(key).await? {
            debug!(key = %key, "tracker update already posted; skipping");
            return Ok(());
        }
        self.client
            .post_comment_idempotent(&rec.item.target_repo, issue_number, key, &redacted.redacted)
            .await?;
        self.ledger.mark_idempotency_key(key).await?;
        Ok(())
    }

    async fn record_cost(&self, id: &WorkId, cost: Cost) -> Result<()> {
        self.ledger
            .record_run(
                id,
                None,
                &cost.station,
                cost.provider.as_str(),
                cost.provider,
                0,
                "cost",
                cost.input_tokens,
                cost.output_tokens,
                0,
            )
            .await
    }
}
