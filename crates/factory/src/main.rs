mod http;
mod metrics;

use crate::http::{ApiState, build_readonly_router};
use crate::metrics::{CheckLabel, FactoryMetrics};
use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use factory_adapters::{
    ClaudeCodeRunner, CodexRunner, CopilotRunner, GitHubAppClient, GitHubIntakeAdapter,
    GitHubTracker, OsKeepAwake, SqliteLedger,
};
use factory_core::{OperatorAction, Provider, RequestId, WorkId, WorkerId};
use factory_policy::{
    CapacityRouter, DepsConfig, DeterministicRedactor, DeterministicSensitiveDetector,
    FollowupsConfig, HostConfig, PolicyConfig, RepoConfig,
};
use factory_sandbox::{BollardSandbox, EgressProxyConfig, run_egress_proxy};
use factory_stations::Coordinator;
use factory_traits::{IntakeAdapter, Runner, Sandbox, Tracker};
use fs2::FileExt;
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast;
use tracing::{info, warn};

#[derive(Parser)]
#[command(
    name = "factory",
    version,
    about = "Deterministic Software Factory broker and CLI"
)]
struct Cli {
    /// Path to host factory.toml config file
    #[arg(long, global = true)]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Run the single-instance broker, scheduler, and read-only loopback API/metrics server
    Serve {
        /// Allow starting without a live Docker daemon (for dry-run/API testing only)
        #[arg(long)]
        allow_no_docker: bool,
    },
    /// Run inside a per-task proxy sidecar container to allowlist CONNECT host:443 traffic
    EgressProxy {
        #[arg(long, default_value = "0.0.0.0:8080")]
        bind: String,
        #[arg(long = "allow-host")]
        allow_hosts: Vec<String>,
    },
    /// Manage provider CLI authentication volumes (`factory-auth-<provider>`)
    Auth {
        #[command(subcommand)]
        action: AuthCommands,
    },
    /// Run container network self-test, config validation, and host diagnostics
    Doctor,
    /// List pending work items awaiting owner action
    Inbox,
    /// Reply to a clarification question for a work item
    Reply { work_id: String, message: String },
    /// Approve a sensitive or held work item locally
    Approve { work_id: String },
    /// Approve or reject a pending dependency request
    Dep {
        #[command(subcommand)]
        action: DepCommands,
    },
    /// Cancel an active or pending work item
    Cancel { work_id: String },
    /// Grant another run budget to a work item that hit max_runs_per_work_item
    Resume { work_id: String },
    /// Put a work item back in the queue: stage `queued`, lease and retry delay cleared
    Requeue { work_id: String },
    /// Run runner & policy conformance checks against the fixture repo
    Conformance {
        #[arg(long, default_value = "fixtures/conformance-repo")]
        fixture: PathBuf,
    },
}

#[derive(Subcommand)]
enum AuthCommands {
    /// Run an interactive container to sign in to a provider CLI (`anthropic`, `openai`, `google`, `github`)
    Login { provider: String },
}

#[derive(Subcommand)]
enum DepCommands {
    Approve {
        request_id: String,
        #[arg(long)]
        allowlist: bool,
        #[arg(long)]
        ignore_age: bool,
    },
    Reject {
        request_id: String,
        reason: String,
    },
}

fn load_host_config(path: Option<PathBuf>) -> Result<HostConfig> {
    if let Some(p) = path {
        return HostConfig::load(&p);
    }
    let default_path = PathBuf::from("factory.toml");
    if default_path.exists() {
        return HostConfig::load(&default_path);
    }
    if let Some(dirs) = directories::ProjectDirs::from("", "", "software-factory") {
        let cfg_path = dirs.config_dir().join("factory.toml");
        if cfg_path.exists() {
            return HostConfig::load(&cfg_path);
        }
    }
    Ok(HostConfig::default())
}

