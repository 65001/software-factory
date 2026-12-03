use anyhow::{Context, Result};
use async_trait::async_trait;
use bollard::Docker;
use bollard::container::{
    AttachContainerOptions, Config, CreateContainerOptions, LogOutput, LogsOptions,
    NetworkingConfig, RemoveContainerOptions, StartContainerOptions, StopContainerOptions,
    WaitContainerOptions,
};
use bollard::models::{EndpointSettings, HostConfig, Mount as DockerMount, MountTypeEnum};
use bollard::network::{ConnectNetworkOptions, CreateNetworkOptions, ListNetworksOptions};
use bollard::volume::{CreateVolumeOptions, ListVolumesOptions, RemoveVolumeOptions};
use factory_core::{Provider, SelfTestCheck, SelfTestReport};
use factory_traits::{
    ContainerLifecycle, MountMode, MountSource, NetPolicy, Sandbox, SandboxCommand, SandboxPolicy,
    SandboxedOutput,
};
use futures_util::StreamExt;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::Mutex;
use tracing::{debug, info, warn};
use uuid::Uuid;

pub const LABEL_MANAGED: &str = "factory.managed";
pub const LABEL_INSTANCE: &str = "factory.instance_id";
pub const LABEL_LIFECYCLE: &str = "factory.lifecycle";

pub struct BollardSandbox {
    docker: Docker,
    instance_id: String,
    egress_proxy_image: String,
    auth_locks: HashMap<Provider, Arc<Mutex<()>>>,
}

