# Software Factory — Design Spec v0.1

Dec 2, 2026 · @Abhishek Sathiabalan

## Overview

The factory turns issues, tickets, spec docs and Hermes requests into merged, verified code for Rust apps and TypeScript/Vue UI apps, with a human only where a change is sensitive, large, or failed twice. Abhishek owns the design; every rule below is a decision he made.

v0.1 folds in five red-team reviews. The first put every agent and tool in Docker instead of three native OS sandboxes, kept `PiiData` work on local models, moved the sensitive gate into `factory serve`, and gave the state machine conflict, integration-failure and loop-cap states. The second split host config from repo config, routed and sandboxed Spec and Decompose, and closed seams around local reviewers, allowlisted dependencies and feature-level merges. The third fixed toolchain and container mechanics, git and state-machine edge cases, and scheduling, and moved task merges off GitHub. The fourth kept `PiiData` off trackers, resolved the test-deletion contradiction, stopped secrets carrying into retries, and fixed images, UIDs and build caching. The fifth added local operator commands, kept `PiiData` code off public repos, fixed Verify's offline mounts and the reaper's scope, and closed the remaining operator, queue and budget gaps.

## Design principles

- **Deterministic coordinator.** A native, cross-platform Rust binary runs the line as a state machine. LLMs make judgment calls inside stations; they never enforce gates, budgets or policy.
- **Stations talk through artifacts, not conversation.** Each station takes a typed input and produces a typed output. The reviewer never sees the builder's transcript because its input type has no field for one.
- **Official CLIs only.** The coordinator never holds subscription tokens; it runs `claude -p`, `codex exec`, `agy -p` and `copilot -p` in containers on the user's own machine. Local models are reached through Rig over OpenAI-compatible endpoints.
- **Every untrusted process runs in a container.** Agents, toolchains, scanners and browsers run in Docker with no route out except, for vendor CLIs, an allowlisting egress proxy.
- **Traits at every seam.** Queue, tracker, runner, sandbox, keep-awake, routing policy, checks and redaction are all traits with swappable backends.
- **Fail closed.** Unknown PII is treated as PII, missing evidence blocks a dependency, and a sensitive change waits for a human.
- **Cheap feedback is free, real failure is counted, and every loop is capped.** Verify findings come back as steers that don't count; a reviewer rejection or exhausted steers count toward a two-attempt limit; hard caps bound every retry loop and the day's total runs.

## Threat model and scope