fn parse_provider(s: &str) -> Result<Provider> {
    match s.to_ascii_lowercase().as_str() {
        "anthropic" | "claude" => Ok(Provider::Anthropic),
        "openai" | "codex" => Ok(Provider::OpenAi),
        "google" | "agy" | "antigravity" => Ok(Provider::Google),
        "github" | "copilot" => Ok(Provider::GitHub),
        _ => bail!("unknown provider '{s}' (expected anthropic, openai, google, or github)"),
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                "factory=info,factory_sandbox=info,factory_stations=info,factory_adapters=info"
                    .into()
            }),
        )
        .init();

    let cli = Cli::parse();

    match cli.command {
        Commands::EgressProxy { bind, allow_hosts } => {
            let cfg = EgressProxyConfig::new(bind, allow_hosts);
            run_egress_proxy(cfg).await?;
        }
        Commands::Doctor => {
            let host_cfg = load_host_config(cli.config)?;
            println!(
                "Host config: OK (daily cap = {}, owners.github = {:?})",
                host_cfg.budget.max_runs_per_day, host_cfg.owners.github
            );
            println!("AC power detected: {}", OsKeepAwake::is_on_ac_power());

            match BollardSandbox::connect_local(&host_cfg.images.egress_proxy) {
                Ok(sb) => {
                    let report = sb.self_test().await?;
                    for c in &report.checks {
                        let status = if c.passed { "PASS" } else { "FAIL" };
                        println!("[{status}] {}: {}", c.name, c.details);
                    }
                    if !report.all_passed {
                        bail!("factory doctor failed one or more sandbox self-tests");
                    }
                }
                Err(e) => {
                    println!("[FAIL] docker_connect: {e}");
                    bail!("Docker/Podman runtime is required");
                }
            }
        }
        Commands::Auth { action } => match action {
            AuthCommands::Login { provider } => {
                let host_cfg = load_host_config(cli.config)?;
                let prov = parse_provider(&provider)?;
                let vol = prov.auth_volume_name();
                let sb = BollardSandbox::connect_local(&host_cfg.images.egress_proxy)?;
                sb.ensure_persistent_volume(&vol).await?;
                let _ = sb
                    .init_volume_ownership(&vol, &host_cfg.images.base_toolchain)
                    .await;
                let (image, mount_target, login_cmd) = match prov {
                    Provider::Anthropic => (
                        host_cfg.images.claude.as_str(),
                        "/home/factory/.claude",
                        "claude auth login",
                    ),
                    Provider::OpenAi => (
                        host_cfg.images.codex.as_str(),
                        "/home/factory/.codex",
                        "codex login",
                    ),
                    Provider::Google => (
                        host_cfg.images.base_toolchain.as_str(),
                        "/home/factory/.gemini",
                        "agy auth login",
                    ),
                    Provider::GitHub => (
                        host_cfg.images.copilot.as_str(),
                        "/home/factory/.copilot",
                        "copilot login --with-token",
                    ),
                    Provider::Local => bail!("local provider does not require auth login"),
                };
                println!(
                    "Ensured persistent auth volume '{vol}' (labeled factory.lifecycle=persistent)."
                );
                println!("Run interactive sign-in with:");
                println!(
                    "  docker run --rm -it --user 10001:10001 -v {vol}:{mount_target} {image} {login_cmd}"
                );
                if prov == Provider::GitHub {
                    println!(
                        "Paste a fine-grained personal access token that has ONLY the \"Copilot Requests\"                          permission, then press Ctrl-D. Do not use a `copilot login` or `gh` OAuth token:                          Build containers can reach api.github.com, and those tokens may carry repo scopes."
                    );
                }
            }
        },
        Commands::Inbox => {
            let host_cfg = load_host_config(cli.config)?;
            let ledger = SqliteLedger::connect(&host_cfg.server.database_path).await?;
            let items = ledger.list_inbox().await?;
            if items.is_empty() {
                println!("Inbox is empty.");
            } else {
                for item in items {
                    println!(
                        "{} | {:?} | {:?} | req={:?} | {}",
                        item.work_id, item.stage, item.kind, item.request_id, item.summary
                    );
                }
            }
        }
        Commands::Reply { work_id, message } => {
            let host_cfg = load_host_config(cli.config)?;
            let ledger = SqliteLedger::connect(&host_cfg.server.database_path).await?;
            ledger
                .apply_operator_action(
                    &OperatorAction::Reply {
                        work_id: WorkId::new(&work_id),
                        message,
                    },
                    PolicyConfig::default().budget.max_runs_per_work_item,
                )
                .await?;
            println!("Recorded reply for {work_id}.");
        }
        Commands::Approve { work_id } => {
            let host_cfg = load_host_config(cli.config)?;
            let ledger = SqliteLedger::connect(&host_cfg.server.database_path).await?;
            ledger
                .apply_operator_action(
                    &OperatorAction::Approve {
                        work_id: WorkId::new(&work_id),
                    },
                    PolicyConfig::default().budget.max_runs_per_work_item,
                )
                .await?;
            println!("Approved {work_id}.");
        }
        Commands::Dep { action } => {
            let host_cfg = load_host_config(cli.config)?;
            let ledger = SqliteLedger::connect(&host_cfg.server.database_path).await?;
            let base_budget = PolicyConfig::default().budget.max_runs_per_work_item;
            match action {
                DepCommands::Approve {
                    request_id,
                    allowlist,
                    ignore_age,
                } => {
                    ledger
                        .apply_operator_action(
                            &OperatorAction::DepApprove {
                                request_id: RequestId::new(&request_id),
                                allowlist,
                                ignore_age,
                            },
                            base_budget,
                        )
                        .await?;
                    println!("Approved dependency request {request_id}.");
                }
                DepCommands::Reject { request_id, reason } => {
                    ledger
                        .apply_operator_action(
                            &OperatorAction::DepReject {
                                request_id: RequestId::new(&request_id),
                                reason,
                            },
                            base_budget,
                        )
                        .await?;
                    println!("Rejected dependency request {request_id}.");
                }
            }
        }
        Commands::Cancel { work_id } => {
            let host_cfg = load_host_config(cli.config)?;
            let ledger = SqliteLedger::connect(&host_cfg.server.database_path).await?;
            ledger
                .apply_operator_action(
                    &OperatorAction::Cancel {
                        work_id: WorkId::new(&work_id),
                    },
                    PolicyConfig::default().budget.max_runs_per_work_item,
                )
                .await?;
            println!("Cancelled {work_id}.");
        }
        Commands::Resume { work_id } => {
            let host_cfg = load_host_config(cli.config)?;
            let ledger = SqliteLedger::connect(&host_cfg.server.database_path).await?;
            let grant = PolicyConfig::default().budget.max_runs_per_work_item;
            ledger
                .apply_operator_action(
                    &OperatorAction::Resume {
                        work_id: WorkId::new(&work_id),
                    },
                    grant,
                )
                .await?;
            println!("Resumed {work_id} with +{grant} run budget.");
        }
        Commands::Requeue { work_id } => {
            let host_cfg = load_host_config(cli.config)?;
            let ledger = SqliteLedger::connect(&host_cfg.server.database_path).await?;
            if ledger.requeue(&WorkId::new(&work_id)).await? {
                println!("Requeued {work_id}.");
            } else {
                bail!("no work item {work_id}");
            }
        }
        Commands::Conformance { fixture } => {
            run_conformance(&fixture)?;
        }
        Commands::Serve { allow_no_docker } => {
            let host_cfg = load_host_config(cli.config)?;
            run_serve(host_cfg, allow_no_docker).await?;
        }
    }

    Ok(())
}