impl BollardSandbox {
    pub fn connect_local(egress_proxy_image: impl Into<String>) -> Result<Self> {
        let docker = Docker::connect_with_local_defaults()
            .context("failed to connect to local Docker/Podman daemon via bollard")?;
        let mut auth_locks = HashMap::new();
        for p in Provider::ALL {
            auth_locks.insert(p, Arc::new(Mutex::new(())));
        }
        Ok(Self {
            docker,
            instance_id: Uuid::new_v4().to_string(),
            egress_proxy_image: egress_proxy_image.into(),
            auth_locks,
        })
    }

    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }

    pub fn docker(&self) -> &Docker {
        &self.docker
    }

    fn labels(&self, lifecycle: ContainerLifecycle) -> HashMap<String, String> {
        let mut m = HashMap::new();
        m.insert(LABEL_MANAGED.into(), "true".into());
        m.insert(LABEL_INSTANCE.into(), self.instance_id.clone());
        m.insert(LABEL_LIFECYCLE.into(), lifecycle.as_str().into());
        m
    }

    /// True if `image` is present locally. The factory never pulls agent images; they
    /// are built from `docker/`, so a missing image means that runner isn't set up.
    pub async fn image_exists(&self, image: &str) -> bool {
        self.docker.inspect_image(image).await.is_ok()
    }

    /// Creates or ensures a persistent volume (never reaped by the startup reaper).
    pub async fn ensure_persistent_volume(&self, name: &str) -> Result<()> {
        let opts = CreateVolumeOptions {
            name: name.to_owned(),
            labels: self.labels(ContainerLifecycle::Persistent),
            ..Default::default()
        };
        self.docker
            .create_volume(opts)
            .await
            .with_context(|| format!("failed to ensure persistent volume '{name}'"))?;
        Ok(())
    }

    /// Initializes a volume's root directory ownership to `10001:10001` so non-root
    /// containers (`--user 10001:10001`) can write to newly created Docker volumes.
    pub async fn init_volume_ownership(&self, volume_name: &str, helper_image: &str) -> Result<()> {
        let tag = &Uuid::new_v4().simple().to_string()[..8];
        let cname = format!("factory-chown-{tag}");
        let host_config = HostConfig {
            mounts: Some(vec![DockerMount {
                target: Some("/vol".into()),
                source: Some(volume_name.to_owned()),
                typ: Some(MountTypeEnum::VOLUME),
                read_only: Some(false),
                ..Default::default()
            }]),
            network_mode: Some("none".into()),
            ..Default::default()
        };
        let cfg = Config {
            image: Some(helper_image.to_owned()),
            cmd: Some(vec![
                "chown".into(),
                "-R".into(),
                "10001:10001".into(),
                "/vol".into(),
            ]),
            user: Some("0:0".into()),
            labels: Some(self.labels(ContainerLifecycle::Ephemeral)),
            host_config: Some(host_config),
            ..Default::default()
        };
        let created = self
            .docker
            .create_container(
                Some(CreateContainerOptions {
                    name: cname.as_str(),
                    platform: None,
                }),
                cfg,
            )
            .await?;
        let cid = created.id;
        let _ = self
            .docker
            .start_container(&cid, None::<StartContainerOptions<String>>)
            .await;
        let mut wait = self
            .docker
            .wait_container(&cid, None::<WaitContainerOptions<String>>);
        let _ = tokio::time::timeout(std::time::Duration::from_secs(15), wait.next()).await;
        self.cleanup_container(&cid).await;
        Ok(())
    }

    /// Creates an ephemeral task workspace volume (reaped on cleanup or crash restart).
    pub async fn create_ephemeral_volume(&self, name: &str) -> Result<()> {
        let opts = CreateVolumeOptions {
            name: name.to_owned(),
            labels: self.labels(ContainerLifecycle::Ephemeral),
            ..Default::default()
        };
        self.docker
            .create_volume(opts)
            .await
            .with_context(|| format!("failed to create ephemeral volume '{name}'"))?;
        Ok(())
    }

    pub async fn remove_volume_best_effort(&self, name: &str) {
        let _ = self
            .docker
            .remove_volume(name, Some(RemoveVolumeOptions { force: true }))
            .await;
    }

    fn build_mounts(policy: &SandboxPolicy) -> (Vec<DockerMount>, HashMap<String, String>) {
        let mut mounts = Vec::new();
        let mut tmpfs = HashMap::new();
        for m in &policy.mounts {
            match &m.source {
                MountSource::Volume { name } => {
                    mounts.push(DockerMount {
                        target: Some(m.target.clone()),
                        source: Some(name.clone()),
                        typ: Some(MountTypeEnum::VOLUME),
                        read_only: Some(m.mode == MountMode::ReadOnly),
                        ..Default::default()
                    });
                }
                MountSource::Bind { host_path } => {
                    mounts.push(DockerMount {
                        target: Some(m.target.clone()),
                        source: Some(host_path.to_string_lossy().into_owned()),
                        typ: Some(MountTypeEnum::BIND),
                        read_only: Some(m.mode == MountMode::ReadOnly),
                        ..Default::default()
                    });
                }
                MountSource::Tmpfs { size_mb } => {
                    tmpfs.insert(m.target.clone(), format!("rw,nosuid,size={}m", size_mb));
                }
            }
        }
        (mounts, tmpfs)
    }

    async fn create_internal_network(&self, name: &str) -> Result<String> {
        let opts = CreateNetworkOptions {
            name: name.to_owned(),
            driver: "bridge".to_owned(),
            internal: true,
            labels: self.labels(ContainerLifecycle::Ephemeral),
            ..Default::default()
        };
        let resp = self
            .docker
            .create_network(opts)
            .await
            .with_context(|| format!("failed to create internal network '{name}'"))?;
        Ok(resp.id)
    }

    async fn start_proxy_sidecar(
        &self,
        proxy_name: &str,
        internal_net: &str,
        allow_hosts: &[String],
    ) -> Result<String> {
        let mut cmd = vec![
            "egress-proxy".to_owned(),
            "--bind".to_owned(),
            "0.0.0.0:8080".to_owned(),
        ];
        for h in allow_hosts {
            cmd.push("--allow-host".to_owned());
            cmd.push(h.clone());
        }

        let host_config = HostConfig {
            readonly_rootfs: Some(true),
            cap_drop: Some(vec!["ALL".into()]),
            security_opt: Some(vec!["no-new-privileges:true".into()]),
            memory: Some(128 * 1024 * 1024),
            pids_limit: Some(64),
            network_mode: Some("bridge".into()),
            ..Default::default()
        };

        let cfg = Config {
            image: Some(self.egress_proxy_image.clone()),
            cmd: Some(cmd),
            user: Some(SandboxPolicy::default_user()),
            labels: Some(self.labels(ContainerLifecycle::Ephemeral)),
            host_config: Some(host_config),
            ..Default::default()
        };

        let created = self
            .docker
            .create_container(
                Some(CreateContainerOptions {
                    name: proxy_name,
                    platform: None,
                }),
                cfg,
            )
            .await
            .context("failed to create egress-proxy sidecar container")?;

        self.docker
            .connect_network(
                internal_net,
                ConnectNetworkOptions {
                    container: created.id.clone(),
                    endpoint_config: EndpointSettings {
                        aliases: Some(vec!["proxy".into()]),
                        ..Default::default()
                    },
                },
            )
            .await
            .context("failed to attach egress-proxy sidecar to internal network")?;

        self.docker
            .start_container(&created.id, None::<StartContainerOptions<String>>)
            .await
            .context("failed to start egress-proxy sidecar")?;

        Ok(created.id)
    }

    async fn collect_logs(&self, container_id: &str) -> (String, String) {
        let mut stdout = String::new();
        let mut stderr = String::new();
        let mut stream = self.docker.logs(
            container_id,
            Some(LogsOptions::<String> {
                stdout: true,
                stderr: true,
                ..Default::default()
            }),
        );
        while let Some(item) = stream.next().await {
            if let Ok(output) = item {
                match output {
                    LogOutput::StdOut { message } => {
                        stdout.push_str(&String::from_utf8_lossy(&message));
                    }
                    LogOutput::StdErr { message } => {
                        stderr.push_str(&String::from_utf8_lossy(&message));
                    }
                    _ => {}
                }
            }
        }
        (stdout, stderr)
    }

    async fn cleanup_container(&self, id: &str) {
        let _ = self
            .docker
            .stop_container(id, Some(StopContainerOptions { t: 2 }))
            .await;
        let _ = self
            .docker
            .remove_container(
                id,
                Some(RemoveContainerOptions {
                    force: true,
                    v: true,
                    ..Default::default()
                }),
            )
            .await;
    }
}

