use anyhow::Result;
use async_trait::async_trait;
use factory_core::{Provider, SelfTestReport};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageRef(pub String);

impl ImageRef {
    pub fn new(reference: impl Into<String>) -> Self {
        Self(reference.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MountMode {
    ReadOnly,
    ReadWrite,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MountSource {
    Volume { name: String },
    Bind { host_path: PathBuf },
    Tmpfs { size_mb: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mount {
    pub source: MountSource,
    pub target: String,
    pub mode: MountMode,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum NetPolicy {
    None,
    ProxyOnly {
        provider: Option<Provider>,
        allow_hosts: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceLimits {
    pub memory_bytes: u64,
    pub nano_cpus: i64,
    pub pids_limit: i64,
    pub wall_clock: Duration,
}

impl Default for ResourceLimits {
    fn default() -> Self {
        Self {
            memory_bytes: 4 * 1024 * 1024 * 1024, // 4 GiB
            nano_cpus: 2_000_000_000,             // 2 CPUs
            pids_limit: 512,
            wall_clock: Duration::from_secs(45 * 60),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContainerLifecycle {
    Ephemeral,
    Persistent,
}

impl ContainerLifecycle {
    pub fn as_str(&self) -> &'static str {
        match self {
            ContainerLifecycle::Ephemeral => "ephemeral",
            ContainerLifecycle::Persistent => "persistent",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxPolicy {
    pub image: ImageRef,
    pub mounts: Vec<Mount>,
    pub network: NetPolicy,
    pub limits: ResourceLimits,
    pub env: Vec<(String, String)>,
    pub workdir: Option<String>,
    /// Fixed UID:GID for auth-volume compatibility (default 10001:10001)
    pub user: String,
    pub read_only_rootfs: bool,
    pub provider_auth_lock: Option<Provider>,
}

impl SandboxPolicy {
    pub fn default_user() -> String {
        "10001:10001".to_owned()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxCommand {
    pub argv: Vec<String>,
    pub stdin: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxedOutput {
    pub container_id: String,
    pub exit_code: i64,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

#[async_trait]
pub trait Sandbox: Send + Sync {
    async fn run_command(
        &self,
        cmd: SandboxCommand,
        policy: &SandboxPolicy,
    ) -> Result<SandboxedOutput>;

    async fn self_test(&self) -> Result<SelfTestReport>;

    /// Reap orphaned ephemeral containers, networks, and task volumes from earlier instances.
    async fn reap_orphans(&self) -> Result<u64>;
}