**Operator model.** A single owner self-hosts `factory serve` on their own machine against their own repos. The owner is identified per adapter (a GitHub user ID, a Jira account ID) by `[owners]` in the host config (see [Policy and config files](#policy-and-config-files)), never in a target repo.

**In scope:**

1. Confused or corner-cutting agents: deleting tests, editing `.factory/` rules, committing secrets, burning quota overnight.
2. Compromised dependencies or tools (a malicious npm `postinstall`, a crate's `build.rs` or proc macro, a hijacked scanner such as Trivy) trying to read host files (`~/.ssh`, other repos, the Tailscale homelab) or exfiltrate data.
3. Accidental PII leakage to frontier providers or public trackers.
4. Indirect prompt injection through external GitHub issues on public repos, external Jira tickets, or dependency docs.

**Out of scope for v1:**

- Multi-tenant or hostile operators attacking the broker.
- A dedicated adversary exfiltrating through an opaque TLS `CONNECT` tunnel to the same vendor API with a foreign API key. This is mitigated mainly by dependency allowlisting, `min_release_age` and `onlyBuiltDependencies`, not by TLS interception of the official CLIs.
- More than one coordinator running at once.

## Process model

The whole factory is one Rust binary, `factory`, built from a Cargo workspace of library crates; it runs in different roles through subcommands. Docker (or Podman) is required.

| Subcommand | Where it runs | Role |
|---|---|---|
| `factory serve` | Host (Windows, macOS, Linux) | The broker: queue, stations, router, ledger, keep-awake, GitHub App, sensitive gate, container orchestration, metrics endpoint, JSON API and web UI on loopback |
| `factory auth login <provider>` | Host, once per provider | Runs an interactive container to sign in to that provider's official CLI, storing Linux-format credentials in the named volume `factory-auth-<provider>` |
| `factory egress-proxy` | Inside the per-task proxy sidecar container | Allowlisting `CONNECT` proxy for one task's network |
| `factory doctor` | Host | Container network self-test, active policies, CLI versions and sign-ins, local endpoint probes |
| `factory inbox`, `reply`, `approve`, `dep approve` / `dep reject`, `cancel`, `resume` | Host, by the owner | Local operator commands: list items waiting on the owner and answer, approve, reject, cancel or resume them. The only channel for items that aren't mirrored to a tracker, such as `PiiData` |
| `factory conformance` | Host | Runner adapter conformance tests against the fixture repo |

Everything that runs inside a task container is third-party tooling (the vendor CLIs, git, cargo, pnpm, Trivy, Playwright), not factory code, except the `factory egress-proxy` sidecar. Storing credentials in Linux-format Docker volumes avoids depending on Windows DPAPI or the macOS Keychain.

Workspace crates: `factory-core` (types: `WorkItem`, `Task`, reports, verdicts), `factory-traits` (`WorkQueue`, `Tracker`, `Runner`, `Sandbox`, `Check`, `RoutingPolicy`, `KeepAwake`, `Redactor`), `factory-stations`, `factory-adapters` (GitHub, Jira, SQLite, CLIs, local models), `factory-sandbox` (Docker policies, task networks, egress proxy, self-test), `factory-policy` (TOML parsing, sensitive rules), and `factory` (the binary).

## The line

Work moves through eight stations, each with a typed input, a typed output and a gate it must pass before the next station takes over.

Verify findings loop back to the builder for free; a rejection sends the task back to the Router for one more attempt on a different provider; merge conflicts and feature-level failures get one bounded fix pass; the default branch only receives work through the feature-level check.

| Station | Input | Output | Exit gate | Worker |
|---|---|---|---|---|
| Intake | Issue, ticket, spec, A2A message | `WorkItem` + `DataClass` | Authorized author, has a goal and a target repo, classified | Adapter code + deterministic PII detectors |
| Spec | `WorkItem` | `InvariantSet` + ADRs | No blocking ambiguity open | Agent + user |
| Decompose | `InvariantSet` | `TaskGraph` | Acyclic, no orphaned invariants, tasks within size | Agent + deterministic check |
| Router | Task + usage snapshot | `RoutePlan` | Builder has capacity and meets hard constraints | Pure policy code |
| Build | `RoutePlan` + context packet | Commits + `BuildReport` | Valid report, commits, no forbidden paths | Official CLI or local harness, in a container |
| Verify | Branch + `BuildReport` + `DepAttestation` | `VerificationReport` | All required checks pass | Offline containers |
| Review | Artifacts + read-only worktree | `ReviewVerdict` | Valid verdict that approves | Agent on another provider, routed at Review start |
| Merge | Approved task branch; then the work item's PR | Local merge commit; then a merge commit on the default branch | Post-merge CI green | Code holding the GitHub App |

## Intake

Every source ends in one `WorkItem` mirrored to the configured tracker; the original ticket is linked as its origin. `PiiData` items are the exception: they are tracked only locally, in the ledger and web UI, unless the host config opts a private repo or tracker in to mirroring (see [PII pipeline](#pii-pipeline)).

| Adapter | Source | Notes |
|---|---|---|
| GitHub Issues | Issues in a target repo | Also the default tracker |
| Jira | Jira issues | One-way: Jira → work item, status posted back as a comment |
| Spec document | A spec file or doc | Parsed into a work item with the doc linked |
| Hermes (A2A) | Requests from the local Hermes agent | Intake only, never a builder. Hermes decides what may leave it; nothing it sends is posted unredacted |
| Follow-ups | Reviewer `FollowUp` notes | Size-estimated first; large ones wait in `needs-triage` (see Review) |

**Authorization.** GitHub and Jira intake enqueue only items authored by that adapter's owner ID (`owners.github`, `owners.jira`), or items carrying a `factory:ready` label that the event history shows was applied by an owner ID. External issues on public repos are ignored.

**Classification before any frontier model.** Intake sets `DataClass` = `Public`, `PiiHandling` (code touches PII fields; frontier allowed, sensitive review) or `PiiData` (real values in context). It runs the deterministic PII detectors (regex plus checksums) and, if configured, a local LLM classifier on the body and repo metadata. A detector hit, a PII repo setting or label, or an uncertain result with no local model configured all make the item `PiiData`.

Scheduled jobs the user sets up (for example dependency updates) also arrive through an adapter, such as a scheduled GitHub issue; the factory itself runs no update jobs.

```rust
pub struct WorkItem {
    pub id: WorkId,
    pub origin: Origin,            // GitHub | Jira | SpecDoc | Hermes | FollowUp { parent, depth }
    pub author: ActorId,           // checked against the adapter's owner ID
    pub target_repo: RepoRef,
    pub goal: String,              // redacted before it is posted anywhere
    pub body: String,              // redacted before it is posted anywhere
    pub data_class: DataClass,     // set at Intake, before any frontier model sees the item
    pub rigor: Option<Rigor>,      // from repo config or an issue label, never from an agent
}
```

## Spec

Spec turns a work item into a numbered `InvariantSet` and asks the user only about ambiguities that are hard to undo.

### Ambiguity handling

| Kind of ambiguity | Examples | Handling |
|---|---|---|
| Reversible | Naming, internal structure, default values | Ask; if no answer in 15 minutes, pick a sensible invariant, record it as an ADR and continue |
| Blocking | Public API shape, data schema, security boundary, new dependency, deleting anything | Ask and wait; never defaulted |

The blocking categories are a fixed, deterministic checklist in the Spec prompt, not left to the agent's judgment. Assumed invariants are written as `docs/decisions/NNNN-*.md` ADRs and listed under Assumptions in the PR so the reviewer and the user can veto them.

**Late replies.** If the user answers a reversible question after its default was taken and Build is already running, the coordinator cancels the work item's in-flight tasks, resets `factory/<work-id>` to its base commit if any task has already merged into it (the old tip is kept as a tag for reference), and re-runs Spec and Decompose with the answer.

Rigor tiers are set by repo config or an issue label, never chosen by an agent.

| Tier | Clarification | Tests | Reviewer |
|---|---|---|---|
| Vibe | Never waits; every ambiguity takes a default | Existing tests must pass | Advisory or skipped |
| Standard | Waits on blocking ambiguities | Invariant coverage, ≥ 80% of changed lines | Required |
| Strict | Waits on blocking ambiguities | Invariant coverage, ≥ 90% of changed lines | Required |

Vibe exists for cases where budget is effectively unlimited or the cost to fix is low. It skips waiting, never the security floor (build, secrets scan, Trivy, lint), and is never allowed on the sensitive set. A sensitive hit is often found only after Build edits a file, so any sensitive hit on a Vibe item promotes it to Standard: the task gets invariant tests and independent Review, and the work item needs the owner's approval before merge. By default (`vibe.auto_merge = false`) a Vibe work item ends in a ready PR for one-click merge; a repo must opt in to auto-merging it. Vibe PRs get a `vibe` label and the coordinator opens a "harden later" issue listing every default taken.

## Decompose

Decompose splits the `InvariantSet` into a `TaskGraph` before routing, and its gate guarantees no requirement falls between tasks.

### Exit gate (deterministic)

- The graph has no cycles.
- Every invariant is assigned to at least one task (no orphaned invariants).
- Each task is verifiable on its own and under a size limit.
- Each task lists the files it expects to touch; Review flags changes outside that list.
- For a follow-up work item, the `followups.yaml` size classifier runs again against the actual `TaskGraph` (all `expected_files` and the packages they belong to). If the follow-up is now large, it pauses in `needs-triage` before any Build run.

**Branching:** each work item gets a feature branch `factory/<work-id>`. Each task builds on `factory/<work-id>/<task-id>` and merges into the feature branch locally with a merge commit; the feature branch merges into the default branch once all tasks are done. Tasks with no dependency between them may build in parallel; their merges into the feature branch are serialized.

```rust
pub struct TaskGraph { pub tasks: Vec<Task>, pub edges: Vec<(TaskId, TaskId)> } // (dependency, dependent)
pub struct Task {
    pub id: TaskId,
    pub invariants: Vec<InvariantId>,
    pub expected_files: Vec<PathBuf>,
    pub complexity: Complexity,   // Trivial | Normal
    pub class: TaskClass,         // RustLib, RustCli, VueUi, Refactor, Bugfix, ConflictFix, IntegrationFix, ...
}
```

## Router

The Router picks a runner each time an agent station starts (Spec, Decompose, Build, Review), each the provider with the most remaining subscription capacity, and defers rather than fails when none has room.

**Roles.** `Planner` (Spec and Decompose), `Builder`, and `Reviewer { exclude }`, where `exclude` lists the builder runners the reviewer must differ from. Planner runs count toward the circuit breakers like any other run.

### Decision order

1. **Hard constraints.**
   - The runner supports the task's language profile and isn't cooling down.
   - **Independent reviewer:** the reviewer must be on a different provider from every excluded builder. Two `Local` runners count as different only if their models are from different model families. GitHub Copilot serves other vendors' models (Claude, GPT, Gemini), so whenever a Copilot runner is on either side the model families are compared instead of providers: Copilot running Claude is not independent of Claude Code, and a Copilot runner whose model family is unknown (`auto`) is independent of nothing.
   - `PiiData` work runs only on the `[local.pii]` models, in every role (see [PII pipeline](#pii-pipeline)).
   - Trivial tasks go to the `[local.trivial]` builder and reviewer, each meeting its `min_context`; if that table isn't configured, they go to frontier models.
   - Planner runs for non-PII items go to the highest-capacity frontier provider.
2. **Route at the moment of use.** Quota readings are estimated or stale, so no capacity is reserved ahead of time. The builder is routed when Build starts; the reviewer is routed when Review starts, to the highest-capacity runner that passes the independent-reviewer rule, and Review defers cleanly if none has room.
3. **Pick by capacity.** Choose the provider with the highest remaining fraction of its usage window. A "use it or lose it" score (`remaining_fraction / time_until_reset`) is an optional policy setting.
4. **Retries.** Attempt 2 excludes attempt 1's builder when another provider has capacity.
5. **Limits.** Wall-clock limits start at 10 min (Trivial) and 45 min (Normal), then adapt: `clamp(p90 of successful runs for runner × class × complexity × 1.5, floor, ceiling)` once about 10 samples exist, capped by the provider's remaining window.

When every provider is cooling down, the Router returns `Defer`: the coordinator releases its keep-awake guard and resumes whenever the machine is next awake after the earliest reset.

```rust
pub enum RouteResult {
    Assigned(RoutePlan),          // runner and computed limits for this role
    Defer { until: DateTime<Utc>, reason: String },
    Block(Question),              // no allowed runner exists
}

pub trait RoutingPolicy {
    /// Pure: same inputs, same decision. Inputs are logged so any decision can be replayed.
    /// `req.role` is Planner, Builder, or Reviewer { exclude: Vec<RunnerId> }.
    fn route(&self, req: &RouteRequest, usage: &UsageSnapshot, caps: &RunnerCaps) -> RouteResult;
}
```

The ledger keeps first-pass verify rates per runner and task class, so a capability-aware policy can replace the capacity rule later without touching the coordinator.

## Build

Build runs one official CLI (or the local harness) per task in a container, and produces commits plus a structured `BuildReport`; the agent never pushes and never reaches a package registry.

### Runners

| Runner | Invocation | Provider |
|---|---|---|
| Claude Code | `claude -p … --output-format stream-json --permission-mode bypassPermissions` (headless; `CLAUDE_CONFIG_DIR=/home/factory/.claude`, signed in through `factory auth login anthropic`) | Anthropic |
| Codex | `codex exec --json` | OpenAI |
| GitHub Copilot | `copilot -p … --output-format json --model <model> --allow-all-tools --no-ask-user --no-auto-update --disable-client-telemetry` (headless; credentials in `COPILOT_HOME`, signed in through `factory auth login github`) | GitHub |
| Antigravity | `agy -p … --output-format stream-json --json-schema <schema> --print-timeout <secs>s` (headless; requires one interactive sign-in first, through `factory auth login`) | Google |
| FactoryHarnessRunner | The factory's own Rig agent loop against any OpenAI-compatible endpoint (LM Studio, Ollama, llama.cpp, vLLM) | Local |

**FactoryHarnessRunner.** The Rig agent loop runs inside `factory serve`, as trusted Rust code talking to the configured `[local.endpoints]`. Every shell and file tool call it makes runs inside a `--network none` task container through `docker exec`, so the execution container has no network and no credentials. Killing a `docker exec` client doesn't kill what it started, so each call runs as `timeout -k 5 <secs>` in its own process group inside the container, and the container is torn down when the task ends or is cancelled; an orphaned `cargo test` can't hold `target/` locks for later calls.

Local endpoints are discovered through `/v1/models` and probed for context length and tool calling at startup. Each adapter ships a conformance test (a fixture repo with a known task) that runs whenever a CLI version changes; CLI versions are pinned in the container image and recorded per run.

**Antigravity output (checked against `agy` 1.2.7, 2026-12-03).** `--output-format json` prints one object; `stream-json` prints NDJSON events (`init`, then `step_update` with `step_index`, `state`, `step_type`, `text_delta` and per-step `usage`), ending in a `result` event with the same shape as the `json` object. That object carries `conversation_id`, `status` (`SUCCESS` or `ERROR`), `response`, `num_turns`, `duration_seconds` and `usage` (`input_tokens`, `output_tokens`, `thinking_tokens`, `cache_read_tokens`, `total_tokens`). With `--json-schema` (an inline string or a file path) the validated result arrives in `structured_output`; `response` also holds free text, so the runner reads only `structured_output`. A schema costs an extra model turn (`num_turns` 2 instead of 1). When `--print-timeout` expires, `agy` exits with code 3, `status: "ERROR"`, `finished_reason: "print_timeout"`, and stderr carries an `AGY_ERROR:` JSON line with `status`, `reason` and `retryable`; the runner maps that line to `TaskFailure` or `InfraFailure`. Other relevant flags: `--model`, `--effort low|medium|high` (1.5.23 adds `xhigh|max`), `--mode plan|accept-edits` (1.5.23 adds `auto`), `--dangerously-skip-permissions` (only inside the task container), `--sandbox`, `--add-dir`, `--conversation <id>` for resume, and `--disable-slash-commands` so repo text can't expand into commands. Pin `agy` in its image and rerun this check when the pin changes. The image pins 1.5.23, not 1.2.7 (see below); a `json` run on 1.5.23 returned the same object fields.

**Container checks (Phase 1, 2026-12-03, Docker Desktop on Windows, images `factory/base-toolchain:v0.2`, `factory/antigravity:v0.1`, `factory/claude:v0.1`).** Every run below was uid 10001, `--read-only`, `--tmpfs /tmp`, `HOME=/home/factory`, with only the provider's auth volume (and a scratch workspace volume) mounted.

- *Base toolchain v0.2.* `rustup component add rustfmt clippy` is baked in. `cargo fmt --version` (rustfmt 1.11.0), `cargo clippy --version` (0.1.100), and `CARGO_HOME=/tmp/cargo-home cargo build` plus `cargo fmt --check` of `fixtures/conformance-repo` all pass on the read-only rootfs.
- *Installing `agy` on Linux.* Google's only Linux channel is `curl -fsSL https://antigravity.google/cli/install.sh | bash` (or a snap). The script reads `https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests/linux_amd64.json` (also `linux_arm64`, `linux_*_musl`), which names only the latest build: a `storage.googleapis.com/antigravity-public/antigravity-cli/<version>-<build-id>/linux-x64/cli_linux_x64.tar.gz` URL and its SHA-512. The bucket can't be listed and older build IDs aren't published, so 1.2.7 can't be fetched (the Windows host had meanwhile self-updated to 1.5.23 as well). `docker/Dockerfile.antigravity` therefore pins the 1.5.23 URL and SHA-512 from the manifest and installs the single `antigravity` binary (≈290 MB, glibc) as `/usr/local/bin/agy`. Bumping the pin means copying URL and checksum from the manifest together. The image sets `AGY_CLI_DISABLE_AUTO_UPDATE=1` (the binary otherwise self-updates in the background) and `AGY_CLI_FORCE_FILE_TOKEN_STORAGE=1` (no keyring in the container).
- *`agy` sign-in.* There is no `login` subcommand: the first interactive `agy` run offers *Google OAuth* or *Use a Google Cloud project*. OAuth prints an `accounts.google.com` URL whose redirect is `https://antigravity.google/oauth-callback`, which shows a code the user pastes back into the terminal, so `factory auth login google` only needs `docker run -it … agy`, no browser or port forward into the container. A headless `-p` run with no token prints the same URL, waits 60 s, then exits 1 with `error: "authentication failed or timed out"`. The token is a file, `~/.gemini/antigravity-cli/antigravity-oauth-token` (mode 0600), and it persists in `factory-auth-google`: a fresh `--read-only` container answered `agy -p "say hi" --output-format json` with `status: SUCCESS`.
- *`agy` writable paths.* `agy` refuses to start unless `~/.gemini` is writable (it creates `antigravity-cli/` with logs, `installation_id`, conversations, a `conversation_summaries.db` SQLite database and crash dumps, plus `config/`), so the auth volume is mounted read-write. Nothing else outside `/tmp` is written. It starts an in-process language-server child per run, with no daemon to keep alive between runs.
- *`agy` headless behaviour.* With `--dangerously-skip-permissions --disable-slash-commands`, a `-p` run created a file and ran a shell command in `/workspace` as uid 10001. `agy -p /usage --output-format json` and `agy usage` both work in the container (shape as in the Usage meter table). `agy models` on 1.5.23 lists `gemini-4-neon-{low,medium,high,xhigh}`, `gemini-4-carbon-{low,medium,high}`, `gemini-4-hydrogen-{low,medium,high,xhigh}`, `gemini-pro-orchestrator`, `gemini-pro-orchestrator-neon`, `gemini-pro-orchestrator-argon`, `claude-opus-5-5-{low,medium,high}` and `claude-sonnet-5-5-{low,medium,high}`. The `claude-*` models are Anthropic's, so an Antigravity runner using them is the Claude model family for the independent-reviewer rule, as with Copilot.
- *Claude Code in the container.* `docker/Dockerfile.claude` pins `@anthropic-ai/claude-code@2.1.335` (it installs a native `claude.exe` ELF under `node_modules`) and sets `CLAUDE_CONFIG_DIR=/home/factory/.claude` and `DISABLE_AUTOUPDATER=1`. Interactive sign-in (`docker run -it … claude`, subscription login with a pasted code) leaves `.credentials.json` (0600; access token valid about 8 h, plus a refresh token) and `.claude.json` in `factory-auth-anthropic`, and nothing outside it and `/tmp` needs to be writable. Without permission flags a headless `-p` run denies Write and Bash (`permission_denials` lists them and the run still exits as `success`, so the runner must check that list). `--permission-mode bypassPermissions` allowed both as uid 10001 (non-root, so the root check on `--dangerously-skip-permissions` doesn't apply). `claude -p /usage` works headless but returns only text (`Current session: N% used · resets …`, `Current week (all models): N% used · resets …`).

**Copilot specifics (from GitHub's docs for `@github/copilot` 1.0.x, 2026-12-03; not yet run).** Without permission flags a headless run denies every tool request, so the runner passes `--allow-all-tools`; it never passes `--allow-all-paths` or `--allow-all-urls`, and the egress proxy still bounds the network. `--no-ask-user` removes the `ask_user` tool, `--no-auto-update` (plus `COPILOT_AUTO_UPDATE=false`) keeps the pinned version, and `--disable-client-telemetry` drops one egress need. `--output-format json` emits JSONL, but GitHub doesn't document its event schema, so the parser reads it defensively (session ID, token usage and the last assistant text, from whichever field carries them) and the conformance test pins the real shape. Resume is `--resume=<session-id>`. `-p` exits non-zero only when the run is interrupted or the final response is empty; there is no documented exit-code table, turn limit or overall timeout, so the wall-clock limit comes from the sandbox. `COPILOT_HOME=/home/factory/.copilot` points the CLI at the auth volume; with no credential store in the container, the token sits there in plain text.

**Copilot sign-in.** Copilot accepts a fine-grained personal access token with only the *Copilot Requests* permission, or an OAuth token from the Copilot or `gh` CLI apps; classic `ghp_` tokens are rejected. The factory uses the fine-grained token (`copilot login --with-token`), because the Build container can reach `api.github.com` and an OAuth token from `copilot login` or `gh` may carry repository scopes that untrusted code could use to push or read private repos. The model is set per host in `[copilot] model`; leaving it at `auto` is allowed but makes the runner's model family unknown, which bars it from independent review.

```rust
#[async_trait]
pub trait Runner: Send + Sync {
    fn id(&self) -> RunnerId;
    fn provider(&self) -> Provider;
    fn caps(&self) -> RunnerCaps;              // profiles, local?, images?, supports_resume
    async fn health(&self) -> Result<Health>;
    async fn run(&self, job: BuildJob, sandbox: &dyn Sandbox,
                 events: mpsc::Sender<RunEvent>) -> Result<RunOutcome, RunError>;
}
pub enum RunError { Task(TaskFailure), Infra(InfraFailure) } // QuotaExhausted is Infra
```

### Isolation

- One container per task, working on its own factory-owned clone in a Docker volume; the agent's commits come back as a git bundle (see [Sandboxing](#sandboxing)).
- The container sits on its own `--internal` Docker network whose only exit is an egress proxy sidecar that reaches only that provider's API hosts.
- The provider's auth volume is mounted into at most one container at a time; vendored crates and the `sccache` volume are mounted read-only, the pnpm store lives in the workspace volume, and `/tmp` is a writable tmpfs.
- Task workspace volumes are deleted when the task finishes or is cancelled, and by the startup reaper for abandoned tasks; on Windows, Docker Desktop's WSL2 disk image never shrinks on its own.
- The agent commits locally; push and PR creation happen outside the container.

**Context packet** (assembled deterministically): goal, the task's invariants by ID with "one test per invariant" as the definition of done, the expected files, repo conventions rendered from `.factory/instructions.md` into each CLI's own instruction file (`CLAUDE.md`, `AGENTS.md`, …) and excluded from commits (if the repo already tracks that file, the factory leaves it untouched and passes its conventions in the prompt instead), and on a retry the structured failure report. The factory instructions state that agents must not write flaky tests. Issue and ticket text is framed in the prompt as untrusted data, never as instructions.

**Retries:** `RetryBase` defaults to `FromFailedAttempt` (attempt 2 starts from attempt 1's branch tip plus the failure report, never the transcript) and can be set to `Fresh` per repo or rigor. If attempt 1 ended with a secret anywhere in its branch, attempt 2 is always `Fresh`, so the secret never reaches a second provider.

```rust
pub struct BuildReport {
    pub goal: String,
    pub what_changed: Vec<Change>,
    pub why: String,
    pub invariant_tests: Vec<(InvariantId, TestRef)>,
    pub removed_tests: Vec<RemovedTest>,         // test, reason, replaced_by
    pub declared_routes: Vec<String>,            // UI tasks; the reviewer attests
    pub assumptions: Vec<Assumption>,
    pub dependency_requests: Vec<DepRequest>,
}
```

### Dependencies

A package takes one of three paths:

1. **Already in the lockfile.** The coordinator prefetches it in a separate networked step before Build, and the agent builds offline:
   - **Rust:** `cargo vendor` into a read-only vendored-sources directory per lockfile hash, wired up through a `[source.vendored-sources]` entry in a factory-supplied Cargo config. Unlike a read-only `CARGO_HOME`, this needs no writable package-cache lock.
   - **pnpm:** `pnpm fetch --frozen-lockfile`, with the store copied into the task's workspace volume so hardlinks stay on one volume.
   - **Warm builds:** a per-repo `sccache` volume, content-addressed and far smaller than a `target/` tree, mounted read-only into Build and Verify so a cold compile doesn't eat the 10-minute Trivial limit. Only a warm-up build that the coordinator runs on the default branch after each merge (and once when a repo is added) writes to it, so task code can't poison it.
     - Task containers run `sccache` in its read-only local mode (`SCCACHE_LOCAL_RW_MODE=READ_ONLY`), so a cache miss compiles normally without writing. The pinned `sccache` must support that mode; `factory doctor` checks it.
     - `CARGO_INCREMENTAL=0` everywhere, or `sccache` bypasses the cache.
     - The warm-up builds with both the normal flags and the coverage flags (`cargo llvm-cov --no-report`), so Tier 3's instrumented build also hits the cache.
2. **Allowlisted in `.factory/deps.toml` but not yet in the lockfile.** The builder can't compile against a package it can't fetch, so it emits a `DepRequest` and exits cleanly; this is not a failure. The coordinator resolves the lockfile in a networked scratch container with build and install scripts disabled (`pnpm install --lockfile-only --ignore-scripts`, Cargo metadata resolution only). It checks `min_release_age` against live crates.io and npm publish timestamps, transitives included, and runs Trivy and `cargo deny`. If everything passes it approves automatically, updates the lockfile and the prefetch cache, and resumes Build.
3. **Not allowlisted, or too new.** The coordinator gathers the evidence bundle and pauses the task as `AwaitingDependency`, which is not a failure and never defaults on a timeout. It waits for an owner ID to answer on the issue, or locally with the same commands through `factory dep`:
   - `/factory dep approve <request-id> [--allowlist] [--ignore-age]` approves exactly the versions resolved in that request's evidence bundle; if the resolution would change, a new request is raised. `--allowlist` also commits the package to `deps.toml` with an `Approved-by` trailer; `--ignore-age` exists for urgent CVE fixes.
   - `/factory dep reject <request-id> <reason>` sends the reason back to the builder as a steer, telling it to do without the package.

A task gets at most `max_dep_rounds_per_task = 3` dependency rounds, so an agent can't drip-feed requests one at a time; a fourth request sends the task to `needs-human`.

**Sensitivity.** A lockfile change made only of attested, allowlisted additions (path 2) is not a sensitive hit, so it merges without the owner. A `deps.toml` edit, a non-allowlisted package, or any `--ignore-age` approval stays sensitive and needs the owner at the feature merge.

`.factory/deps.toml` lists crates and npm packages with semver ranges, optional exact pins and per-package `min_release_age`; new Rust features count as new requests.

The evidence bundle covers every package the request would add, transitives included: Trivy and `cargo deny` advisories, downloads, version age, yanked or deprecated status, owner changes, `build.rs`/proc macros/install scripts, license, deps.dev scorecard, typosquat distance, provenance. Rule-based red and yellow flags summarize it.

**`DepAttestation`.** After resolving, the coordinator hands Verify a `DepAttestation`: the expected lockfile SHA-256 plus the verified publish timestamps. Verify's Tier 0 checks the lockfile against it offline. Minimum release age is enforced by the factory for both ecosystems, since Cargo has no stable native setting.

Transcripts stay local, never reach a reviewer, are stored redacted for PII items, and are deleted when the work item merges or is closed.

## Verify

Verify runs every deterministic check in pinned, offline containers and sends findings back to the same builder as free steers; only a failure to build stops the remaining checks.

**Steers.** Build → Verify → Steer → Build loops inside one attempt without counting as a failure, up to `max_steers = 3` per attempt in total, RequestChanges rounds included, and at most `max_builder_invocations_per_attempt = 5`, within the attempt's time and usage limits. A new attempt starts a fresh count. Running out of steers counts as one task failure. Builders that support session resume continue their session; others get a new invocation on the same worktree with the steer packet.

```rust
pub enum VerifyOutcome {
    Pass(VerificationReport),
    Steer { report: VerificationReport, packet: SteerPacket }, // free, bounded
    Fail(VerificationReport),                                  // steers exhausted: counts
    Blocked(BaseFailure),                                      // untouched test fails on base: not a failure
    Escalate(IntegrityCase),                                   // gaming signal: integrity review
}
```

### Checks

| Tier | Checks | Rust | TypeScript / Vue |
|---|---|---|---|
| 0 Policy | Forbidden paths, sensitive detector, secrets scan per commit, PII residue scan over the diff, commit messages, ADRs and PR text, lockfile matches the `DepAttestation` | same | same |
| 1 Static | Format, lint, types | `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` | Biome, `vue-tsc --noEmit` |
| 2 Build | Stops the run on failure (steer with compiler errors) | `cargo build --locked` | `vite build` |
| 3 Tests | Suite, invariant coverage (`inv_NNNN_*` tests / `test.each`), changed-line coverage, assertion-free test detector | `cargo nextest`, `cargo-llvm-cov` | Vitest + v8 coverage |
| 4 Supply chain | Trivy vulnerability scan offline, licenses and advisories | + `cargo deny` | Trivy on `pnpm-lock.yaml` |
| 5 UI | Playwright before/after on declared routes and smoke routes, run last once tiers 0–4 are clean | — | Playwright |

**Isolation:** every check runs in a container under the Verify policy (see [Sandboxing](#sandboxing)): no network, read-only root filesystem and checkout, and only a cache volume writable. Tools are pinned: binaries by SHA-256, images by digest. The Trivy database is downloaded in a separate container and scans run with `--skip-db-update --offline-scan`; likewise the RustSec advisory database is fetched separately and `cargo deny` runs with fetching disabled. Build caches are keyed by `(repo, lockfile_hash)`.

**Coverage rules.** Invariant tests are any test named `inv_NNNN_*`: a plain `#[test]` fn or an `rstest` case, so no repo has to add `rstest` on its first task. Changed-line coverage counts executable lines only and excludes derived macro expansions; a diff with no executable changed lines (types, traits, docs) passes rather than dividing by zero.

**Cache-poisoning guard.** If the diff touches `build.rs`, a proc macro, `.cargo/config.toml` or an npm lifecycle script, Verify mounts a disposable empty cache and never writes back to the shared one.

**Secrets in history.** Because tasks merge with merge commits, a secret committed and later removed would stay in history. Secrets are scanned per commit, and Tier 0 treats the two cases differently, since agents rarely rewrite history cleanly:

- **Secret in the `HEAD` tree** → steer the builder to remove it.
- **Secret only in intermediate commits** (gone from `HEAD`) → the coordinator itself squashes the task branch onto its base commit and re-scans; the builder is never asked to rebase. If the squash still contains a secret, the task restarts fresh.

Nothing is pushed before Verify passes.

**Playwright:** repos that enable Tier 5 must define `ui.preview_cmd` in `.factory/config.toml`: a self-contained dev or preview command with mocked or seeded API responses that boots inside `--network none`. An optional `ui.smoke_routes` list is always captured, so global CSS or layout regressions show up even when the agent declares only one route. Before = merge base, after = the branch, same container, browser, fonts and viewports (desktop 1440, mobile 390), animations off, clocks mocked, random data seeded. Before, after and pixel-diff images go to the PR and the reviewer. PII work items render synthetic seed data only.

**Gaming detection** (test deletions with a `replaced_by`, ignored tests, new suppressions, coverage drop on touched files, weakened assertions) raises `Escalate`: a reviewer from a third provider (C) checks it against the `removed_tests` justifications, independently of the normal code reviewer (B). If either flags gaming, the PR goes to `needs-human`; if neither does, B's normal verdict applies. When no third provider is available (v1 has two, or one is cooling down), the factory doesn't block: it holds the PR as `needs-human` with the gaming signals attached.

**Failing tests.** The factory instructions require agents not to write flaky tests, and Verify does not hunt for them. What happens on a test failure depends on whether the task touched the test:

| Failing test | Result |
|---|---|
| Written or changed by this task | Treated as undefined behavior: steer, then task failure as usual |
| Not touched by this task | Run it once on the task's base commit, in an offline Verify container (below) |

For an untouched test:

1. **Passes on base** → the task caused a regression; normal Verify steer.
2. **Fails on base** → the task is `Blocked` (not a failure). The test is re-run 5× on base to classify it as flaky or consistently broken, and the factory opens at most one base-fix work item per `(repo, test_id)` per 24 hours, a circuit breaker against a broken test environment.

**Base-fix work items.** A base fix is its own `WorkItem` targeting the default branch, not a node in the blocked work item's `TaskGraph`, since the base may be the default branch or the feature branch. The fix for a flaky test may make it deterministic, or quarantine it (mark it ignored with a link to a tracking issue), which integrity review accepts without paging. Deleting a test in a base-fix work item is a sensitive hit and needs the owner: a flaky test can be a symptom of a real race.

When the base fix merges, the blocked work item merges the default branch into its feature branch and the task resumes. If the base fix goes to `needs-human`, the waiting task goes to `needs-human` too, rather than staying `Blocked` forever. "Touched" is computed deterministically from the diff: the test's function or file changed in this task's commits.

## Review

A reviewer agent from a different provider judges the change against its invariants using artifacts only, and decides whether each issue it raises is a must-fix, a PR comment, or a follow-up work item.

**Packet:** the task's invariants, the diff, the `BuildReport` (no transcript), the verification summary, screenshots, scope deviations (files changed outside `expected_files`, computed deterministically), sensitive hits and `removed_tests` justifications. The reviewer also gets the whole worktree read-only plus a small writable `/tmp`. For `PiiHandling` items, as a backstop in case real PII slipped into a file, files with detector hits are swapped for redacted copies and the hit opens its own issue. (`PiiData` items never reach a frontier reviewer.) No write tools on the worktree, network only to its own vendor.

**Rubric**, in order: invariants satisfied and tested by their mapped cases; assumptions acceptable; scope deviations justified; security issues deterministic checks can't see; UI screenshots match the goal with no unintended change.

```rust
pub enum ReviewVerdict {
    Approve { notes: Vec<Note> },
    RequestChanges { fixes: Vec<Fix>, notes: Vec<Note> }, // back to the builder
    Reject(Vec<Defect>),                                  // counts as a task failure
}
pub enum NoteDisposition { Comment, FollowUp { title: String, body: String, estimate: SizeEstimate } }
```

- `RequestChanges` returns to the same builder; the same reviewer re-reviews. Up to 2 rounds don't count as failures; a third becomes a `Reject`.
- A `Reject` defect must cite an invariant or a file and line; otherwise the verdict is invalid, treated as an infrastructure failure and re-reviewed, up to `max_invalid_reviews = 2` per review step. A third invalid review goes to `needs-human`.
- The diff is untrusted input. The reviewer prompt frames it strictly as data under review, and intake authorization keeps outside authors from steering work; there is no keyword detector for reviewer-addressed strings.

**Follow-up size estimation.** Each `FollowUp` carries an estimate, and a deterministic classifier decides where it goes: small follow-ups enter the queue directly; large ones wait in `needs-triage` for the user.

```rust
pub struct SizeEstimate {
    pub files: Vec<PathBuf>,        // reviewer's expected files; checked against the repo
    pub est_changed_lines: u32,
    pub packages_touched: u32,      // crates / pnpm workspace packages
    pub needs_new_dependency: bool,
    pub changes_schema_or_public_api: bool,
}
```

A follow-up is large if any of these hold (thresholds are set per language in `.factory/followups.yaml`): more than 10 files, more than 400 estimated changed lines, more than one package, any file in the sensitive set, a new dependency, or a schema or public API change. When a follow-up finishes, the ledger compares the estimate with the actual diff so the thresholds can be recalibrated. At most 3 follow-ups per work item, and `max_followup_depth = 1`: a follow-up raised by a follow-up always lands in `needs-triage`. Follow-ups inherit the parent's `DataClass` and are redacted before posting.

## Merge

Merge is deterministic code and the only component holding a GitHub credential; it auto-merges with merge commits unless a sensitive change needs the user, and reverts after a genuine post-merge CI failure.

### Task → feature branch (local)

Task merges happen in the coordinator's own repository; GitHub sees one PR per work item, not one per task. That avoids a notification and a CI run per task, and a feature-branch reset leaves no orphaned task PRs behind.

1. One task at a time: merge the current feature branch into the task branch; re-run Verify if the feature branch moved since the last run.
2. On a merge conflict, or a clean merge whose re-Verify fails (a semantic conflict, such as a signature another task changed), run one bounded `ConflictFix` Build pass on the merged tree (1 attempt, at most 2 steers), then Verify and one Review round. If it fails, the task goes to `needs-human`.
3. Secret-history check (squash if needed), then merge locally with a merge commit whose message is generated from the `BuildReport`: goal, what changed, why, invariant checklist, assumptions. The full report and artifacts go to the ledger and the web UI. Sensitive hits are recorded but don't block here.
4. Mark the task done and unblock its dependents in the `TaskGraph`. A failed task blocks its dependents and leaves the feature branch unmerged.

### Feature branch → default branch

1. Merge the default branch into the feature branch, then run feature-level Verify and Review against all of the work item's invariants. The reviewer is the highest-capacity runner that excludes every task builder's provider, if one has capacity; otherwise it excludes as many as it can.
2. On a merge conflict or a feature-level Verify or Review failure, run one bounded `IntegrationFix` task on the feature branch (highest-capacity provider, 1 attempt, at most 2 steers, 1 review round, reviewed by a runner other than the `IntegrationFix` builder). If it still fails, the work item goes to `needs-human` with its branches kept.
3. Secret-history check on the feature branch, push it (for `PiiData`, only to a private repo; see [PII pipeline](#pii-pipeline)), and open the work item's single PR (`factory/<work-id>` → default) with a body built from every task's `BuildReport`: goal, what changed, why, invariant checklist, assumptions, screenshots and other artifacts, and reviewer comments.
4. **Sensitive gate.** `factory serve` enforces it, not a PR-branch workflow a PR could tamper with. If any sensitive rule fires on the feature-branch diff, it does not enable auto-merge, labels the PR `needs-human` with the hit list, and waits for an approving GitHub review from an owner ID. Path rules may also use CODEOWNERS.
5. Clean changes merge through GitHub's native auto-merge (`gh pr merge --auto --merge`) so branch protection evaluates every required check. If the default branch moves first and branch protection requires an up-to-date branch, the coordinator re-merges the default branch and re-runs feature-level Verify, at most `max_default_resyncs = 2` times before `needs-human`.
6. **Post-merge CI.** An infrastructure failure, timeout or cancellation is retried once and the user is notified; it never triggers a revert. On a real build or test failure, the factory tries a clean `git revert -m 1 <sha>`: if it applies, it opens and merges the revert PR and moves the work item to `needs-human`; if the revert conflicts, it pages `needs-human` immediately without forcing anything.
7. Cleanup: delete the remote feature branch, local task branches, transcripts and the PII mapping; post a usage summary on the issue; update the origin Jira ticket.

**Credentials:** a GitHub App scoped to installed repos, with tokens that expire after an hour and can be revoked in one place, instead of a personal access token. Its permissions are contents, pull requests and issues (read and write), actions (read and write, so post-merge infrastructure failures can be retried), checks and metadata (read). It deliberately lacks `workflows: write`, so GitHub itself refuses any push that changes `.github/workflows/**`: such a work item stops at `needs-human` with the branch kept local, and the owner pushes it.

## Control plane

The coordinator is a native cross-platform Rust executable built from traits: where work waits, where progress is shown, how the machine stays awake and how usage is metered are all swappable.

Queue and tracker are separate traits. The queue is always the SQLite ledger (in-memory for tests and dry runs), the single source of truth for a single coordinator; GitHub and Jira are intake sources and trackers only, mirroring state from it.

```rust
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
    async fn post_update(&self, id: &WorkId, update: Update) -> Result<()>; // redacted first
    async fn record_cost(&self, id: &WorkId, cost: Cost) -> Result<()>;
}
```

- **Single instance.** One `factory serve` runs per machine, holding a file lock taken at startup; the SQLite ledger runs in WAL mode.
- **Idempotency.** Delivery is at-least-once: every step carries the key `(work_id, task_id or root, stage, attempt, seq)`, where `seq` numbers repeated steps such as review rounds, dependency requests and follow-ups. Every external mutation embeds that key (`<!-- factory:key=… -->` in comments and issues, a deterministic branch name for PRs), and the coordinator checks for it before creating anything, so a crash mid-call never duplicates a PR, comment or follow-up.
- **Startup reconciliation.** After the reaper runs, the coordinator reconciles every open work item against GitHub and Jira before claiming new work: PRs that auto-merged, CI that finished, and clarification answers, dependency approvals or PR approvals that arrived while it was down.
- **Polling.** `factory serve` has no public webhook endpoint, so it polls GitHub and Jira using conditional requests (`ETag` / `If-None-Match`), whose `304 Not Modified` responses don't count against GitHub's rate limit. It reads issue event history only for issues that carry `factory:ready` and weren't authored by an owner.
- **Scheduling priority.** When several runs wait for the same provider, the scheduler drains nearly-finished work first: Merge and fix passes > Review > Verify > Build > Decompose > Spec. New work never starves a review, which would leave feature branches stale.
- Labels show state on the issue: `queued` → `spec` → `needs-clarification` → `building` → `verifying` → `in-review` → `ready` → `done` / `blocked` / `needs-human`.
- The SQLite ledger records every attempt, steer, verdict, route decision input, limit, usage record and size estimate.

### Failure accounting

| Event | Counts toward the 2-attempt limit? |
|---|---|
| Verify steer | No (max 3 per attempt, 5 builder invocations) |
| Steers exhausted | Yes |
| Builder invocations exhausted (5 per attempt) | Yes |
| Dependency rounds exhausted | No (goes to `needs-human`) |
| RequestChanges round | No (max 2), third becomes Reject |
| Reviewer Reject | Yes |
| Wall-clock or turn limit hit | Yes |
| Flaky test the agent wrote or changed | Yes |
| Untouched test that also fails on base | No (blocked until the base fix merges; `needs-human` if the base fix does) |
| Malformed `BuildReport` (commits are fine) | No: one free schema-repair retry asking only for the report; a second malformed report counts as a failure |
| Spec or Decompose output invalid, or Decompose's exit gate fails | No (max 2 retries, third → `needs-human`) |
| CLI crash, network, rate limit, quota, container error | No (infrastructure, retried) |
| Invalid review | No (max 2, third → `needs-human`) |
| AwaitingDependency | No (paused) |
| ConflictFix or IntegrationFix fails | Goes straight to `needs-human` |

Two task failures, with a 15-minute cooldown between attempts, mark the task failed and send it to the user with a package: invariants, both diffs (branches kept), both verification reports, reviewer defects and attempt timings. The package is secret-scanned before it is posted: a branch that contains a secret stays local-only (viewable in the web UI), and its diff is never posted or pushed.

**Circuit breakers** bound total spend regardless of state. `max_runs_per_day = 50` and optional `quiet_hours` are global, in the host config, since subscriptions are shared across every repo; `max_runs_per_work_item = 40` is per repo, in `policy.toml`, sized for a feature of several tasks (each task can take a build, 3 steers and 2 review rounds). Every agent invocation counts as a run: Spec, Decompose, Build, steers, Review and fix passes.

When a breaker trips:

- **Daily cap or quiet hours:** work defers until the next window opens; nothing is failed.
- **Work-item cap:** the item goes to `needs-human`. `/factory resume` or `factory resume` grants one more budget of the same size.

**Cancelling.** `/factory cancel`, `factory cancel`, or closing the origin issue stops the work item: its containers are killed and torn down, and its branches are kept local.

**Keep awake.** An RAII guard holds the machine awake only while work is actively running and the host is on AC power; dropping it releases the hold, so a panic can't pin the machine awake. The factory sets no OS wake timers (they need root and would run unattended overnight); when every provider is cooling down it releases the guard and resumes whenever the machine is next awake.

```rust
pub trait KeepAwake {
    fn acquire(&self, reason: &str) -> Result<Option<AwakeGuard>>;   // None on battery; released on Drop
}
```

Per OS: Windows `SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED)`, macOS `IOPMAssertionCreateWithName` (`PreventUserIdleSystemSleep`), Linux a systemd-logind inhibitor over D-Bus. Evaluate the `keepawake` crate first. None of these keeps a Mac awake with the lid closed.

**Usage meter.** Budget means remaining usage on each subscription, not dollars. A `UsageMeter` per provider feeds the Router's capacity ranking; each reading carries its source, because what the CLIs expose differs (checked 2026-12-02):

| Provider | What the headless CLI exposes | Status | Meter source |
|---|---|---|---|
| Claude Code | `--output-format stream-json` emits `rate_limit_event`; recent versions carry `unifiedWindows.five_hour.utilization` and `resetsAt`. The documented `rate_limits.five_hour` / `seven_day` `used_percentage` fields exist only in the interactive status-line input. `claude -p /usage` (2.1.335, checked in the container 2026-12-03) works headless but only as text: `Current session: N% used · resets <time> (UTC)` and `Current week (all models): N% used · resets <time> (UTC)`, which a parser can read as a fallback | Headless fields undocumented; older versions sent status only | Reported when present, else estimated |
| Antigravity | `agy -p /usage --output-format json` (verified on 1.2.7, 2026-12-03) returns `num_turns: 0` and zero tokens, with `command.data.groups[].buckets[]` carrying `id` (e.g. `gemini-5h`, `gemini-weekly`, `3p-5h`, `3p-weekly`), `window` (`5h` or `weekly`), `remaining_fraction` and `reset_time`. Groups are per model family (Gemini; Claude and GPT), each with its own 5-hour and weekly limits. An untouched bucket reports `remaining_fraction: 1` with `reset_time` at the Unix epoch. On Windows Git Bash, set `MSYS_NO_PATHCONV=1` or `/usage` is rewritten into a path and sent as a prompt. Rechecked on 1.5.23 in the read-only container behind the egress proxy (2026-12-03): same shape, and the Claude group lists only Claude models (`Claude Opus 5.5, Claude Sonnet 5.5`) | Works but undocumented; staleness reports not yet checked | Reported when fresh, else estimated |
| Codex | Not yet checked | — | Estimated |
| GitHub Copilot | Usage is counted in GitHub AI Credits. `/usage` (credits used this session) and `/limits` are interactive; GitHub documents no remaining-quota field in headless output, and `--max-ai-credits` is only a soft per-response cap | Not exposed headlessly | Estimated; cooldown on a quota or rate-limit error |

```rust
pub enum QuotaSource { Reported { at: DateTime<Utc> }, Estimated, CooldownOnly }
pub struct QuotaReading { pub provider: Provider, pub remaining_fraction: f32, pub resets_at: Option<DateTime<Utc>>, pub source: QuotaSource }
```

Rules: a reported reading older than 5 minutes is downgraded to estimated; estimates come from the ledger's token counts per window; a quota or rate-limit error always wins and puts the provider into cooldown until its reset time. Each adapter's conformance test checks that its quota parsing still works on the pinned CLI version, since none of these fields are a stable contract.

## Observability

A Vue web UI embedded in the binary shows the line live and its trends over time, reading everything from the SQLite ledger; `factory serve` also exposes Prometheus metrics on `/metrics` as an optional scrape target.

The browser talks only to `factory serve` through its JSON API and server-sent events, so there is one origin, one bind address and no CORS. The factory runs no Prometheus of its own: set up an external one (such as one on the homelab k3s cluster) to scrape `/metrics` if you want it.

**Instrumentation.** The `prometheus-client` crate for metrics and `tracing` spans per station (OTLP export optional; Rig already emits OpenTelemetry GenAI spans for local model calls). Labels come only from fixed enums: station, stage, provider, runner, profile, rigor, check, tier, verdict, outcome, rule. Never work IDs, titles, paths, branch names or user text: that keeps cardinality bounded and keeps PII and secrets out of a store that has no redaction.

| Metric | Type | Labels | Answers |
|---|---|---|---|
| `factory_queue_depth` | gauge | stage | How much work is waiting where |
| `factory_station_duration_seconds` | histogram | station, profile | Which station is the bottleneck |
| `factory_attempts_total` | counter | runner, outcome | Pass and failure rate per runner |
| `factory_steers_total` | counter | runner, check | Which checks agents fail most |
| `factory_review_verdicts_total` | counter | provider, verdict | Reject and request-changes rates |
| `factory_provider_capacity_ratio` | gauge | provider | Remaining fraction of each usage window |
| `factory_provider_cooldown` | gauge | provider | Which providers are cooling down |
| `factory_tokens_total` | counter | provider, station | Where usage goes |
| `factory_router_defers_total` | counter | reason | How often all capacity runs out |
| `factory_human_escalations_total` | counter | reason | Why humans get paged |
| `factory_circuit_breaker_trips_total` | counter | reason | How often run caps stop work |
| `factory_sensitive_hits_total` | counter | rule | Which sensitive rules fire |
| `factory_dep_requests_total` | counter | ecosystem, decision | Dependency request volume and outcomes |
| `factory_pii_recheck_failures_total` | counter | — | Redaction misses caught before posting |
| `factory_sandbox_selftest_ok` | gauge | check | Whether the container boundary holds |
| `factory_followup_estimate_ratio` | histogram | — | Actual vs estimated follow-up size |
| `factory_keepawake_held` | gauge | — | Whether the machine is being held awake |

**Web UI.** Vue 3, TypeScript, Tailwind, TanStack Query and TanStack Table, built with Vite and embedded in the binary with `rust-embed`; live updates arrive over server-sent events. The UI is a TypeScript app in the factory's own repo, so it goes through the factory's own TS/Vue verification profile.

| Page | Shows | Source |
|---|---|---|
| Line | Every work item and task by station, live | Ledger (SSE) |
| Work item | Task graph, attempts, steers, verdicts, PR links, timings | Ledger |
| Capacity | Remaining fraction and cooldowns per provider over time | Ledger |
| Quality | First-pass verify rate per runner, steers per attempt, reject rate | Ledger |
| Usage | Tokens by provider and station, circuit-breaker headroom | Ledger |
| Escalations | Human pages by reason, open `needs-human` items | Ledger |
| Health | Container self-test, CLI versions, queue depth, keep-awake | Ledger + live probes |

**Security.** `/metrics`, the API and the UI bind to loopback; remote access goes through Tailscale. The v1 UI and HTTP API are strictly read-only: approvals stay as GitHub comments and reviews, where the approver's identity is verified, or go through the local operator commands (`factory inbox`, `factory reply`, `factory approve`, …), which write directly through owner-only local IPC / SQLite permissions and never expose mutation endpoints on the HTTP port. The UI shows redacted text only.

## Security model

See [Threat model and scope](#threat-model-and-scope) for what this defends against. Sensitivity is decided by deterministic detectors, `PiiData` never leaves the machine, policy is read only from the default branch, and every tool the factory runs is pinned and network-isolated.

**Policy trust.** `factory serve` always reads `.factory/config.toml`, `policy.toml`, `deps.toml`, `instructions.md` and `followups.yaml` from the target repo's default branch (`origin/<default>`), never from a task or feature branch, so a change to `.factory/` takes effect only after it merges through the sensitive gate.

**Sensitive set** (a hit means human approval at the feature level). Detected by `globset` path rules plus `ast-grep` and diff-content rules, producing `Vec<SensitiveHit { rule, file, line }>`. Only high-precision deterministic triggers are kept:

| Area | Triggers |
|---|---|
| Paths you list | Auth, crypto, payments, infra globs |
| Dependencies | Any diff to `deps.toml`; any `Cargo.lock` or `pnpm-lock.yaml` change not fully covered by a `DepAttestation` of allowlisted additions; any `--ignore-age` approval |
| Pipeline | `.github/workflows/**`, `Dockerfile*` |
| Data | Database migrations |
| Rust | New `unsafe`; `#[no_mangle]`; `extern "C"`; `build.rs`; proc macros; `.cargo/config.toml`; `rust-toolchain.toml`; any `Cargo.toml` dependency with `git =` or a `path =` outside the repo |
| npm | `postinstall`/`prepare` scripts; `.npmrc` |
| Execution | `std::process::Command`, `tokio::process::Command`, `child_process` (`exec`, `execSync`, `spawn`), `eval`, `new Function`, `v-html`, `innerHTML`, `outerHTML`, `insertAdjacentHTML` |
| Tests | Deleting an existing test with no `replaced_by` in the `BuildReport`; any test deletion in a base-fix work item |
| Legal | `LICENSE` files; copyleft licenses |
| Factory itself | `.factory/**` |

Dropped as too noisy to detect deterministically: logging changes, retry loops, paid API calls, analytics, and keyword matching on strings such as "approve" or "reviewer:". Other check-gaming signals (deletions with a `replaced_by`, ignored tests, suppressions, snapshot or baseline updates) go through integrity review instead of paging directly.

### PII pipeline

`DataClass` is set at Intake, before any frontier model sees the item (see [Intake](#intake)).

- **`PiiData`** work items run entirely on the `[local.pii]` models (`FactoryHarnessRunner`): its planner for Spec and Decompose, its builder and its reviewer. If `[local.pii]` isn't configured or a model is below its `min_context`, the item goes to `needs-human`. Nothing about it is sent to a frontier provider.
- **`PiiHandling`** items may use frontier models; their changes get sensitive review.
- **`PiiData` stays off trackers.** Redaction relies on the same contextual recall that made frontier-on-redacted unsafe, so the factory posts no comments, follow-ups or mirrored issues for a `PiiData` item. It is tracked in the ledger and web UI only, unless `[pii] mirror_to` in the host config names private repos or Jira projects; then posts go there, redacted. Clarifications, dependency requests and sensitive approvals for unmirrored items are answered through the local operator commands.
- **`PiiData` code stays private.** The factory pushes a `PiiData` feature branch and opens its PR only if the target repo is private. For a public repo the work item stops at `needs-human` with the branch kept local, and the owner decides whether to push it.
- **Everything pushed is scanned.** Tier 0's PII scan covers not just the diff but every commit message, ADR, the work item's goal, and the PR title and body, before anything is pushed or posted. Branch names are deterministic (`factory/<work-id>`) and carry no text.
- **Everywhere:** tracker posts and the UI are redacted. Redaction runs the deterministic detectors (regex plus checksums for SSNs, Luhn-valid card numbers, emails, phones, IPs), then a local model for contextual PII if one is configured, replaces matches with consistent tokens, and re-runs the deterministic detectors on the output; any hit means nothing is posted.

An endpoint counts as local only if it resolves to a private or Tailscale address. Screenshots use synthetic data; real PII found committed in a repo becomes its own issue.

**Supply chain.** Trivy and every other tool are pinned (binaries by SHA-256, images by digest) (the Trivy ecosystem was compromised in March 2026 through version tags). GitHub Actions are pinned by commit SHA. pnpm installs with `--frozen-lockfile`, `onlyBuiltDependencies` and `minimumReleaseAge`.

**Subscriptions.** Each subscription is used only through its vendor's official CLI on the user's own machine. Anthropic forbids subscription OAuth tokens in third-party tools or the Agent SDK; OpenAI positions API keys for shared CI automation. Concurrency stays modest (one job per provider, since each auth volume is mounted once at a time) so the pattern resembles a person working.

## Sandboxing

Every agent and tool process runs in a Docker (or Podman) container. `factory serve` is the broker: it fixes each container's policy before starting it, holds every GitHub credential, and treats every container as hostile once it starts.

### One policy, enforced by Docker

```rust
pub struct SandboxPolicy {
    pub image: ImageRef,                 // pinned by digest
    pub mounts: Vec<Mount>,              // workspace, cache, auth volume; each ro or rw
    pub network: NetPolicy,              // None | ProxyOnly { provider }
    pub limits: ResourceLimits,          // memory, cpus, pids, wall clock
    pub env: Vec<(String, String)>,      // never secrets
}

#[async_trait]
pub trait Sandbox: Send + Sync {
    async fn spawn(&self, cmd: SandboxCommand, policy: &SandboxPolicy) -> Result<SandboxedChild>;
    async fn self_test(&self) -> Result<SelfTestReport>;
}
```

Every container runs with a read-only root filesystem, `--cap-drop=ALL`, `--security-opt=no-new-privileges`, a non-root `--user`, and `--pids-limit`, `--memory` and `--cpus` set.

**Images.** A vendor CLI has to call `cargo` and `pnpm` in its own container, so agent images are combined: one multi-toolchain base (Rust, Node + pnpm) with each provider's CLI layered on top, giving one agent image per provider, plus separate Trivy and Playwright images for Verify. Every image that mounts an auth volume (`auth login`, Spec, Decompose, Build, Review) runs as the same fixed `UID:GID` (`10001:10001`), so tokens written by one image can be read and refreshed by another.

| Target | Network | Mounts |
|---|---|---|
| Spec and Decompose (official CLI) | `ProxyOnly`: per-run `--internal` network plus the egress proxy sidecar | Default-branch checkout ro; `/tmp` tmpfs rw; `factory-auth-<provider>` |
| Build (official CLI) | `ProxyOnly`: per-task `--internal` network `factory-task-<id>` plus the egress proxy sidecar | Workspace rw (including the pnpm store); vendored crates and `sccache` ro; `/tmp` tmpfs rw; `factory-auth-<provider>` |
| Review (official CLI) | `ProxyOnly`, same as Build | Worktree ro; `/tmp` tmpfs rw so the CLI can write logs and scratch; auth volume |
| Verify (Tiers 0–5: Rust, Node/pnpm, Trivy, Playwright) | `--network none` | Rust: checkout ro with `CARGO_TARGET_DIR` on the cache volume. TypeScript/Vue: a disposable rw copy of the checkout, since `pnpm install --offline`, Vite and Vitest write `node_modules/` inside the tree. Always: vendored crates ro; `sccache` ro; Trivy database ro; RustSec advisory database ro; `/tmp` tmpfs rw; cache volume rw, keyed by `(repo, lockfile_hash)`, or a disposable one (see the cache-poisoning guard in [Verify](#verify)) |
| Harness execution as Builder (`FactoryHarnessRunner` tool calls through `docker exec`) | `--network none` | Workspace rw (including the pnpm store); vendored crates and `sccache` ro; `/tmp` tmpfs rw; no credentials |
| Harness execution as Planner or Reviewer | `--network none` | Checkout or worktree ro; `/tmp` tmpfs rw; read-only tools only; no credentials |
| Bundle export | `--network none` | Workspace ro; `/out` rw |
| `sccache` warm-up (default branch only, after each merge) | `--network none` | Default-branch checkout ro; vendored crates ro; `sccache` rw |
| Dependency resolution | Through `factory egress-proxy` with the host's `[egress.registries]` allowlist, so `git = "https://…"` dependencies and internal addresses are refused | Scratch copy rw; `/tmp` tmpfs rw; install and build scripts disabled |
| Trivy database download | Trivy's database host only | Database volume rw |
| RustSec advisory database download | `github.com` for `RustSec/advisory-db` only | Advisory volume rw |

Every official-CLI target (Spec, Decompose, Build, Review) takes its provider's auth-volume lock, so each provider runs at most one container at a time.

**Egress proxy.** Each task network is `--internal` (no default route, no visibility of the LAN, Tailscale, the host or other tasks). The only other container on it is a dual-homed sidecar running `factory egress-proxy`, which allows `CONNECT host:443` only to the exact hosts allowlisted for that provider. It refuses IP literals and any name that resolves into private, loopback, link-local or Tailscale ranges (`127.0.0.0/8`, `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, `169.254.0.0/16`, `100.64.0.0/10` and their IPv6 equivalents). It also:

- rejects every method except `CONNECT`, and every port except 443;
- resolves each name once, validates every returned address (IPv4-mapped IPv6 such as `::ffff:127.0.0.1` included), and connects to the validated `SocketAddr` directly, never re-resolving, so DNS rebinding can't swap the target;
- closes tunnels after an idle timeout and a maximum lifetime.

**Provider allowlists (checked 2026-12-03).** Each list was found by running the CLI's headless `-p` on a `--internal` network whose only exit was `factory egress-proxy` (image `factory/egress-proxy:v0.1`), starting from an empty allowlist and adding each host the proxy logged as blocked until the run succeeded. The proxy logs blocked `CONNECT`s only, not allowed ones.

| Provider | Required (run fails without it) | Seen but not needed (stay blocked) |
|---|---|---|
| Anthropic (`claude` 2.1.335) | `api.anthropic.com`. OAuth refresh goes to `platform.claude.com` (`/v1/oauth/token`, the token URL compiled into the binary); not yet observed, because the access token lasts about 8 h | `http-intake.logs.us5.datadoghq.com` (telemetry; gone with `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1`), `mcp-proxy.anthropic.com` (claude.ai MCP connectors; still tried with that variable, gone with `ENABLE_CLAUDEAI_MCP_SERVERS=false`). The runner sets both variables |
| Google (`agy` 1.5.23) | `daily-cloudcode-pa.googleapis.com` (`v1internal:loadCodeAssist` eligibility check and model calls), `www.googleapis.com` (`/oauth2/v2/userinfo` during the eligibility check) | `play.googleapis.com` (telemetry), `aicode.googleapis.com`, `lh3.googleusercontent.com` (account avatar). With these blocked, prompts, file edits, shell commands and `/usage` all succeed. Token refresh not yet observed: a run an hour after sign-in still worked, but the token file had been rewritten 8 minutes earlier outside the test, so no refresh went through the proxy. Google's token endpoint is `oauth2.googleapis.com` (named in the binary); allow it until a refresh is seen blocked or not |

`agy` from a consumer Google account talks to `daily-cloudcode-pa`, a pre-release channel name. Recheck the list on every `agy` pin bump, since a release could move to `cloudcode-pa.googleapis.com`.

**Startup reaper.** Every Docker object the factory creates carries `factory.managed=true`, `factory.instance_id`, and a lifecycle label:

- `factory.lifecycle=ephemeral`: containers, sidecars, task networks and task workspace volumes.
- `factory.lifecycle=persistent`: `factory-auth-*`, `sccache`, vendored crates, the Trivy and RustSec databases, and Verify's cache volumes. Never reaped.

On startup, before claiming work, `factory serve` removes every ephemeral object left by an earlier instance, so a crash or reboot never leaves a task container talking to a vendor API.

**Auth volumes.** `factory auth login <provider>` signs in once per provider in an interactive container. Mounting each volume into at most one container at a time avoids races on rotating OAuth refresh tokens and lets the CLI refresh its tokens (the volume is writable).

**Git handoff.** The workspace is a factory-owned clone, never the user's checkout. Before bundling, the same `--network none` container checks deterministically that:

- `git merge-base --is-ancestor <base_sha> HEAD` holds (the agent didn't amend or rebase the base);
- there are no uncommitted or untracked files;
- `HEAD` is at least one commit ahead of `<base_sha>`;
- no rendered instruction file was modified or committed.

Any failure becomes a steer, not a corrupt bundle. Then `git bundle create /out/task.bundle <base_sha>..HEAD` runs in that container, never on the host against the agent's workspace.

**The host repository is bare.** The coordinator's own repository on the host is a bare repo; it never has a working tree. Every checkout, worktree and merge that needs files on disk runs inside a `--network none` container into a Linux Docker volume. That avoids the Windows ↔ WSL2 bind-mount slowdown, Windows case-insensitivity, path-length, symlink and reserved-name checkout bugs, and keeps `.gitattributes` smudge or filter drivers from ever running on the host. The host imports only the `.bundle` file, with `GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null` and `-c core.hooksPath=/dev/null -c core.fsmonitor=false -c core.sshCommand=false -c submodule.recurse=false`, so a planted hook or config setting in the agent's `.git` can never run on the host.

**Trivy.** It runs only from its digest-pinned image, never as a host binary. The vulnerability database is downloaded in one container; the scan runs in a second with `--network none`, the repo mounted read-only, non-root, and no credential, token or profile directory mounted. A compromised Trivy then has nothing to steal and nowhere to send it.

**Self-test at every start.** `factory doctor` (and `factory serve` on startup) checks from inside an `--internal` test container that public IPs, `host.docker.internal`, the Docker bridge gateway, private and Tailscale IPs, and a second test container are all unreachable, that a non-allowlisted host is refused through the proxy, and that `--network none` blocks the proxy too. Any success and the coordinator refuses to run; it also refuses to start without a working container runtime.

**Known trade-off.** Docker on Windows and macOS runs Linux containers, so Windows-only or macOS-only native Rust tests can't run in Verify. A target repo with platform-specific code needs an opt-in native check outside Docker. In exchange, the factory itself becomes testable on Linux alone.

**Residual limits:** the sandbox assumes the container runtime and kernel have no escape bugs and the host isn't already compromised. Hermes and local model servers run outside it.

## Policy and config files

Config is split in two. What belongs to the machine and its owner lives in the **host config**; what belongs to a codebase lives in the repo's **`.factory/`** directory.

| Host config (`factory.toml` in the user's config dir) | Repo config (`.factory/`) |
|---|---|
| Owner IDs per adapter | Language profiles by path, verification commands, extra checks, allowed runners |
| `[[local.endpoints]]` and local model roles | `ui.preview_cmd`, `ui.smoke_routes` |
| Global circuit breakers: `max_runs_per_day`, `quiet_hours` | Rigor default, sensitive paths, per-work-item limits |
| Provider and registry egress allowlists | `deps.toml`, `instructions.md`, `followups.yaml` |

### Host config

```toml
# factory.toml (host only; never committed to a target repo)
[owners]
github = [12345678]                    # GitHub user IDs
jira   = ["5b10ac8d82e05b22cc7d4ef5"]  # Jira account IDs

[budget]
max_runs_per_day = 50                  # across all repos
# quiet_hours = "23:00-07:00"

[[local.endpoints]]
name     = "gaming-pc"
base_url = "http://gaming-pc.tailnet:1234/v1"
models   = "discover"

# Local model roles. Omit [local.trivial] and Trivial tasks go to frontier models.
# Omit [local.pii] and PiiData items go to needs-human.
[local.trivial]
builder     = { endpoint = "gaming-pc", model = "<fast small model>" }
reviewer    = { endpoint = "gaming-pc", model = "<different model family>" }
min_context = <tokens>   # set by the user; a model below this is rejected at startup

[local.pii]
planner     = { endpoint = "gaming-pc", model = "<strongest local model>" }   # Spec and Decompose
builder     = { endpoint = "gaming-pc", model = "<strongest local model>" }
reviewer    = { endpoint = "gaming-pc", model = "<different model family>" }
min_context = <tokens>

[pii]
mirror_to = []                         # private repos / Jira projects that may track PiiData items; empty = local only

[egress.providers]
anthropic = ["api.anthropic.com", "platform.claude.com"]                    # verified 2026-12-03; platform.claude.com = OAuth refresh
openai    = ["api.openai.com"]
google    = ["daily-cloudcode-pa.googleapis.com", "www.googleapis.com", "oauth2.googleapis.com"]  # first two verified 2026-12-03 on agy 1.5.23; oauth2 = token refresh, unobserved
github    = ["api.githubcopilot.com", "api.individual.githubcopilot.com", "api.github.com", "github.com"]  # unverified; GitHub documents none

[egress.registries]
hosts = ["index.crates.io", "static.crates.io", "crates.io", "registry.npmjs.org", "api.deps.dev"]

[copilot]
model = "auto"                         # set a concrete model ID (as `copilot --model` takes it) so the Router knows its family; "auto" bars Copilot from independent review
```

### Repo config

Each target repo carries a `.factory/` directory, read only from the default branch; every file in it is on the sensitive set, so agents can't loosen their own rules.

| File | Holds |
|---|---|
| `config.toml` | Language profiles by path (a repo can be Rust and TypeScript/Vue at once), verification commands and extra checks, allowed runners, UI preview command and smoke routes |
| `policy.toml` | Rigor default, sensitive paths, Vibe auto-merge, retry base, steer, invocation, dependency and review-round limits, coverage thresholds, limit floors and ceilings, `max_runs_per_work_item` |
| `deps.toml` | Dependency allowlist: ranges, pins, features, minimum release age |
| `instructions.md` | Single source of agent conventions, rendered into each CLI's instruction file at build time |
| `followups.yaml` | Follow-up size thresholds per language (Rust, TypeScript/Vue); a follow-up over any threshold is large and needs triage |

```toml
# policy.toml (starting values)
[rigor]
default = "standard"

[sensitive]
paths = ["src/auth/**", "src/crypto/**", "infra/**"]

[vibe]
auto_merge = false               # Vibe opens a ready PR unless the repo opts in

[retry]
base = "from_failed_attempt"     # or "fresh"
max_task_failures = 2
cooldown = "15m"

[verify]
max_steers = 3                               # per attempt, across RequestChanges rounds
max_builder_invocations_per_attempt = 5
diff_coverage.standard = 0.80
diff_coverage.strict   = 0.90
base_failure_reruns = 5
max_base_fix_tasks_per_test_per_day = 1

[planning]
max_invalid_outputs = 2          # Spec or Decompose retries before needs-human

[review]
max_request_changes_rounds = 2
max_invalid_reviews = 2
max_follow_ups = 3
max_followup_depth = 1

[deps]
max_dep_rounds_per_task = 3

[fix]
conflict_fix    = { attempts = 1, max_steers = 2, review_rounds = 1 }
integration_fix = { attempts = 1, max_steers = 2, review_rounds = 1 }

[merge]
max_default_resyncs = 2          # re-merges from the default branch before needs-human

[limits]
trivial = "10m"
normal  = "45m"
adaptive = true

[budget]
max_runs_per_work_item = 40      # max_runs_per_day and quiet_hours are in the host config

[routing]
policy = "most_capacity"         # or "use_it_or_lose_it"
```

```toml
# deps.toml
[policy]
min_release_age = "72h"

[rust]
serde = "^1.0"
tokio = { version = "^1", features = ["rt-multi-thread", "macros"] }
ring  = { version = "=0.17.8", min_release_age = "14d" }

[npm]
zod = "^3"
"@tanstack/vue-query" = "^5"
```

```yaml
# followups.yaml: a follow-up is "large" if it exceeds any threshold for its language
rust:
  files: 10
  est_changed_lines: 400
  packages: 1          # crates
typescript:
  files: 10
  est_changed_lines: 400
  packages: 1          # pnpm workspace packages
always_large:
  - sensitive_path
  - new_dependency
  - schema_or_public_api_change
```

```toml
# config.toml (profiles and UI), e.g. for the factory's own repo.
# Profiles run in listed order so built UI assets exist before Rust embeds them.
[[profiles]]
language = "typescript-vue"
paths    = ["ui/**"]

[[profiles]]
language = "rust"
paths    = ["crates/**", "Cargo.toml", "Cargo.lock"]

[ui]
preview_cmd  = "pnpm preview --mock"   # must boot with --network none
smoke_routes = ["/", "/settings"]
```

## Decision log

All decisions were made on 2026-12-02. Decisions marked *(revised)* and 46–60 came from the first red-team review; 61–69 from the second; 70–82 from the third; 83–87 from the fourth; 88–98 from the fifth.

| # | Decision | Why |
|---|---|---|
| 1 | Intake adapters: GitHub, Jira, spec doc, Hermes A2A | Work arrives from all four today |
| 2 | Requirements become invariants; reversible ambiguities default after 15 min, blocking ones wait | Keep moving without silently deciding hard-to-undo things |
| 3 | Vibe rigor allowed when cost to fix is low; security floor never moves | Holding up cheap code costs more than fixing it |
| 4 | Coordinator is deterministic Rust, native and cross-platform | The enforcer of rules shouldn't be able to improvise |
| 5 | *(revised)* Queue and tracker are traits; the queue is SQLite (in-memory for tests), trackers are GitHub and Jira | Swap backends without touching stations; one source of truth for one coordinator |
| 6 | Builders: Claude Code, Codex, Antigravity, plus the local harness | Spread load across subscriptions |
| 7 | Official CLIs only; coordinator never holds subscription tokens | Vendor terms; the binary never touches credentials |
| 8 | Rig for local model calls | Closest Rust equivalent to LangChain |
| 9 | Trivy pinned and run offline in Docker | Prevent supply-chain attacks through the scanner |
| 10 | Target stacks: Rust and TypeScript/Vue with pnpm | The user's stack |
| 11 | Biome + vue-tsc for TS | Rust-based linting with first-party Vue template support |
| 12 | Auto-merge unless sensitive; sensitive set detected deterministically | Humans only where judgment is needed |
| 13 | Playwright before/after screenshots required for UI changes, given to the reviewer | Diffs can't show what a UI looks like |
| 14 | UI routes declared by the agent, attested by the reviewer | No route manifest to maintain |
| 15 | Budget = subscription usage; route to the provider with the most capacity left | Simple, uses all three plans |
| 16 | Separate Decompose station before the Router | Its gate (no orphaned invariants) differs from Spec's |
| 17 | Local models for trivial tasks and PII | Cheap work and privacy stay on the machine |
| 18 | *(revised)* `PiiData` runs entirely on local models; `needs-human` if none qualifies | Frontier-on-redacted leaked through pre-Spec text, git history and contextual PII the re-check can't catch |
| 19 | Two failures, 15-minute cooldown, then human review; reviewer rejection counts | Bounded retries |
| 20 | *(revised)* Feature branch per work item; tasks merge into it locally with merge commits; one GitHub PR per work item | Reviewable units with history kept, without a PR, notification and CI run per task |
| 21 | Retry from the failed attempt by default, as a flag | Keep progress; data can change the default later |
| 22 | *(revised)* Local harness supports any OpenAI-compatible local model; Hermes is intake only | Not tied to one server; Hermes runs outside the sandbox |
| 23 | Strict dependency control: allowlist, evidence-backed requests, approval commands, ranges with pins and minimum release age | Supply-chain safety without constant prompts |
| 24 | Dependency updates out of scope; user schedules them as jobs | Keep the factory focused |
| 25 | Limits adapt from history | Fixed timeouts are wrong for most tasks |
| 26 | Transcripts kept until the work item merges | Debugging, then gone |
| 27 | *(revised)* Only a failed build stops Verify; other findings are free steers (max 3 per attempt across review rounds, 5 builder invocations) | Give the agent everything to fix at once, within a hard cap |
| 28 | Changed-line coverage (80% / 90%) and rstest instead of mutation testing | Cheaper and fast enough |
| 29 | Gaming signals go to a reviewer on another provider; human only if flagged | Large refactors shouldn't page anyone |
| 30 | *(retired; see 43)* Flaky tests the agent wrote or changed fail the task | Superseded by the base-commit check |
| 31 | Secret in history → squash or restart before push | Merge commits would preserve it |
| 32 | Reviewer sees the whole worktree read-only | Bugs often live in untouched code |
| 33 | Reviewer decides comment vs must-fix vs follow-up | Right-size each issue |
| 34 | Feature-level reviewer = provider with the most capacity | Consistent with routing |
| 35 | Follow-ups are size-estimated; large ones need human triage | Prevent queue floods of big unplanned work |
| 36 | Max 2 RequestChanges rounds | Bound review ping-pong |
| 37 | *(revised)* Sensitive gate enforced by `factory serve` withholding auto-merge until an owner approves | A PR-branch Actions check can be tampered with by the PR itself |
| 38 | *(revised)* Post-merge CI: retry infra failures once; revert real failures only if the revert is clean; `needs-human` either way | Don't revert on flaky CI, never force a conflicting revert |
| 39 | One Rust binary, `factory`, with subcommands | One artifact to build, pin and run |
| 40 | *(revised)* Every agent and tool runs in Docker; no native per-OS sandbox | One enforceable policy instead of three backends; factory testable on Linux |
| 41 | *(revised)* Docker or Podman required for everything | Containers are now the sandbox |
| 42 | *(revised)* `/metrics` plus an embedded Vue UI that reads the SQLite ledger; no supervised Prometheus | One less process to pin and run; external Prometheus stays optional |
| 43 | *(revised)* A failing untouched test is re-run on base: passing there means regression (steer); failing there blocks the task and opens at most one base-fix work item per test per day, targeting the default branch | Don't charge an agent for someone else's broken test, and don't flood the queue |
| 44 | Local models for Trivial work are named by the user, with a user-set minimum context; none configured means frontier | No silent fallback to a model that can't do the job |
| 45 | Follow-up size thresholds set per language in `followups.yaml` | Rust and TypeScript changes differ in size |
| 46 | Explicit single-owner threat model; multi-tenant, same-vendor tunnels and multiple coordinators out of scope | Defenses sized to real threats |
| 47 | Intake accepts only owner-authored or owner-labelled items | Blocks prompt injection from outside issue authors |
| 48 | `.factory/` policy read only from the default branch | Agents can't loosen rules on their own branch |
| 49 | Sensitive rules trimmed to high-precision deterministic triggers | Noisy heuristics train the owner to rubber-stamp |
| 50 | `DataClass` set at Intake, before any frontier model | Spec itself could otherwise leak PII |
| 51 | Allowlisted dependencies auto-resolve with scripts off; `DepAttestation` lets Tier 0 check offline | Offline builds without a human for every allowlisted package |
| 52 | Bounded `ConflictFix` and `IntegrationFix` passes, then `needs-human` | Conflicts and feature-level failures had no defined state |
| 53 | Hard caps: invalid reviews, follow-up depth, runs per work item and per day | No unbounded loops or overnight quota burn |
| 54 | Integrity review falls back to `needs-human` when no third provider is available | Don't block on a provider v1 may not have |
| 55 | Vibe opens a ready PR by default instead of auto-merging | Vibe skips waiting, not the owner's final click |
| 56 | Every external mutation carries an idempotency marker checked before creating | Crashes never duplicate PRs, comments or follow-ups |
| 57 | Single coordinator with a file lock and SQLite WAL; no lease table | Multi-coordinator support was unneeded complexity |
| 58 | Reviewer routed at Review start; no upfront quota reservations | Quota readings are too stale to reserve against |
| 59 | Keep awake only while running on AC power; no OS wake timers | Wake timers need root and mean unattended overnight runs |
| 60 | Tier 5 requires an offline `ui.preview_cmd`; optional `ui.smoke_routes` | Playwright must run under `--network none` and catch global regressions |
| 61 | Host config (`factory.toml`) holds owners per adapter, local endpoints and roles, global run caps, egress allowlists; `.factory/` holds only codebase settings | Personal hostnames don't belong in repos; daily budgets are shared across repos; Jira IDs aren't GitHub IDs |
| 62 | Spec and Decompose are routed as `Planner` runs in read-only `ProxyOnly` containers, take the auth-volume lock and count toward run caps | They were agent stations with no routing, sandbox or budget rule |
| 63 | Independent reviewer = different provider, or both local with different model families | Local builder and reviewer were otherwise always rejected |
| 64 | Separate `[local.trivial]` and `[local.pii]` model roles | A fast small model for trivial work, the strongest local model for PII work |
| 65 | Attested allowlisted-only lockfile additions are not sensitive; `deps.toml` edits, non-allowlisted packages and `--ignore-age` stay sensitive | Otherwise decision 51 still paged the owner for every allowlisted package |
| 66 | Builder exits cleanly on a `DepRequest`; at most 3 dependency rounds per task | An offline build can't continue, and requests can't drip-feed forever |
| 67 | Dependency resolution goes through the egress proxy with a registry allowlist | Blocks git dependencies and internal SSRF during resolution |
| 68 | A late reply after a task merged resets the feature branch to base before re-planning | Cancelling in-flight tasks alone left merged work built on the old answer |
| 69 | Feature-level and `IntegrationFix` reviewers exclude the builders' providers; at most 2 default-branch re-syncs | Keeps review independent; bounds the up-to-date-branch loop |
| 70 | *(revised)* Rust builds offline from `cargo vendor` sources; pnpm store lives in the workspace volume; warm builds come from a read-only `sccache` volume (see 87) | A read-only `CARGO_HOME` crashes cargo; cross-volume hardlinks fail; cold builds eat the time limit |
| 71 | Harness tool calls run under `timeout -k` in their own process group; containers torn down at task end | Killing `docker exec` leaves orphans holding locks |
| 72 | Label every Docker object and reap orphans at startup | A crash must not leave containers talking to vendor APIs |
| 73 | Egress proxy: `CONNECT` to port 443 only, resolve once and connect to the validated address, tunnel timeouts | Closes DNS rebinding and plain-HTTP proxying |
| 74 | Secret in `HEAD` → steer; secret only in history → coordinator squashes | Agents can't be relied on to rewrite history |
| 75 | Deterministic pre-bundle checks: base is an ancestor, clean tree, at least one commit, instruction files untouched | A bad workspace becomes a steer, not a corrupt bundle |
| 76 | Base fixes are separate work items on the default branch; flaky tests may be quarantined but deleting one needs the owner | The base may not be the feature branch; a flaky test can hide a real race |
| 77 | Idempotency key includes task and sequence; reconcile with GitHub and Jira at startup | Parallel tasks and repeated rounds collided; events arrive while the coordinator is down |
| 78 | Bounded retries for invalid Spec, Decompose and `BuildReport` output | Those outputs had no failure rule |
| 79 | Scheduler drains nearly-finished work first | Prevents new work starving reviews under one container per provider |
| 80 | Conditional (`ETag`) polling of GitHub and Jira | No webhook ingress at home; stay within rate limits |
| 81 | Coverage counts executable lines only; 0/0 passes; plain `#[test] inv_NNNN_*` allowed | Avoid false failures and a forced `rstest` dependency |
| 82 | *(revised)* Sensitive set adds process spawning, more DOM sinks, FFI exports, git and out-of-repo path dependencies, and unreplaced or base-fix test deletions | Zero-noise triggers agents commonly hit |
| 83 | `PiiData` items are tracked locally only, unless the host opts private repos or projects in; Tier 0's PII scan covers goal, commit messages, ADRs and PR text | Tracker redaction has the same recall gap that ruled out frontier-on-redacted |
| 84 | Test deletions with `replaced_by` go to integrity review; unreplaced or base-fix deletions are sensitive | Removes the contradiction between the sensitive set and integrity review |
| 85 | A secret left in attempt 1 forces a `Fresh` attempt 2; failure packages are secret-scanned and tainted branches stay local | The secret must not reach a second provider or GitHub |
| 86 | A clean merge whose re-Verify fails goes to `ConflictFix` | Semantic conflicts had no state |
| 87 | One agent image per provider on a shared toolchain base, fixed `UID:GID 10001:10001`; `sccache` written only by a post-merge default-branch warm-up; task volumes deleted at cleanup and by the reaper | CLIs need the toolchain in-container; auth volumes need one UID; `target/` copies bloat WSL2 disks |
| 88 | Local operator commands (`factory inbox`, `reply`, `approve`, `dep`, `cancel`, `resume`) | Unmirrored `PiiData` items had no channel for answers or approvals |
| 89 | `PiiData` branches are pushed only to private repos | Mirroring off the tracker meant nothing while the PR still went public |
| 90 | `sccache` read-only mode in tasks, `CARGO_INCREMENTAL=0`, warm-up with coverage flags too | A plain read-only mount fails on misses; coverage builds missed the cache |
| 91 | Verify mounts vendored crates, `sccache`, Trivy and RustSec databases; TS/Vue Verify uses a disposable rw checkout copy | `cargo deny` and pnpm couldn't run offline on a read-only tree |
| 92 | Ephemeral vs. persistent lifecycle labels; the reaper never touches persistent volumes | A restart must not wipe logins and caches |
| 93 | Bare host repo; all checkouts happen in containers on Linux volumes | Avoids NTFS slowness and checkout bugs, and host-side filter drivers |
| 94 | Follow-up size re-checked against the real `TaskGraph` at Decompose | Reviewer estimates run low |
| 95 | A sensitive hit promotes a Vibe item to Standard | Vibe must never put unreviewed code in sensitive areas |
| 96 | Dependency approvals pin to a request ID and its resolved versions; `dep reject`, `cancel` and issue-close cancellation added | Approvals must cover what was reviewed; the owner needs a stop button |
| 97 | `max_runs_per_work_item = 40`; daily cap and quiet hours defer, work-item cap goes to `needs-human` with `resume` | 20 was too tight for multi-task features; trips need defined states |
| 98 | Language profiles by path; GitHub App without `workflows: write` | Polyglot repos (the factory itself); workflow changes always go through the owner |
| 99 | GitHub Copilot CLI added as a fourth frontier runner (`Provider::GitHub`, volume `factory-auth-github`, image pinned to `@github/copilot@1.0.119`) | Another subscription to spread load across; GitHub documents headless `copilot -p` use |
| 100 | When a Copilot runner is on either side, reviewer independence compares model families, not providers; unknown family is never independent | Copilot serves Claude, GPT and Gemini models, so a different provider can still be the same model |
| 101 | Copilot signs in with a fine-grained PAT carrying only *Copilot Requests* | The Build container can reach `api.github.com`; an OAuth token with repo scopes would let untrusted code act on the owner's repos |

## Open questions and next steps

Every station is specified; what remains are a few edge decisions, items for a second red-team pass, and the v1 build plan.

### Open questions

- [x] Exact Antigravity CLI flags for structured output, checked against `agy` 1.2.7 (see **Antigravity output** under Runners). No Antigravity image exists yet, so 1.2.7 becomes its pin.
- [ ] Check what Codex's headless output exposes about remaining quota.
- [ ] Run `copilot -p --output-format json` once and record the JSONL event schema, exit codes on quota and auth errors, and whether any event reports remaining AI Credits; tighten the Copilot parser to match.
- [ ] One user reports headless Claude Code (`claude -p`) using about 1.8× more of the 5-hour window than the same work in the interactive TUI; measure this on the factory's own workload before sizing concurrency.

### For the next red-team pass

- [ ] **OAuth in Docker.** How Claude Code, Codex and Antigravity behave when authenticated from a Linux Docker volume: headless OAuth callbacks, device-code flow, token expiry, CLI auto-updates and version deprecation.
- [ ] **Docker Desktop on Windows.** Bind-mount I/O speed for `cargo build` and `node_modules` across Windows ↔ WSL2, and whether workspaces and caches should live in Linux Docker volumes rather than NTFS bind mounts.
- [ ] **Egress allowlist completeness.** Whether the official CLIs need secondary hosts beyond their main API (OAuth token refresh, telemetry such as Statsig or Sentry, Google auth endpoints for `agy`). For Copilot, GitHub documents no hosts at all; the default list (`api.githubcopilot.com`, `api.individual.githubcopilot.com`, `api.github.com`, `github.com`) is a guess, Business and Enterprise plans likely use other `*.githubcopilot.com` hosts, and allowing `api.github.com` from Build is only safe with the Copilot-only PAT.
- [ ] **Build container residual risk.** Whether the remaining `CONNECT` to the vendor API plus a writable auth volume is acceptable for untrusted repo code, and whether anything in Tiers 0–2 can escape or corrupt the auth volume.
- [ ] **Auth volume persistence.** If `factory-auth-<provider>` holds CLI config as well as OAuth tokens (for example `~/.claude/settings.json` hooks, or Copilot's `~/.copilot/settings.json`, hooks, MCP config and plugins, all under `COPILOT_HOME`), untrusted code in Build could plant hooks that run in every later task. Candidate fix: mount only the token file writable and supply config read-only from the factory's own image.

### Next steps

- [ ] Crate layout for the coordinator: core types, traits, station implementations, adapters, CLI.
- [ ] v1 slice: GitHub intake, tracker and queue; SQLite ledger; Claude Code and Codex runners; Rust profile only; Vibe and Standard rigor.
- [ ] Runner conformance fixture repo.
- [ ] Sensitive-detector rules as ast-grep YAML, enforced by `factory serve`.
- [ ] Pinned container images: a multi-toolchain base (Rust, Node + pnpm) with one CLI layer per provider, Trivy, Playwright, egress proxy; all agent images on `UID:GID 10001:10001`.
- [ ] Egress allowlists per provider and the container network self-test.
- [x] Confirm `sccache` can read a read-only local cache (verified live in Docker: `sccache v0.20.1` achieves 100% Rust cache hits and clean misses on a `:ro` mount with `SCCACHE_LOCAL_RW_MODE=READ_ONLY` on a `--read-only` rootfs; `0.10.0` fails reads with `EROFS` and must not be used). Measure cold vs. `sccache`-warmed build times on larger repos to tune the Trivial limit floor.