#[async_trait]
impl Sandbox for BollardSandbox {
    async fn run_command(
        &self,
        cmd: SandboxCommand,
        policy: &SandboxPolicy,
    ) -> Result<SandboxedOutput> {
        // Hold provider auth lock so at most one container per provider uses its auth volume.
        let _auth_guard = if let Some(provider) = policy.provider_auth_lock {
            let lock = self
                .auth_locks
                .get(&provider)
                .expect("all providers initialized")
                .clone();
            Some(lock.lock_owned().await)
        } else {
            None
        };

        let run_tag = &Uuid::new_v4().simple().to_string()[..10];
        let mut internal_net_name: Option<String> = None;
        let mut proxy_container_id: Option<String> = None;
        let mut env: Vec<String> = policy.env.iter().map(|(k, v)| format!("{k}={v}")).collect();

        let (network_mode, networking_config) = match &policy.network {
            NetPolicy::None => (Some("none".to_owned()), None),
            NetPolicy::ProxyOnly { allow_hosts, .. } => {
                let net_name = format!("factory-task-{run_tag}");
                let proxy_name = format!("factory-proxy-{run_tag}");
                self.create_internal_network(&net_name).await?;
                internal_net_name = Some(net_name.clone());

                match self
                    .start_proxy_sidecar(&proxy_name, &net_name, allow_hosts)
                    .await
                {
                    Ok(pid) => proxy_container_id = Some(pid),
                    Err(e) => {
                        let _ = self.docker.remove_network(&net_name).await;
                        return Err(e);
                    }
                }

                env.push("HTTPS_PROXY=http://proxy:8080".into());
                env.push("HTTP_PROXY=http://proxy:8080".into());
                env.push("https_proxy=http://proxy:8080".into());
                env.push("http_proxy=http://proxy:8080".into());
                env.push("NO_PROXY=localhost,127.0.0.1".into());

                let mut endpoints = HashMap::new();
                endpoints.insert(net_name.clone(), EndpointSettings::default());
                (
                    Some(net_name),
                    Some(NetworkingConfig {
                        endpoints_config: endpoints,
                    }),
                )
            }
        };

        let (mounts, tmpfs) = Self::build_mounts(policy);
        let host_config = HostConfig {
            readonly_rootfs: Some(policy.read_only_rootfs),
            cap_drop: Some(vec!["ALL".into()]),
            security_opt: Some(vec!["no-new-privileges:true".into()]),
            memory: Some(policy.limits.memory_bytes as i64),
            nano_cpus: Some(policy.limits.nano_cpus),
            pids_limit: Some(policy.limits.pids_limit),
            mounts: if mounts.is_empty() {
                None
            } else {
                Some(mounts)
            },
            tmpfs: if tmpfs.is_empty() { None } else { Some(tmpfs) },
            network_mode,
            ..Default::default()
        };

        let container_name = format!("factory-run-{run_tag}");
        let cfg = Config {
            image: Some(policy.image.as_str().to_owned()),
            cmd: Some(cmd.argv.clone()),
            env: Some(env),
            user: Some(policy.user.clone()),
            working_dir: policy.workdir.clone(),
            open_stdin: Some(cmd.stdin.is_some()),
            stdin_once: Some(cmd.stdin.is_some()),
            labels: Some(self.labels(ContainerLifecycle::Ephemeral)),
            host_config: Some(host_config),
            networking_config,
            ..Default::default()
        };

        let create_res = self
            .docker
            .create_container(
                Some(CreateContainerOptions {
                    name: container_name.as_str(),
                    platform: None,
                }),
                cfg,
            )
            .await;

        let created = match create_res {
            Ok(c) => c,
            Err(e) => {
                if let Some(pid) = proxy_container_id {
                    self.cleanup_container(&pid).await;
                }
                if let Some(net) = internal_net_name {
                    let _ = self.docker.remove_network(&net).await;
                }
                return Err(e.into());
            }
        };

        let cid = created.id.clone();
        debug!(container_id = %cid, image = %policy.image.as_str(), "starting sandboxed container");

        let start_res = self
            .docker
            .start_container(&cid, None::<StartContainerOptions<String>>)
            .await;

        if let Err(e) = start_res {
            self.cleanup_container(&cid).await;
            if let Some(pid) = proxy_container_id {
                self.cleanup_container(&pid).await;
            }
            if let Some(net) = internal_net_name {
                let _ = self.docker.remove_network(&net).await;
            }
            return Err(e.into());
        }

        if let Some(stdin_payload) = cmd.stdin {
            if let Ok(mut attached) = self
                .docker
                .attach_container(
                    &cid,
                    Some(AttachContainerOptions::<String> {
                        stdin: Some(true),
                        stream: Some(true),
                        ..Default::default()
                    }),
                )
                .await
            {
                use tokio::io::AsyncWriteExt;
                let _ = attached.input.write_all(stdin_payload.as_bytes()).await;
                let _ = attached.input.shutdown().await;
            }
        }

        let mut wait_stream = self
            .docker
            .wait_container(&cid, None::<WaitContainerOptions<String>>);

        let (exit_code, timed_out) =
            match tokio::time::timeout(policy.limits.wall_clock, wait_stream.next()).await {
                Ok(Some(Ok(resp))) => (resp.status_code, false),
                Ok(Some(Err(e))) => {
                    warn!(error = %e, "container wait stream error");
                    (-1, false)
                }
                Ok(None) => (-1, false),
                Err(_) => {
                    warn!(container_id = %cid, "sandbox container exceeded wall-clock limit");
                    (-1, true)
                }
            };

        let (stdout, stderr) = self.collect_logs(&cid).await;

        self.cleanup_container(&cid).await;
        if let Some(pid) = proxy_container_id {
            self.cleanup_container(&pid).await;
        }
        if let Some(net) = internal_net_name {
            let _ = self.docker.remove_network(&net).await;
        }

        Ok(SandboxedOutput {
            container_id: cid,
            exit_code,
            stdout,
            stderr,
            timed_out,
        })
    }