fn run_conformance(fixture: &Path) -> Result<()> {
    let factory_dir = fixture.join(".factory");
    let repo_cfg =
        RepoConfig::from_toml(&std::fs::read_to_string(factory_dir.join("config.toml"))?)?;
    let policy_cfg =
        PolicyConfig::from_toml(&std::fs::read_to_string(factory_dir.join("policy.toml"))?)?;
    let deps_cfg = DepsConfig::from_toml(&std::fs::read_to_string(factory_dir.join("deps.toml"))?)?;
    let followups_cfg = FollowupsConfig::from_yaml(&std::fs::read_to_string(
        factory_dir.join("followups.yaml"),
    )?)?;
    let _det = DeterministicSensitiveDetector::new(&policy_cfg.sensitive.paths)?;
    println!(
        "Conformance fixture OK at {}: profiles={}, rust_deps={}, followup_rust_max_files={}",
        fixture.display(),
        repo_cfg.profiles.len(),
        deps_cfg.rust.len(),
        followups_cfg.rust.files
    );
    Ok(())
}

async fn run_serve(host_cfg: HostConfig, allow_no_docker: bool) -> Result<()> {
    // Single-instance file lock per SPEC.md L417.
    let lock_path = host_cfg.server.database_path.with_extension("lock");
    if let Some(parent) = lock_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let lock_file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .with_context(|| format!("failed to open instance lock {}", lock_path.display()))?;
    lock_file
        .try_lock_exclusive()
        .context("another factory serve instance is already running")?;

    let ledger = SqliteLedger::connect(&host_cfg.server.database_path).await?;
    let redactor: Arc<dyn factory_traits::Redactor> = Arc::new(DeterministicRedactor::new());
    let keep_awake: Arc<dyn factory_traits::KeepAwake> = Arc::new(OsKeepAwake::new());
    let metrics = FactoryMetrics::new();
    let (events_tx, _) = broadcast::channel(256);

    let sandbox = BollardSandbox::connect_local(&host_cfg.images.egress_proxy)?;
    let selftest = match sandbox.self_test().await {
        Ok(rep) => rep,
        Err(e) if allow_no_docker => {
            warn!(error = %e, "Docker unavailable; continuing due to --allow-no-docker");
            factory_core::SelfTestReport {
                all_passed: false,
                checks: vec![factory_core::SelfTestCheck {
                    name: "docker_daemon_ping".into(),
                    passed: false,
                    details: e.to_string(),
                }],
            }
        }
        Err(e) => return Err(e),
    };

    for c in &selftest.checks {
        metrics
            .sandbox_selftest_ok
            .get_or_create(&CheckLabel {
                check: c.name.clone(),
            })
            .set(if c.passed { 1 } else { 0 });
    }

    if !selftest.all_passed && !allow_no_docker {
        bail!("sandbox self-test failed; refusing to start factory serve");
    }

    // Images must exist before a runner is registered: a runner without its image
    // would win routing and then fail every run as an infra error.
    let mut images_present = std::collections::HashMap::new();
    for image in [
        &host_cfg.images.claude,
        &host_cfg.images.codex,
        &host_cfg.images.copilot,
        &host_cfg.images.antigravity,
    ] {
        images_present.insert(image.clone(), sandbox.image_exists(image).await);
    }

    let sandbox_arc: Arc<dyn Sandbox> = Arc::new(sandbox);
    if selftest.all_passed {
        let _ = sandbox_arc.reap_orphans().await?;
    }

    let default_policy = PolicyConfig::default();
    let mut router = CapacityRouter::from_configs(&host_cfg, &default_policy);

    let claude_hosts = host_cfg
        .egress
        .providers
        .get("anthropic")
        .cloned()
        .unwrap_or_else(|| vec!["api.anthropic.com".into()]);
    let codex_hosts = host_cfg
        .egress
        .providers
        .get("openai")
        .cloned()
        .unwrap_or_else(|| vec!["api.openai.com".into()]);

    let copilot_hosts = host_cfg
        .egress
        .providers
        .get("github")
        .cloned()
        .unwrap_or_else(factory_policy::default_copilot_hosts);

    let candidates: Vec<(&str, &String, Arc<dyn Runner>)> = vec![
        (
            "claude",
            &host_cfg.images.claude,
            Arc::new(ClaudeCodeRunner::new(
                &host_cfg.images.claude,
                claude_hosts,
                None,
                None,
            )),
        ),
        (
            "codex",
            &host_cfg.images.codex,
            Arc::new(CodexRunner::new(
                &host_cfg.images.codex,
                codex_hosts,
                None,
                None,
            )),
        ),
        (
            "copilot",
            &host_cfg.images.copilot,
            Arc::new(CopilotRunner::new(
                &host_cfg.images.copilot,
                &host_cfg.copilot.model,
                copilot_hosts,
                None,
                None,
            )),
        ),
    ];
    let mut runners: Vec<Arc<dyn Runner>> = Vec::new();
    for (id, image, runner) in candidates {
        if !host_cfg.runners.is_enabled(id) {
            continue;
        }
        if images_present.get(image).copied().unwrap_or(false) {
            info!(runner = id, image = %image, "registered runner");
            runners.push(runner);
        } else {
            warn!(runner = id, image = %image, "runner enabled but its image is missing; not registered (build it from docker/)");
        }
    }
    if host_cfg.runners.is_enabled("antigravity") {
        warn!("runner 'antigravity' is enabled but not implemented yet; not registered");
    }
    if runners.is_empty() {
        warn!("no runners registered; work items will wait until a runner is available");
    }
    let caps: Vec<_> = runners.iter().map(|r| r.caps()).collect();
    for dropped in router.disable_unavailable_local_roles(&caps) {
        warn!(runner = %dropped, "configured local model role has no registered runner; Trivial tasks use frontier runners, PiiData waits for a human");
    }

    let mut intake_adapters: Vec<Arc<dyn IntakeAdapter>> = Vec::new();
    let mut tracker: Option<Arc<dyn Tracker>> = None;
    if let Some(ref gh_cfg) = host_cfg.github {
        match GitHubAppClient::from_config(gh_cfg.clone()) {
            Ok(client) => {
                let client = Arc::new(client);
                intake_adapters.push(Arc::new(GitHubIntakeAdapter::new(
                    Arc::clone(&client),
                    host_cfg.clone(),
                    ledger.clone(),
                    Arc::clone(&redactor),
                )));
                tracker = Some(Arc::new(GitHubTracker::new(
                    client,
                    host_cfg.clone(),
                    ledger.clone(),
                    Arc::clone(&redactor),
                )));
            }
            Err(e) => warn!(error = %e, "GitHub App client disabled due to config error"),
        }
    }

    let coordinator = Arc::new(Coordinator {
        host_cfg: host_cfg.clone(),
        default_policy,
        ledger: ledger.clone(),
        sandbox: sandbox_arc,
        router,
        runners,
        intake_adapters,
        tracker,
        keep_awake,
        redactor: Arc::clone(&redactor),
        events_tx: events_tx.clone(),
    });

    let api_state = ApiState {
        ledger,
        metrics,
        redactor,
        selftest,
        max_runs_per_day: host_cfg.budget.max_runs_per_day,
        events_tx,
    };
    let app = build_readonly_router(api_state);

    let listener = tokio::net::TcpListener::bind(&host_cfg.server.bind)
        .await
        .with_context(|| {
            format!(
                "failed to bind loopback HTTP API on {}",
                host_cfg.server.bind
            )
        })?;
    info!(bind = %host_cfg.server.bind, "factory serve read-only API & /metrics listening");

    let poll_interval = Duration::from_secs(host_cfg.server.poll_interval_secs.max(5));
    let coord_loop = Arc::clone(&coordinator);
    let bg = tokio::spawn(async move {
        let worker = WorkerId::new("factory-broker");
        loop {
            let _ = coord_loop.poll_intake().await;
            let _ = coord_loop.tick_once(&worker).await;
            tokio::time::sleep(poll_interval).await;
        }
    });

    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;

    bg.abort();
    drop(lock_file);
    Ok(())
}
