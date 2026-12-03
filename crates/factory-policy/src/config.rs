use anyhow::{Context, Result, bail};
use chrono::NaiveTime;
use factory_core::{LanguageProfile, RetryBase, Rigor, RoutingMode};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Parse human durations like `"10m"`, `"45m"`, `"72h"`, `"14d"`, `"30s"`.
pub fn parse_duration_str(s: &str) -> Result<Duration> {
    let s = s.trim();
    if s.is_empty() {
        bail!("empty duration string");
    }
    let (num_str, unit) = s.split_at(s.len() - 1);
    let value: u64 = num_str
        .parse()
        .with_context(|| format!("invalid duration number in '{s}'"))?;
    let secs = match unit {
        "s" => value,
        "m" => value * 60,
        "h" => value * 3600,
        "d" => value * 86_400,
        _ => bail!("unsupported duration unit '{unit}' in '{s}' (expected s/m/h/d)"),
    };
    Ok(Duration::from_secs(secs))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HostConfig {
    #[serde(default)]
    pub owners: OwnersConfig,
    #[serde(default)]
    pub budget: HostBudgetConfig,
    #[serde(default)]
    pub local: LocalConfig,
    #[serde(default)]
    pub pii: PiiHostConfig,
    #[serde(default)]
    pub egress: EgressConfig,
    #[serde(default)]
    pub github: Option<GitHubAppConfig>,
    #[serde(default)]
    pub server: ServerConfig,
    #[serde(default)]
    pub images: ImagesConfig,
    #[serde(default)]
    pub copilot: CopilotConfig,
    #[serde(default)]
    pub antigravity: AntigravityConfig,
    #[serde(default)]
    pub runners: RunnersConfig,
}

impl HostConfig {
    pub fn from_toml(s: &str) -> Result<Self> {
        let cfg: Self = toml::from_str(s).context("failed to parse host factory.toml")?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn load(path: &Path) -> Result<Self> {
        let s = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read host config at {}", path.display()))?;
        Self::from_toml(&s)
    }

    pub fn validate(&self) -> Result<()> {
        for ep in &self.local.endpoints {
            if !is_local_or_tailscale_url(&ep.base_url) {
                bail!(
                    "local endpoint '{}' base_url '{}' must resolve to localhost, a private IP, or a Tailscale address",
                    ep.name,
                    ep.base_url
                );
            }
        }
        if let Some(ref qh) = self.budget.quiet_hours {
            parse_quiet_hours(qh)?;
        }
        const KNOWN_RUNNERS: [&str; 4] = ["claude", "codex", "copilot", "antigravity"];
        for r in &self.runners.enabled {
            if !KNOWN_RUNNERS.iter().any(|k| k.eq_ignore_ascii_case(r)) {
                bail!(
                    "unknown runner '{r}' in [runners] enabled (expected one of {KNOWN_RUNNERS:?})"
                );
            }
        }
        if let Some(effort) = self.antigravity.effort.as_deref() {
            if !matches!(effort, "low" | "medium" | "high") {
                bail!("[antigravity] effort must be low, medium or high (got '{effort}')");
            }
        }
        Ok(())
    }

    pub fn is_github_owner(&self, user_id: u64) -> bool {
        self.owners.github.contains(&user_id)
    }

    pub fn is_jira_owner(&self, account_id: &str) -> bool {
        self.owners.jira.iter().any(|id| id == account_id)
    }

    pub fn is_in_quiet_hours(&self, local_time: NaiveTime) -> bool {
        let Some(ref qh) = self.budget.quiet_hours else {
            return false;
        };
        let Ok((start, end)) = parse_quiet_hours(qh) else {
            return false;
        };
        if start <= end {
            local_time >= start && local_time < end
        } else {
            local_time >= start || local_time < end
        }
    }
}

pub fn parse_quiet_hours(spec: &str) -> Result<(NaiveTime, NaiveTime)> {
    let parts: Vec<&str> = spec.split('-').collect();
    if parts.len() != 2 {
        bail!("invalid quiet_hours '{spec}' (expected HH:MM-HH:MM)");
    }
    let start = NaiveTime::parse_from_str(parts[0].trim(), "%H:%M")
        .with_context(|| format!("invalid quiet_hours start in '{spec}'"))?;
    let end = NaiveTime::parse_from_str(parts[1].trim(), "%H:%M")
        .with_context(|| format!("invalid quiet_hours end in '{spec}'"))?;
    Ok((start, end))
}

pub fn is_local_or_tailscale_url(url: &str) -> bool {
    let without_scheme = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .unwrap_or(url);
    let host_port = without_scheme.split('/').next().unwrap_or("");
    let host = if host_port.starts_with('[') {
        host_port
            .trim_start_matches('[')
            .split(']')
            .next()
            .unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    let lower = host.to_ascii_lowercase();
    if lower == "localhost"
        || lower.ends_with(".tailnet")
        || lower.ends_with(".ts.net")
        || lower.ends_with(".local")
        || lower.ends_with(".lan")
    {
        return true;
    }
    if let Ok(ip) = lower.parse::<std::net::IpAddr>() {
        return match ip {
            std::net::IpAddr::V4(v4) => {
                v4.is_loopback()
                    || v4.is_private()
                    || v4.is_link_local()
                    || (v4.octets()[0] == 100 && (v4.octets()[1] & 0b1100_0000) == 64)
            }
            std::net::IpAddr::V6(v6) => v6.is_loopback() || (v6.segments()[0] & 0xfe00) == 0xfc00,
        };
    }
    false
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OwnersConfig {
    #[serde(default)]
    pub github: Vec<u64>,
    #[serde(default)]
    pub jira: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostBudgetConfig {
    #[serde(default = "default_max_runs_per_day")]
    pub max_runs_per_day: u32,
    #[serde(default)]
    pub quiet_hours: Option<String>,
}

fn default_max_runs_per_day() -> u32 {
    50
}

impl Default for HostBudgetConfig {
    fn default() -> Self {
        Self {
            max_runs_per_day: default_max_runs_per_day(),
            quiet_hours: None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LocalConfig {
    #[serde(default)]
    pub endpoints: Vec<LocalEndpoint>,
    #[serde(default)]
    pub trivial: Option<LocalTrivialModels>,
    #[serde(default)]
    pub pii: Option<LocalPiiModels>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalEndpoint {
    pub name: String,
    pub base_url: String,
    #[serde(default = "default_discover")]
    pub models: String,
}

fn default_discover() -> String {
    "discover".to_owned()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalModelSpec {
    pub endpoint: String,
    pub model: String,
    #[serde(default)]
    pub family: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalTrivialModels {
    pub builder: LocalModelSpec,
    pub reviewer: LocalModelSpec,
    pub min_context: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalPiiModels {
    pub planner: LocalModelSpec,
    pub builder: LocalModelSpec,
    pub reviewer: LocalModelSpec,
    pub min_context: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PiiHostConfig {
    #[serde(default)]
    pub mirror_to: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EgressConfig {
    #[serde(default)]
    pub providers: HashMap<String, Vec<String>>,
    #[serde(default)]
    pub registries: RegistryEgressConfig,
}

impl Default for EgressConfig {
    fn default() -> Self {
        let mut providers = HashMap::new();
        providers.insert("anthropic".into(), vec!["api.anthropic.com".into()]);
        providers.insert("openai".into(), vec!["api.openai.com".into()]);
        providers.insert(
            "google".into(),
            vec!["generativelanguage.googleapis.com".into()],
        );
        providers.insert("github".into(), default_copilot_hosts());
        Self {
            providers,
            registries: RegistryEgressConfig::default(),
        }
    }
}

/// Hosts the Copilot CLI is assumed to need. GitHub documents none, so this list
/// is unverified (see the egress red-team item in SPEC.md).
pub fn default_copilot_hosts() -> Vec<String> {
    vec![
        "api.githubcopilot.com".into(),
        "api.individual.githubcopilot.com".into(),
        "api.github.com".into(),
        "github.com".into(),
    ]
}

/// Which frontier runners `factory serve` registers (`[runners]` in factory.toml).
/// A runner is registered only if it is listed here and its image exists locally.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunnersConfig {
    /// Runner IDs: `claude`, `codex`, `copilot`, `antigravity`.
    #[serde(default = "default_enabled_runners")]
    pub enabled: Vec<String>,
}

fn default_enabled_runners() -> Vec<String> {
    vec!["claude".to_owned(), "antigravity".to_owned()]
}

impl Default for RunnersConfig {
    fn default() -> Self {
        Self {
            enabled: default_enabled_runners(),
        }
    }
}

impl RunnersConfig {
    pub fn is_enabled(&self, runner_id: &str) -> bool {
        self.enabled
            .iter()
            .any(|r| r.eq_ignore_ascii_case(runner_id))
    }
}

/// Host-level Antigravity settings (`[antigravity]` in factory.toml).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AntigravityConfig {
    /// Model ID passed to `agy --model`. Antigravity serves Gemini, Claude and GPT
    /// models, so a concrete model is needed for the Router to know its family;
    /// unset means the family is unknown and the runner can build but never review.
    #[serde(default)]
    pub model: Option<String>,
    /// `agy --effort`: low, medium or high.
    #[serde(default)]
    pub effort: Option<String>,
}

/// Host-level GitHub Copilot settings (`[copilot]` in factory.toml).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CopilotConfig {
    /// Model ID passed to `copilot --model`. `auto` leaves the model family unknown,
    /// which bars the Copilot runner from independent review.
    #[serde(default = "default_copilot_model")]
    pub model: String,
}

fn default_copilot_model() -> String {
    "auto".to_owned()
}

impl Default for CopilotConfig {
    fn default() -> Self {
        Self {
            model: default_copilot_model(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegistryEgressConfig {
    #[serde(default = "default_registry_hosts")]
    pub hosts: Vec<String>,
}

fn default_registry_hosts() -> Vec<String> {
    vec![
        "index.crates.io".into(),
        "static.crates.io".into(),
        "crates.io".into(),
        "registry.npmjs.org".into(),
        "api.deps.dev".into(),
    ]
}

impl Default for RegistryEgressConfig {
    fn default() -> Self {
        Self {
            hosts: default_registry_hosts(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubAppConfig {
    pub app_id: u64,
    pub installation_id: u64,
    pub private_key_path: PathBuf,
    #[serde(default = "default_github_api_base")]
    pub api_base: String,
    #[serde(default)]
    pub repos: Vec<String>,
}

fn default_github_api_base() -> String {
    "https://api.github.com".to_owned()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerConfig {
    #[serde(default = "default_bind_addr")]
    pub bind: String,
    #[serde(default = "default_db_path")]
    pub database_path: PathBuf,
    #[serde(default = "default_repos_dir")]
    pub bare_repos_dir: PathBuf,
    #[serde(default = "default_poll_secs")]
    pub poll_interval_secs: u64,
}

fn default_bind_addr() -> String {
    "127.0.0.1:7420".to_owned()
}

fn default_db_path() -> PathBuf {
    PathBuf::from("factory-ledger.sqlite")
}

fn default_repos_dir() -> PathBuf {
    PathBuf::from("factory-repos")
}

fn default_poll_secs() -> u64 {
    30
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind: default_bind_addr(),
            database_path: default_db_path(),
            bare_repos_dir: default_repos_dir(),
            poll_interval_secs: default_poll_secs(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImagesConfig {
    #[serde(default = "default_base_image")]
    pub base_toolchain: String,
    #[serde(default = "default_claude_image")]
    pub claude: String,
    #[serde(default = "default_codex_image")]
    pub codex: String,
    #[serde(default = "default_copilot_image")]
    pub copilot: String,
    #[serde(default = "default_antigravity_image")]
    pub antigravity: String,
    #[serde(default = "default_egress_image")]
    pub egress_proxy: String,
    #[serde(default = "default_trivy_image")]
    pub trivy: String,
}

fn default_base_image() -> String {
    "factory/base-toolchain:v0.1".to_owned()
}
fn default_claude_image() -> String {
    "factory/claude:v0.1".to_owned()
}
fn default_codex_image() -> String {
    "factory/codex:v0.1".to_owned()
}
fn default_antigravity_image() -> String {
    "factory/antigravity:v0.1".to_owned()
}
fn default_copilot_image() -> String {
    "factory/copilot:v0.1".to_owned()
}
fn default_egress_image() -> String {
    "factory/egress-proxy:v0.1".to_owned()
}
fn default_trivy_image() -> String {
    "aquasec/trivy:0.58.1".to_owned()
}

impl Default for ImagesConfig {
    fn default() -> Self {
        Self {
            base_toolchain: default_base_image(),
            claude: default_claude_image(),
            codex: default_codex_image(),
            copilot: default_copilot_image(),
            antigravity: default_antigravity_image(),
            egress_proxy: default_egress_image(),
            trivy: default_trivy_image(),
        }
    }
}

// ============================================================================
// Repo config (.factory/) — always loaded from the default branch!
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoConfig {
    #[serde(default)]
    pub profiles: Vec<ProfileEntry>,
    #[serde(default)]
    pub allowed_runners: Option<Vec<String>>,
    #[serde(default)]
    pub ui: Option<UiConfig>,
    #[serde(default)]
    pub extra_checks: Vec<String>,
}

impl Default for RepoConfig {
    fn default() -> Self {
        Self {
            profiles: vec![ProfileEntry {
                language: LanguageProfile::Rust,
                paths: vec!["**".into()],
            }],
            allowed_runners: None,
            ui: None,
            extra_checks: Vec::new(),
        }
    }
}

impl RepoConfig {
    pub fn from_toml(s: &str) -> Result<Self> {
        toml::from_str(s).context("failed to parse .factory/config.toml")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileEntry {
    pub language: LanguageProfile,
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiConfig {
    pub preview_cmd: String,
    #[serde(default)]
    pub smoke_routes: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PolicyConfig {
    #[serde(default)]
    pub rigor: RigorPolicy,
    #[serde(default)]
    pub sensitive: SensitivePolicy,
    #[serde(default)]
    pub vibe: VibePolicy,
    #[serde(default)]
    pub retry: RetryConfig,
    #[serde(default)]
    pub verify: VerifyPolicy,
    #[serde(default)]
    pub planning: PlanningPolicy,
    #[serde(default)]
    pub review: ReviewPolicy,
    #[serde(default)]
    pub deps: DepsLimitPolicy,
    #[serde(default)]
    pub fix: FixPolicy,
    #[serde(default)]
    pub merge: MergePolicy,
    #[serde(default)]
    pub limits: LimitsPolicy,
    #[serde(default)]
    pub budget: RepoBudgetPolicy,
    #[serde(default)]
    pub routing: RoutingConfig,
}

impl PolicyConfig {
    pub fn from_toml(s: &str) -> Result<Self> {
        toml::from_str(s).context("failed to parse .factory/policy.toml")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RigorPolicy {
    #[serde(default = "default_rigor")]
    pub default: Rigor,
}
fn default_rigor() -> Rigor {
    Rigor::Standard
}
impl Default for RigorPolicy {
    fn default() -> Self {
        Self {
            default: default_rigor(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SensitivePolicy {
    #[serde(default)]
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VibePolicy {
    #[serde(default)]
    pub auto_merge: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetryConfig {
    #[serde(default = "default_retry_base")]
    pub base: RetryBase,
    #[serde(default = "default_max_task_failures")]
    pub max_task_failures: u32,
    #[serde(default = "default_cooldown")]
    pub cooldown: String,
}
fn default_retry_base() -> RetryBase {
    RetryBase::FromFailedAttempt
}
fn default_max_task_failures() -> u32 {
    2
}
fn default_cooldown() -> String {
    "15m".into()
}
impl Default for RetryConfig {
    fn default() -> Self {
        Self {
            base: default_retry_base(),
            max_task_failures: default_max_task_failures(),
            cooldown: default_cooldown(),
        }
    }
}
impl RetryConfig {
    pub fn cooldown_duration(&self) -> Duration {
        parse_duration_str(&self.cooldown).unwrap_or(Duration::from_secs(15 * 60))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffCoveragePolicy {
    #[serde(default = "default_cov_standard")]
    pub standard: f32,
    #[serde(default = "default_cov_strict")]
    pub strict: f32,
}
fn default_cov_standard() -> f32 {
    0.80
}
fn default_cov_strict() -> f32 {
    0.90
}
impl Default for DiffCoveragePolicy {
    fn default() -> Self {
        Self {
            standard: default_cov_standard(),
            strict: default_cov_strict(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyPolicy {
    #[serde(default = "default_max_steers")]
    pub max_steers: u32,
    #[serde(default = "default_max_invocations")]
    pub max_builder_invocations_per_attempt: u32,
    #[serde(default)]
    pub diff_coverage: DiffCoveragePolicy,
    #[serde(default = "default_base_reruns")]
    pub base_failure_reruns: u32,
    #[serde(default = "default_max_base_fix_per_day")]
    pub max_base_fix_tasks_per_test_per_day: u32,
}
fn default_max_steers() -> u32 {
    3
}
fn default_max_invocations() -> u32 {
    5
}
fn default_base_reruns() -> u32 {
    5
}
fn default_max_base_fix_per_day() -> u32 {
    1
}
impl Default for VerifyPolicy {
    fn default() -> Self {
        Self {
            max_steers: default_max_steers(),
            max_builder_invocations_per_attempt: default_max_invocations(),
            diff_coverage: DiffCoveragePolicy::default(),
            base_failure_reruns: default_base_reruns(),
            max_base_fix_tasks_per_test_per_day: default_max_base_fix_per_day(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanningPolicy {
    #[serde(default = "default_max_invalid")]
    pub max_invalid_outputs: u32,
    #[serde(default = "default_max_files_per_task")]
    pub max_files_per_task: usize,
}
fn default_max_invalid() -> u32 {
    2
}
fn default_max_files_per_task() -> usize {
    12
}
impl Default for PlanningPolicy {
    fn default() -> Self {
        Self {
            max_invalid_outputs: default_max_invalid(),
            max_files_per_task: default_max_files_per_task(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewPolicy {
    #[serde(default = "default_max_rc")]
    pub max_request_changes_rounds: u32,
    #[serde(default = "default_max_invalid")]
    pub max_invalid_reviews: u32,
    #[serde(default = "default_max_followups")]
    pub max_follow_ups: u32,
    #[serde(default = "default_max_followup_depth")]
    pub max_followup_depth: u32,
}
fn default_max_rc() -> u32 {
    2
}
fn default_max_followups() -> u32 {
    3
}
fn default_max_followup_depth() -> u32 {
    1
}
impl Default for ReviewPolicy {
    fn default() -> Self {
        Self {
            max_request_changes_rounds: default_max_rc(),
            max_invalid_reviews: default_max_invalid(),
            max_follow_ups: default_max_followups(),
            max_followup_depth: default_max_followup_depth(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DepsLimitPolicy {
    #[serde(default = "default_max_dep_rounds")]
    pub max_dep_rounds_per_task: u32,
}
fn default_max_dep_rounds() -> u32 {
    3
}
impl Default for DepsLimitPolicy {
    fn default() -> Self {
        Self {
            max_dep_rounds_per_task: default_max_dep_rounds(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FixPassLimit {
    #[serde(default = "default_one")]
    pub attempts: u32,
    #[serde(default = "default_two")]
    pub max_steers: u32,
    #[serde(default = "default_one")]
    pub review_rounds: u32,
}
fn default_one() -> u32 {
    1
}
fn default_two() -> u32 {
    2
}
impl Default for FixPassLimit {
    fn default() -> Self {
        Self {
            attempts: 1,
            max_steers: 2,
            review_rounds: 1,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FixPolicy {
    #[serde(default)]
    pub conflict_fix: FixPassLimit,
    #[serde(default)]
    pub integration_fix: FixPassLimit,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MergePolicy {
    #[serde(default = "default_two")]
    pub max_default_resyncs: u32,
}
impl Default for MergePolicy {
    fn default() -> Self {
        Self {
            max_default_resyncs: 2,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LimitsPolicy {
    #[serde(default = "default_trivial_limit")]
    pub trivial: String,
    #[serde(default = "default_normal_limit")]
    pub normal: String,
    #[serde(default = "default_true")]
    pub adaptive: bool,
    #[serde(default = "default_floor")]
    pub floor: String,
    #[serde(default = "default_ceiling")]
    pub ceiling: String,
}
fn default_trivial_limit() -> String {
    "10m".into()
}
fn default_normal_limit() -> String {
    "45m".into()
}
fn default_floor() -> String {
    "5m".into()
}
fn default_ceiling() -> String {
    "90m".into()
}
fn default_true() -> bool {
    true
}
impl Default for LimitsPolicy {
    fn default() -> Self {
        Self {
            trivial: default_trivial_limit(),
            normal: default_normal_limit(),
            adaptive: true,
            floor: default_floor(),
            ceiling: default_ceiling(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoBudgetPolicy {
    #[serde(default = "default_max_runs_work_item")]
    pub max_runs_per_work_item: u32,
}
fn default_max_runs_work_item() -> u32 {
    40
}
impl Default for RepoBudgetPolicy {
    fn default() -> Self {
        Self {
            max_runs_per_work_item: default_max_runs_work_item(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoutingConfig {
    #[serde(default = "default_routing_mode")]
    pub policy: RoutingMode,
}
fn default_routing_mode() -> RoutingMode {
    RoutingMode::MostCapacity
}
impl Default for RoutingConfig {
    fn default() -> Self {
        Self {
            policy: default_routing_mode(),
        }
    }
}

// ============================================================================
// deps.toml
// ============================================================================

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DepsConfig {
    #[serde(default)]
    pub policy: DepsGlobalPolicy,
    #[serde(default)]
    pub rust: HashMap<String, DepEntry>,
    #[serde(default)]
    pub npm: HashMap<String, DepEntry>,
}

impl DepsConfig {
    pub fn from_toml(s: &str) -> Result<Self> {
        toml::from_str(s).context("failed to parse .factory/deps.toml")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DepsGlobalPolicy {
    #[serde(default = "default_min_release_age")]
    pub min_release_age: String,
}
fn default_min_release_age() -> String {
    "72h".into()
}
impl Default for DepsGlobalPolicy {
    fn default() -> Self {
        Self {
            min_release_age: default_min_release_age(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum DepEntry {
    Simple(String),
    Detailed {
        version: String,
        #[serde(default)]
        features: Vec<String>,
        #[serde(default)]
        min_release_age: Option<String>,
    },
}

impl DepEntry {
    pub fn version_req(&self) -> &str {
        match self {
            DepEntry::Simple(v) => v,
            DepEntry::Detailed { version, .. } => version,
        }
    }

    pub fn features(&self) -> &[String] {
        match self {
            DepEntry::Simple(_) => &[],
            DepEntry::Detailed { features, .. } => features,
        }
    }

    pub fn min_release_age(&self) -> Option<&str> {
        match self {
            DepEntry::Simple(_) => None,
            DepEntry::Detailed {
                min_release_age, ..
            } => min_release_age.as_deref(),
        }
    }
}

// ============================================================================
// followups.yaml
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LanguageThresholds {
    pub files: usize,
    pub est_changed_lines: u32,
    pub packages: u32,
}

impl Default for LanguageThresholds {
    fn default() -> Self {
        Self {
            files: 10,
            est_changed_lines: 400,
            packages: 1,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FollowupsConfig {
    #[serde(default)]
    pub rust: LanguageThresholds,
    #[serde(default)]
    pub typescript: LanguageThresholds,
    #[serde(default = "default_always_large")]
    pub always_large: Vec<String>,
}

fn default_always_large() -> Vec<String> {
    vec![
        "sensitive_path".into(),
        "new_dependency".into(),
        "schema_or_public_api_change".into(),
    ]
}

impl Default for FollowupsConfig {
    fn default() -> Self {
        Self {
            rust: LanguageThresholds::default(),
            typescript: LanguageThresholds::default(),
            always_large: default_always_large(),
        }
    }
}

impl FollowupsConfig {
    pub fn from_yaml(s: &str) -> Result<Self> {
        serde_yaml::from_str(s).context("failed to parse .factory/followups.yaml")
    }
}