    async fn self_test(&self) -> Result<SelfTestReport> {
        let mut checks = Vec::new();

        // 1. Daemon reachability (bounded timeout so doctor/serve fails fast if Docker Desktop is stopped)
        match tokio::time::timeout(std::time::Duration::from_secs(3), self.docker.ping()).await {
            Ok(Ok(_)) => checks.push(SelfTestCheck {
                name: "docker_daemon_ping".into(),
                passed: true,
                details: "Docker/Podman daemon responded to ping".into(),
            }),
            Ok(Err(e)) => {
                checks.push(SelfTestCheck {
                    name: "docker_daemon_ping".into(),
                    passed: false,
                    details: format!("Docker daemon unreachable: {e}"),
                });
                return Ok(SelfTestReport {
                    all_passed: false,
                    checks,
                });
            }
            Err(_) => {
                checks.push(SelfTestCheck {
                    name: "docker_daemon_ping".into(),
                    passed: false,
                    details: "Docker daemon ping timed out after 3s (is Docker Desktop running?)"
                        .into(),
                });
                return Ok(SelfTestReport {
                    all_passed: false,
                    checks,
                });
            }
        }

        // 2. Internal network creation & cleanup
        let probe_net = format!(
            "factory-selftest-{}",
            &Uuid::new_v4().simple().to_string()[..8]
        );
        match self.create_internal_network(&probe_net).await {
            Ok(_) => {
                let _ = self.docker.remove_network(&probe_net).await;
                checks.push(SelfTestCheck {
                    name: "internal_network_support".into(),
                    passed: true,
                    details: "Created and removed --internal bridge network".into(),
                });
            }
            Err(e) => checks.push(SelfTestCheck {
                name: "internal_network_support".into(),
                passed: false,
                details: format!("Failed creating --internal network: {e}"),
            }),
        }

        // 3. Egress proxy IP-blocking sanity check (in-process deterministic self-test)
        let private_blocked = crate::egress_proxy::is_forbidden_ip("127.0.0.1".parse().unwrap())
            && crate::egress_proxy::is_forbidden_ip("100.64.0.1".parse().unwrap())
            && crate::egress_proxy::is_forbidden_ip("::ffff:127.0.0.1".parse().unwrap())
            && crate::egress_proxy::is_forbidden_ip("192.168.1.1".parse().unwrap())
            && !crate::egress_proxy::is_forbidden_ip("1.1.1.1".parse().unwrap());
        checks.push(SelfTestCheck {
            name: "egress_ip_filter_policy".into(),
            passed: private_blocked,
            details: "Verified loopback, RFC1918, Tailscale CGNAT, and IPv4-mapped IPv6 blocking"
                .into(),
        });

        let all_passed = checks.iter().all(|c| c.passed);
        Ok(SelfTestReport { all_passed, checks })
    }

