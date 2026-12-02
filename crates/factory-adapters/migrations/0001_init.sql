CREATE TABLE IF NOT EXISTS work_items (
    id TEXT PRIMARY KEY,
    origin_json TEXT NOT NULL,
    author TEXT NOT NULL,
    repo_owner TEXT NOT NULL,
    repo_name TEXT NOT NULL,
    default_branch TEXT NOT NULL,
    repo_private INTEGER NOT NULL DEFAULT 1,
    goal TEXT NOT NULL,
    body TEXT NOT NULL,
    data_class TEXT NOT NULL,
    rigor TEXT,
    stage TEXT NOT NULL DEFAULT 'queued',
    priority INTEGER NOT NULL DEFAULT 10,
    extra_run_budget INTEGER NOT NULL DEFAULT 0,
    claimed_by TEXT,
    lease_expires_at TEXT,
    retry_after TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_work_items_stage_priority ON work_items(stage, priority DESC, created_at ASC);

CREATE TABLE IF NOT EXISTS runs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    work_id TEXT NOT NULL,
    task_id TEXT,
    station TEXT NOT NULL,
    runner_id TEXT NOT NULL,
    provider TEXT NOT NULL,
    attempt INTEGER NOT NULL DEFAULT 1,
    outcome TEXT NOT NULL,
    input_tokens INTEGER NOT NULL DEFAULT 0,
    output_tokens INTEGER NOT NULL DEFAULT 0,
    duration_ms INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_runs_work_id ON runs(work_id);
CREATE INDEX IF NOT EXISTS idx_runs_created_at ON runs(created_at);

CREATE TABLE IF NOT EXISTS route_decisions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    work_id TEXT NOT NULL,
    task_id TEXT,
    request_json TEXT NOT NULL,
    result_json TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS verdicts (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    work_id TEXT NOT NULL,
    task_id TEXT,
    attempt INTEGER NOT NULL,
    round INTEGER NOT NULL,
    provider TEXT NOT NULL,
    verdict_json TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS usage_readings (
    provider TEXT PRIMARY KEY,
    remaining_fraction REAL NOT NULL,
    resets_at TEXT,
    source_json TEXT NOT NULL,
    cooling_down INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS dep_requests (
    request_id TEXT PRIMARY KEY,
    work_id TEXT NOT NULL,
    task_id TEXT NOT NULL,
    ecosystem TEXT NOT NULL,
    package_name TEXT NOT NULL,
    resolved_version TEXT NOT NULL,
    evidence_json TEXT NOT NULL,
    decision TEXT NOT NULL DEFAULT 'pending',
    decision_reason TEXT,
    allowlist_requested INTEGER NOT NULL DEFAULT 0,
    ignore_age INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS inbox_items (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    work_id TEXT NOT NULL,
    stage TEXT NOT NULL,
    kind TEXT NOT NULL,
    request_id TEXT,
    summary TEXT NOT NULL,
    resolved INTEGER NOT NULL DEFAULT 0,
    resolution_json TEXT,
    created_at TEXT NOT NULL,
    resolved_at TEXT
);

CREATE TABLE IF NOT EXISTS idempotency_keys (
    key TEXT PRIMARY KEY,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS poll_etags (
    url TEXT PRIMARY KEY,
    etag TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS base_fix_history (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo TEXT NOT NULL,
    test_id TEXT NOT NULL,
    base_fix_work_id TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_base_fix_repo_test ON base_fix_history(repo, test_id, created_at);