    async fn reap_orphans(&self) -> Result<u64> {
        let mut reaped = 0u64;

        let mut filters = HashMap::new();
        filters.insert(
            "label".to_owned(),
            vec![
                format!("{LABEL_MANAGED}=true"),
                format!(
                    "{LABEL_LIFECYCLE}={}",
                    ContainerLifecycle::Ephemeral.as_str()
                ),
            ],
        );

        // Reap ephemeral containers from earlier instances.
        let containers = self
            .docker
            .list_containers(Some(bollard::container::ListContainersOptions {
                all: true,
                filters: filters.clone(),
                ..Default::default()
            }))
            .await
            .unwrap_or_default();

        for c in containers {
            let from_other = c
                .labels
                .as_ref()
                .and_then(|l| l.get(LABEL_INSTANCE))
                .map(|id| id != &self.instance_id)
                .unwrap_or(true);
            if from_other {
                if let Some(id) = c.id {
                    self.cleanup_container(&id).await;
                    reaped += 1;
                }
            }
        }

        // Reap ephemeral networks from earlier instances.
        let networks = self
            .docker
            .list_networks(Some(ListNetworksOptions {
                filters: filters.clone(),
            }))
            .await
            .unwrap_or_default();
        for n in networks {
            let from_other = n
                .labels
                .as_ref()
                .and_then(|l| l.get(LABEL_INSTANCE))
                .map(|id| id != &self.instance_id)
                .unwrap_or(true);
            if from_other {
                if let Some(id) = n.id {
                    if self.docker.remove_network(&id).await.is_ok() {
                        reaped += 1;
                    }
                }
            }
        }

        // Reap ephemeral task workspace volumes from earlier instances (NEVER persistent!).
        let volumes = self
            .docker
            .list_volumes(Some(ListVolumesOptions { filters }))
            .await
            .ok()
            .and_then(|r| r.volumes)
            .unwrap_or_default();
        for v in volumes {
            let from_other = v
                .labels
                .get(LABEL_INSTANCE)
                .map(|id| id != &self.instance_id)
                .unwrap_or(true);
            let is_ephemeral = v
                .labels
                .get(LABEL_LIFECYCLE)
                .map(|lc| lc == ContainerLifecycle::Ephemeral.as_str())
                .unwrap_or(false);
            if from_other
                && is_ephemeral
                && self
                    .docker
                    .remove_volume(&v.name, Some(RemoveVolumeOptions { force: true }))
                    .await
                    .is_ok()
            {
                reaped += 1;
            }
        }

        if reaped > 0 {
            info!(reaped, "reaped orphaned ephemeral Docker resources");
        }
        Ok(reaped)
    }
}
