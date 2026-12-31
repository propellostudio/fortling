//! Docker Engine driver.
//!
//! Every sandbox is one container, hardened by default:
//! - runs as a non-root `uid:gid`, with all capabilities dropped and
//!   `no-new-privileges`;
//! - has a PID limit, a CPU limit, and a memory limit with no extra swap;
//! - no network (`NetworkSpec::None`), or (`NetworkSpec::Proxied`) only a
//!   per-sandbox internal network whose single other member is the egress proxy;
//! - has only the bind mounts the daemon passes in, plus tmpfs scratch space;
//! - runs `sleep infinity` under Docker's init: agent processes are started with
//!   `exec`, never as the container's main process.
//!
//! ## Proxied networking
//!
//! ```text
//!  sandbox ──(<name>-net: internal, no host address)── <name>-proxy ──(fortling-egress)── internet
//! ```
//!
//! - `<name>-net` is an `internal` bridge (no route out) with no IPv4 address on
//!   the host side, so the sandbox cannot reach the host through it either.
//! - The proxy container sits on `<name>-net` and on `fortling-egress`, a normal
//!   bridge with inter-container traffic disabled (proxies cannot reach each other).
//! - The sandbox's `/etc/resolv.conf` is a read-only file naming the proxy, and
//!   Docker's own resolver (127.0.0.11) is told to forward to the proxy too, so no
//!   DNS path reaches the host's resolvers.
//! - The proxy image is never pulled: it must exist locally (built from this
//!   repository), so a registry name cannot be squatted.
//! - The daemon controls the proxy over its attached stdin/stdout.
//!
//! Isolation tier `gvisor` uses the `runsc` runtime when the engine has it
//! registered; otherwise `create` fails with `IsolationUnavailable` (the daemon
//! decides whether to degrade).

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use bollard::Docker;
use bollard::exec::{StartExecOptions, StartExecResults};
use bollard::models::{
    ContainerCreateBody, ContainerUpdateBody, EndpointSettings, ExecConfig, HostConfig,
    Mount as DMount, MountTmpfsOptions, MountType, NetworkConnectRequest, NetworkCreateRequest,
    VolumeCreateRequest,
};
use bollard::query_parameters::{
    AttachContainerOptions, BuildImageOptions, CreateContainerOptions, CreateImageOptions,
    DownloadFromContainerOptions, InspectContainerOptions, ListContainersOptions,
    ListVolumesOptions, LogsOptions, RemoveContainerOptions, RemoveVolumeOptions,
    ResizeExecOptions, StopContainerOptions, UploadToContainerOptions, WaitContainerOptions,
};
use fortling_driver::*;
use futures_util::{StreamExt, TryStreamExt};

pub const NAME: &str = "docker";
const GVISOR_RUNTIME: &str = "runsc";
const STOP_TIMEOUT_SECS: i32 = 5;
/// Shared network the proxies reach the internet through.
pub const EGRESS_NETWORK: &str = "fortling-egress";
/// The proxy runs as this unprivileged user (distroless "nonroot").
const PROXY_USER: &str = "65532:65532";
const RESOLV_CONF: &str = "/etc/resolv.conf";
const LABEL_ROLE: &str = "dev.fortling.role";

pub fn proxy_name(sandbox: &str) -> String {
    format!("{sandbox}-proxy")
}

pub fn network_name(sandbox: &str) -> String {
    format!("{sandbox}-net")
}

pub struct DockerDriver {
    docker: Docker,
    /// Relay tarballs (ready to upload) per helper image.
    relay_cache: std::sync::Mutex<HashMap<String, bytes::Bytes>>,
}

impl DockerDriver {
    /// Connect using `DOCKER_HOST` (or the platform default socket). Does not
    /// contact the engine; call [`DockerDriver::ping`] to check reachability.
    pub fn connect() -> Result<Self> {
        let docker = Docker::connect_with_defaults().map_err(unreachable)?;
        Ok(Self {
            docker,
            relay_cache: Default::default(),
        })
    }

    pub async fn ping(&self) -> Result<()> {
        self.docker.ping().await.map(|_| ()).map_err(unreachable)
    }

    async fn has_gvisor(&self) -> Result<bool> {
        let info = self.docker.info().await.map_err(map_err)?;
        Ok(info
            .runtimes
            .unwrap_or_default()
            .contains_key(GVISOR_RUNTIME))
    }

    async fn ensure_image(&self, image: &str, local: bool) -> Result<()> {
        if self
            .docker
            .inspect_image(
                image,
                None::<bollard::query_parameters::InspectImageOptions>,
            )
            .await
            .is_ok()
        {
            return Ok(());
        }
        if local {
            return Err(DriverError::Unavailable(format!(
                "image '{image}' is built locally and is not in the Docker engine yet; build it with scripts/build-images.sh"
            )));
        }
        tracing::info!(image, "pulling image");
        let opts = CreateImageOptions {
            from_image: Some(image.to_string()),
            // Without a tag or digest the engine pulls every tag.
            tag: untagged(image).then(|| "latest".to_string()),
            ..Default::default()
        };
        self.docker
            .create_image(Some(opts), None, None)
            .try_for_each(|_| async { Ok(()) })
            .await
            .map_err(|e| DriverError::Runtime(format!("pulling {image}: {e}")))
    }
}

/// Whether an image reference names neither a tag nor a digest.
fn untagged(image: &str) -> bool {
    let name = image.rsplit('/').next().unwrap_or(image);
    !name.contains(':') && !image.contains('@')
}

/// No engine answered: the usual cause is that Docker isn't installed or running.
fn unreachable(e: bollard::errors::Error) -> DriverError {
    DriverError::Unavailable(format!(
        "cannot reach Docker ({e}). Install Docker or start it, then try again"
    ))
}

fn map_err(e: bollard::errors::Error) -> DriverError {
    use bollard::errors::Error as E;
    match e {
        E::DockerResponseServerError {
            status_code: 404,
            message,
        } => DriverError::NotFound(message),
        E::DockerResponseServerError {
            status_code,
            message,
        } => DriverError::Runtime(format!("docker {status_code}: {message}")),
        E::HyperResponseError { .. } | E::IOError { .. } | E::SocketNotFoundError(_) => {
            unreachable(e)
        }
        other => DriverError::Runtime(other.to_string()),
    }
}

fn is_not_found(e: &bollard::errors::Error) -> bool {
    matches!(
        e,
        bollard::errors::Error::DockerResponseServerError {
            status_code: 404,
            ..
        }
    )
}

/// Targets of binds inside volume `v`. These binds are all single files.
fn volume_mountpoints(spec: &SandboxSpec, v: &VolumeMount) -> Vec<String> {
    let inside = format!("{}/", v.target);
    spec.mounts
        .iter()
        .filter(|m| m.target.starts_with(&inside))
        .map(|m| m.target.clone())
        .collect()
}

/// Build the container definition. Pure, so the hardening is unit-testable
/// without an engine.
pub fn container_body(spec: &SandboxSpec, proxy_ip: Option<IpAddr>) -> Result<ContainerCreateBody> {
    if spec.user.is_empty()
        || spec.user == "root"
        || spec.user == "0"
        || spec.user.starts_with("0:")
    {
        return Err(DriverError::InvalidSpec(
            "refusing to run a sandbox as root".into(),
        ));
    }
    let mut mounts: Vec<DMount> = spec
        .mounts
        .iter()
        .map(|m| DMount {
            target: Some(m.target.clone()),
            source: Some(m.host.to_string_lossy().into_owned()),
            typ: Some(MountType::BIND),
            read_only: Some(m.readonly),
            ..Default::default()
        })
        .collect();
    mounts.extend(spec.tmpfs.iter().map(|t| DMount {
        target: Some(t.target.clone()),
        typ: Some(MountType::TMPFS),
        tmpfs_options: Some(MountTmpfsOptions {
            size_bytes: Some(t.size_bytes as i64),
            // World-writable with sticky bit: the sandbox user has no fixed uid.
            mode: Some(0o1777),
            ..Default::default()
        }),
        ..Default::default()
    }));

    for v in &spec.volumes {
        mounts.push(DMount {
            target: Some(v.target.clone()),
            source: Some(v.name.clone()),
            typ: Some(MountType::VOLUME),
            read_only: Some(false),
            ..Default::default()
        });
    }

    let (network_mode, dns) = match &spec.network {
        NetworkSpec::None => ("none".to_string(), None),
        NetworkSpec::Proxied(p) => {
            let ip = proxy_ip.ok_or_else(|| {
                DriverError::InvalidSpec("proxied sandbox needs the proxy's address".into())
            })?;
            mounts.push(DMount {
                target: Some(RESOLV_CONF.into()),
                source: Some(
                    resolv_conf_path(&p.scratch_dir)
                        .to_string_lossy()
                        .into_owned(),
                ),
                typ: Some(MountType::BIND),
                read_only: Some(true),
                ..Default::default()
            });
            (network_name(&spec.name), Some(vec![ip.to_string()]))
        }
    };
    let memory = i64::try_from(spec.resources.memory_bytes)
        .map_err(|_| DriverError::InvalidSpec("memory limit too large".into()))?;

    let host_config = HostConfig {
        mounts: Some(mounts),
        nano_cpus: Some((spec.resources.cpus * 1e9).round() as i64),
        memory: Some(memory),
        memory_swap: Some(memory),
        pids_limit: Some(spec.resources.pids as i64),
        cap_drop: Some(vec!["ALL".into()]),
        security_opt: Some(vec!["no-new-privileges:true".into()]),
        network_mode: Some(network_mode),
        dns,
        init: Some(true),
        privileged: Some(false),
        ipc_mode: Some("private".into()),
        runtime: match spec.isolation {
            Isolation::Container => None,
            Isolation::Gvisor => Some(GVISOR_RUNTIME.into()),
        },
        ..Default::default()
    };

    Ok(ContainerCreateBody {
        image: Some(spec.image.clone()),
        hostname: Some(spec.hostname.clone()),
        user: Some(spec.user.clone()),
        working_dir: Some(spec.workdir.clone()),
        env: Some(spec.env.iter().map(|(k, v)| format!("{k}={v}")).collect()),
        labels: Some(spec.labels.clone().into_iter().collect::<HashMap<_, _>>()),
        entrypoint: Some(vec!["sleep".into()]),
        cmd: Some(vec!["infinity".into()]),
        stop_timeout: Some(STOP_TIMEOUT_SECS as i64),
        host_config: Some(host_config),
        ..Default::default()
    })
}

fn resolv_conf_path(scratch: &Path) -> std::path::PathBuf {
    scratch.join("resolv.conf")
}

fn resolv_conf(ip: Option<IpAddr>) -> String {
    // Without an address (proxy not up yet) name nothing reachable: fail closed.
    let ns = ip
        .map(|i| i.to_string())
        .unwrap_or_else(|| "127.0.0.1".into());
    format!(
        "# Written by fortling: the egress proxy is the only resolver.\nnameserver {ns}\noptions timeout:2 attempts:2\n"
    )
}

/// Rewrite in place (not rename): the file is bind-mounted, and a bind mount of a
/// file follows the inode.
fn write_resolv_conf(path: &Path, ip: Option<IpAddr>) -> Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| DriverError::Runtime(format!("{}: {e}", dir.display())))?;
    }
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)
        .map_err(|e| DriverError::Runtime(format!("{}: {e}", path.display())))?;
    f.write_all(resolv_conf(ip).as_bytes())
        .map_err(|e| DriverError::Runtime(format!("{}: {e}", path.display())))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Readable by the sandbox user (it holds no secret).
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644));
    }
    Ok(())
}

/// The proxy sidecar. Pure, so its hardening is unit-testable.
pub fn proxy_body(sandbox: &SandboxSpec, proxy: &ProxySpec) -> ContainerCreateBody {
    let host_config = HostConfig {
        network_mode: Some(EGRESS_NETWORK.into()),
        cap_drop: Some(vec!["ALL".into()]),
        security_opt: Some(vec!["no-new-privileges:true".into()]),
        readonly_rootfs: Some(true),
        privileged: Some(false),
        ipc_mode: Some("private".into()),
        init: Some(true),
        pids_limit: Some(256),
        memory: Some(256 << 20),
        memory_swap: Some(256 << 20),
        nano_cpus: Some(1_000_000_000),
        // Bind 53/80/443 without CAP_NET_BIND_SERVICE (a namespaced sysctl).
        sysctls: Some(HashMap::from([(
            "net.ipv4.ip_unprivileged_port_start".to_string(),
            "0".to_string(),
        )])),
        ..Default::default()
    };
    ContainerCreateBody {
        image: Some(proxy.image.clone()),
        user: Some(PROXY_USER.into()),
        hostname: Some("fortling-proxy".into()),
        labels: Some(HashMap::from([
            (LABEL_OWNER.to_string(), sandbox.name.clone()),
            (LABEL_ROLE.to_string(), "proxy".to_string()),
        ])),
        attach_stdin: Some(true),
        attach_stdout: Some(true),
        attach_stderr: Some(true),
        open_stdin: Some(true),
        stdin_once: Some(false),
        tty: Some(false),
        stop_timeout: Some(STOP_TIMEOUT_SECS as i64),
        host_config: Some(host_config),
        ..Default::default()
    }
}

fn owner_labels(sandbox: &str, role: &str) -> HashMap<String, String> {
    HashMap::from([
        (LABEL_OWNER.to_string(), sandbox.to_string()),
        (LABEL_ROLE.to_string(), role.to_string()),
    ])
}

impl DockerDriver {
    async fn container_exists(&self, name: &str) -> Result<bool> {
        match self
            .docker
            .inspect_container(name, None::<InspectContainerOptions>)
            .await
        {
            Ok(_) => Ok(true),
            Err(e) if is_not_found(&e) => Ok(false),
            Err(e) => Err(map_err(e)),
        }
    }

    async fn ensure_egress_network(&self) -> Result<()> {
        if self
            .docker
            .inspect_network(EGRESS_NETWORK, None)
            .await
            .is_ok()
        {
            return Ok(());
        }
        let req = NetworkCreateRequest {
            name: EGRESS_NETWORK.into(),
            driver: Some("bridge".into()),
            internal: Some(false),
            enable_ipv6: Some(false),
            options: Some(HashMap::from([(
                "com.docker.network.bridge.enable_icc".to_string(),
                "false".to_string(),
            )])),
            labels: Some(HashMap::from([(
                LABEL_ROLE.to_string(),
                "egress".to_string(),
            )])),
            ..Default::default()
        };
        match self.docker.create_network(req).await {
            Ok(_) => Ok(()),
            // Created concurrently.
            Err(bollard::errors::Error::DockerResponseServerError {
                status_code: 409, ..
            }) => Ok(()),
            Err(e) => Err(map_err(e)),
        }
    }

    async fn create_internal_network(&self, sandbox: &str) -> Result<()> {
        let req = NetworkCreateRequest {
            name: network_name(sandbox),
            driver: Some("bridge".into()),
            internal: Some(true),
            enable_ipv6: Some(false),
            options: Some(HashMap::from([(
                // No address on the host side: the sandbox cannot reach the host.
                "com.docker.network.bridge.inhibit_ipv4".to_string(),
                "true".to_string(),
            )])),
            labels: Some(owner_labels(sandbox, "network")),
            ..Default::default()
        };
        self.docker
            .create_network(req)
            .await
            .map(|_| ())
            .map_err(|e| {
                DriverError::Runtime(format!(
                    "creating network {}: {}",
                    network_name(sandbox),
                    map_err(e)
                ))
            })
    }

    /// The proxy's address on the sandbox network, if it is running.
    async fn proxy_info(&self, sandbox: &str) -> Result<Option<ProxyInfo>> {
        let c = match self
            .docker
            .inspect_container(&proxy_name(sandbox), None::<InspectContainerOptions>)
            .await
        {
            Ok(c) => c,
            Err(e) if is_not_found(&e) => return Ok(None),
            Err(e) => return Err(map_err(e)),
        };
        let running = c.state.and_then(|s| s.running).unwrap_or(false);
        let address = c
            .network_settings
            .and_then(|n| n.networks)
            .and_then(|mut n| n.remove(&network_name(sandbox)))
            .and_then(|e| e.ip_address)
            .filter(|ip| !ip.is_empty())
            .and_then(|ip| ip.parse().ok())
            .filter(|_| running);
        Ok(Some(ProxyInfo { address, running }))
    }

    async fn start_container(&self, name: &str) -> Result<()> {
        match self.docker.start_container(name, None).await {
            Ok(_) => Ok(()),
            // 304: already running.
            Err(bollard::errors::Error::DockerResponseServerError {
                status_code: 304, ..
            }) => Ok(()),
            Err(e) => Err(map_err(e)),
        }
    }

    async fn stop_container(&self, name: &str) -> Result<()> {
        let opts = StopContainerOptions {
            t: Some(STOP_TIMEOUT_SECS),
            ..Default::default()
        };
        match self.docker.stop_container(name, Some(opts)).await {
            Ok(_) => Ok(()),
            Err(e) if is_not_found(&e) => Ok(()),
            // 304: already stopped.
            Err(bollard::errors::Error::DockerResponseServerError {
                status_code: 304, ..
            }) => Ok(()),
            Err(e) => Err(map_err(e)),
        }
    }

    async fn remove_container(&self, name: &str) -> Result<()> {
        let opts = RemoveContainerOptions {
            force: true,
            v: true,
            ..Default::default()
        };
        match self.docker.remove_container(name, Some(opts)).await {
            Err(e) if !is_not_found(&e) => Err(map_err(e)),
            _ => Ok(()),
        }
    }

    /// Start the proxy and point the sandbox's resolv.conf at its address.
    async fn start_proxy(&self, sandbox: &str, resolv: Option<&Path>) -> Result<IpAddr> {
        self.start_container(&proxy_name(sandbox)).await?;
        let ip = self
            .proxy_info(sandbox)
            .await?
            .and_then(|p| p.address)
            .ok_or_else(|| {
                DriverError::Runtime(format!(
                    "the proxy of '{sandbox}' has no address on {}",
                    network_name(sandbox)
                ))
            })?;
        if let Some(path) = resolv {
            write_resolv_conf(path, Some(ip))?;
        }
        Ok(ip)
    }

    /// Where the sandbox's resolv.conf lives on the host, from its mounts.
    async fn resolv_conf_of(&self, sandbox: &str) -> Result<Option<std::path::PathBuf>> {
        let c = self
            .docker
            .inspect_container(sandbox, None::<InspectContainerOptions>)
            .await
            .map_err(map_err)?;
        Ok(c.mounts.unwrap_or_default().into_iter().find_map(|m| {
            (m.destination.as_deref() == Some(RESOLV_CONF))
                .then_some(m.source)
                .flatten()
                .map(Into::into)
        }))
    }

    /// Run a throwaway container to completion; returns (exit code, stdout, stderr).
    async fn run_once(
        &self,
        prefix: &str,
        body: ContainerCreateBody,
    ) -> Result<(i64, String, String)> {
        let name = format!(
            "{prefix}-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        self.docker
            .create_container(
                Some(CreateContainerOptions {
                    name: Some(name.clone()),
                    ..Default::default()
                }),
                body,
            )
            .await
            .map_err(map_err)?;
        let result = async {
            self.docker
                .start_container(&name, None)
                .await
                .map_err(map_err)?;
            let code = match self
                .docker
                .wait_container(&name, None::<WaitContainerOptions>)
                .try_collect::<Vec<_>>()
                .await
            {
                Ok(v) => v.last().map(|r| r.status_code).unwrap_or(0),
                Err(bollard::errors::Error::DockerContainerWaitError { code, .. }) => code,
                Err(e) => return Err(map_err(e)),
            };
            let logs: Vec<_> = self
                .docker
                .logs(
                    &name,
                    Some(LogsOptions {
                        stdout: true,
                        stderr: true,
                        ..Default::default()
                    }),
                )
                .try_collect()
                .await
                .map_err(map_err)?;
            let (mut out, mut err) = (String::new(), String::new());
            for l in logs {
                match l {
                    bollard::container::LogOutput::StdOut { message } => {
                        out.push_str(&String::from_utf8_lossy(&message))
                    }
                    bollard::container::LogOutput::StdErr { message } => {
                        err.push_str(&String::from_utf8_lossy(&message))
                    }
                    _ => {}
                }
            }
            Ok((code, out, err))
        }
        .await;
        let _ = self.remove_container(&name).await;
        result
    }

    /// Create volume `volume` for sandbox `session` if it does not exist, owned by
    /// `user` (a one-shot `chown` as root in `image`, no network, only CAP_CHOWN).
    async fn ensure_volume(
        &self,
        session: &str,
        volume: &str,
        image: &str,
        user: &str,
    ) -> Result<()> {
        match self.docker.inspect_volume(volume).await {
            Ok(_) => return Ok(()),
            Err(e) if is_not_found(&e) => {}
            Err(e) => return Err(map_err(e)),
        }
        self.docker
            .create_volume(VolumeCreateRequest {
                name: Some(volume.to_string()),
                labels: Some(HashMap::from([
                    (LABEL_SESSION.to_string(), session.to_string()),
                    (LABEL_ROLE.to_string(), "volume".to_string()),
                ])),
                ..Default::default()
            })
            .await
            .map_err(map_err)?;
        let body = ContainerCreateBody {
            image: Some(image.to_string()),
            user: Some("0:0".into()),
            entrypoint: Some(vec!["chown".into()]),
            cmd: Some(vec![user.to_string(), "/v".into()]),
            network_disabled: Some(true),
            labels: Some(HashMap::from([(
                LABEL_ROLE.to_string(),
                "volume-init".to_string(),
            )])),
            host_config: Some(HostConfig {
                mounts: Some(vec![DMount {
                    target: Some("/v".into()),
                    source: Some(volume.to_string()),
                    typ: Some(MountType::VOLUME),
                    ..Default::default()
                }]),
                network_mode: Some("none".into()),
                cap_drop: Some(vec!["ALL".into()]),
                cap_add: Some(vec!["CHOWN".into()]),
                security_opt: Some(vec!["no-new-privileges:true".into()]),
                ..Default::default()
            }),
            ..Default::default()
        };
        let r = self.run_once("fortling-volume-init", body).await;
        match r {
            Ok((0, _, _)) => Ok(()),
            other => {
                let _ = self
                    .docker
                    .remove_volume(volume, None::<RemoveVolumeOptions>)
                    .await;
                Err(match other {
                    Ok((code, _, err)) => DriverError::Runtime(format!(
                        "preparing volume {volume}: chown exited {code}: {}",
                        err.trim()
                    )),
                    Err(e) => e,
                })
            }
        }
    }

    /// Make the files that binds inside volume `v` are mounted over, and their
    /// folders, as `user`. The runtime would create them as root, leaving the
    /// agent unable to write in, say, its own `~/.codex`. The volume is mounted
    /// at its real target, so that a new one is first filled from the image as
    /// it would be in the sandbox.
    async fn ensure_mountpoints(
        &self,
        v: &VolumeMount,
        image: &str,
        user: &str,
        files: Vec<String>,
    ) -> Result<()> {
        const SCRIPT: &str =
            r#"for f do mkdir -p "${f%/*}" && { [ -e "$f" ] || : > "$f"; } || exit 1; done"#;
        let body = ContainerCreateBody {
            image: Some(image.to_string()),
            user: Some(user.to_string()),
            entrypoint: Some(vec!["sh".into(), "-c".into(), SCRIPT.into(), "sh".into()]),
            cmd: Some(files),
            network_disabled: Some(true),
            labels: Some(HashMap::from([(
                LABEL_ROLE.to_string(),
                "volume-init".to_string(),
            )])),
            host_config: Some(HostConfig {
                mounts: Some(vec![DMount {
                    target: Some(v.target.clone()),
                    source: Some(v.name.clone()),
                    typ: Some(MountType::VOLUME),
                    ..Default::default()
                }]),
                network_mode: Some("none".into()),
                cap_drop: Some(vec!["ALL".into()]),
                security_opt: Some(vec!["no-new-privileges:true".into()]),
                ..Default::default()
            }),
            ..Default::default()
        };
        match self.run_once("fortling-mountpoints", body).await? {
            (0, _, _) => Ok(()),
            (code, _, err) => Err(DriverError::Runtime(format!(
                "preparing {} for mounting: exit {code}: {} (`fortling down --purge` resets it)",
                v.target,
                err.trim()
            ))),
        }
    }

    /// The relay from the helper image, as a tarball that puts it at
    /// [`RELAY_PATH`] (root-owned, 0755). Cached per image.
    async fn relay_tar(&self, image: &str) -> Result<bytes::Bytes> {
        if let Some(t) = self.relay_cache.lock().unwrap().get(image) {
            return Ok(t.clone());
        }
        // Never pulled, like the proxy: a registry name could be squatted.
        if self
            .docker
            .inspect_image(
                image,
                None::<bollard::query_parameters::InspectImageOptions>,
            )
            .await
            .is_err()
        {
            return Err(DriverError::Unavailable(format!(
                "fortling helper image '{image}' is not present in the Docker engine; Start builds it (or run scripts/build-images.sh)"
            )));
        }
        // Read the file out of a container that is created but never started.
        let tmp = format!(
            "fortling-relay-extract-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let body = ContainerCreateBody {
            image: Some(image.to_string()),
            network_disabled: Some(true),
            labels: Some(HashMap::from([(
                LABEL_ROLE.to_string(),
                "relay-extract".to_string(),
            )])),
            ..Default::default()
        };
        self.docker
            .create_container(
                Some(CreateContainerOptions {
                    name: Some(tmp.clone()),
                    ..Default::default()
                }),
                body,
            )
            .await
            .map_err(map_err)?;
        let archive: std::result::Result<Vec<bytes::Bytes>, _> = self
            .docker
            .download_from_container(
                &tmp,
                Some(DownloadFromContainerOptions {
                    path: "/fortling-relay".into(),
                }),
            )
            .try_collect()
            .await;
        let _ = self.remove_container(&tmp).await;
        let archive = archive.map_err(map_err)?.concat();
        let relay = relay_from_archive(&archive)?;
        let tar = relay_tarball(&relay)?;
        self.relay_cache
            .lock()
            .unwrap()
            .insert(image.to_string(), tar.clone());
        Ok(tar)
    }

    async fn create_proxied(&self, spec: &SandboxSpec, p: &ProxySpec) -> Result<IpAddr> {
        // Never pull the proxy: a registry name could be squatted.
        if self
            .docker
            .inspect_image(
                &p.image,
                None::<bollard::query_parameters::InspectImageOptions>,
            )
            .await
            .is_err()
        {
            return Err(DriverError::Unavailable(format!(
                "egress proxy image '{}' is not present in the Docker engine; Start builds it (or run scripts/build-images.sh)",
                p.image
            )));
        }
        let resolv = resolv_conf_path(&p.scratch_dir);
        write_resolv_conf(&resolv, None)?;
        self.ensure_egress_network().await?;
        self.create_internal_network(&spec.name).await?;
        let opts = CreateContainerOptions {
            name: Some(proxy_name(&spec.name)),
            ..Default::default()
        };
        self.docker
            .create_container(Some(opts), proxy_body(spec, p))
            .await
            .map_err(map_err)?;
        self.docker
            .connect_network(
                &network_name(&spec.name),
                NetworkConnectRequest {
                    container: proxy_name(&spec.name),
                    endpoint_config: Some(EndpointSettings::default()),
                },
            )
            .await
            .map_err(map_err)?;
        // Started now so its address is known before the sandbox is created.
        self.start_proxy(&spec.name, Some(&resolv)).await
    }
}

#[async_trait]
impl SandboxDriver for DockerDriver {
    fn name(&self) -> &str {
        NAME
    }

    async fn capabilities(&self) -> Result<Capabilities> {
        let gvisor = self.has_gvisor().await?;
        let mut caps = Capabilities {
            isolation: vec![Isolation::Container],
            unavailable: vec![],
            snapshot: false,
            port_forward: true,
            arch: self
                .docker
                .version()
                .await
                .ok()
                .and_then(|v| v.arch)
                .map(|a| go_arch(&a)),
        };
        if gvisor {
            caps.isolation.push(Isolation::Gvisor);
        } else {
            caps.unavailable.push((
                Isolation::Gvisor,
                "the Docker engine has no 'runsc' runtime registered (gVisor runs on Linux only)"
                    .into(),
            ));
        }
        Ok(caps)
    }

    async fn create(&self, spec: &SandboxSpec) -> Result<SandboxInfo> {
        // Validate before touching the engine.
        container_body(spec, Some(IpAddr::from([0, 0, 0, 0])))?;
        if spec.isolation == Isolation::Gvisor && !self.has_gvisor().await? {
            return Err(DriverError::IsolationUnavailable {
                tier: Isolation::Gvisor,
                reason: "the Docker engine has no 'runsc' runtime registered".into(),
            });
        }
        self.ensure_image(&spec.image, spec.local_image).await?;
        let relay = match &spec.helper_image {
            Some(image) => Some(self.relay_tar(image).await?),
            None => None,
        };
        let proxy_ip = match &spec.network {
            NetworkSpec::None => None,
            NetworkSpec::Proxied(p) => match self.create_proxied(spec, p).await {
                Ok(ip) => Some(ip),
                Err(e) => {
                    let _ = self.destroy(&spec.name).await;
                    return Err(e);
                }
            },
        };
        for v in &spec.volumes {
            if let Err(e) = self
                .ensure_volume(&spec.name, &v.name, &spec.image, &spec.user)
                .await
            {
                let _ = self.destroy(&spec.name).await;
                return Err(e);
            }
        }
        for v in &spec.volumes {
            let files = volume_mountpoints(spec, v);
            if !files.is_empty()
                && let Err(e) = self
                    .ensure_mountpoints(v, &spec.image, &spec.user, files)
                    .await
            {
                let _ = self.destroy(&spec.name).await;
                return Err(e);
            }
        }
        let body = container_body(spec, proxy_ip)?;
        let opts = CreateContainerOptions {
            name: Some(spec.name.clone()),
            ..Default::default()
        };
        if let Err(e) = self.docker.create_container(Some(opts), body).await {
            let _ = self.destroy(&spec.name).await;
            return Err(map_err(e));
        }
        // Before the first start, so every runtime (gVisor included) sees it.
        if let Some(relay) = relay
            && let Err(e) = self
                .docker
                .upload_to_container(
                    &spec.name,
                    Some(UploadToContainerOptions {
                        path: "/".into(),
                        ..Default::default()
                    }),
                    bollard::body_full(relay),
                )
                .await
        {
            let _ = self.destroy(&spec.name).await;
            return Err(DriverError::Runtime(format!(
                "copying the preview relay into the sandbox: {e}"
            )));
        }
        self.inspect(&spec.name).await?.ok_or_else(|| {
            DriverError::Runtime(format!("created '{}' but cannot inspect it", spec.name))
        })
    }

    async fn start(&self, name: &str) -> Result<()> {
        if self.container_exists(&proxy_name(name)).await? {
            let resolv = self.resolv_conf_of(name).await?;
            self.start_proxy(name, resolv.as_deref()).await?;
        }
        self.start_container(name).await
    }

    async fn stop(&self, name: &str) -> Result<()> {
        self.stop_container(name).await?;
        self.stop_container(&proxy_name(name)).await
    }

    async fn destroy(&self, name: &str) -> Result<()> {
        self.remove_container(name).await?;
        self.remove_container(&proxy_name(name)).await?;
        match self.docker.remove_network(&network_name(name)).await {
            Err(e) if !is_not_found(&e) => Err(map_err(e)),
            _ => Ok(()),
        }
    }

    async fn inspect(&self, name: &str) -> Result<Option<SandboxInfo>> {
        let c = match self
            .docker
            .inspect_container(name, None::<InspectContainerOptions>)
            .await
        {
            Ok(c) => c,
            Err(e) if is_not_found(&e) => return Ok(None),
            Err(e) => return Err(map_err(e)),
        };
        let st = c.state.unwrap_or_default();
        let hc = c.host_config.unwrap_or_default();
        let cfg = c.config.unwrap_or_default();
        let state = if st.running == Some(true) {
            SandboxState::Running
        } else {
            match st.status.map(|s| s.to_string()).as_deref() {
                Some("created") => SandboxState::Created,
                Some("exited") | Some("stopped") => SandboxState::Stopped,
                _ => SandboxState::Other,
            }
        };
        let cname = c
            .name
            .unwrap_or_default()
            .trim_start_matches('/')
            .to_string();
        let proxy = self.proxy_info(&cname).await?;
        Ok(Some(SandboxInfo {
            id: c.id.unwrap_or_default(),
            name: cname,
            state,
            image: cfg.image.unwrap_or_default(),
            isolation: if hc.runtime.as_deref() == Some(GVISOR_RUNTIME) {
                Isolation::Gvisor
            } else {
                Isolation::Container
            },
            resources: Resources {
                cpus: hc.nano_cpus.unwrap_or(0) as f64 / 1e9,
                memory_bytes: hc.memory.unwrap_or(0).max(0) as u64,
                pids: hc.pids_limit.unwrap_or(0).max(0) as u32,
            },
            labels: cfg.labels.unwrap_or_default().into_iter().collect(),
            started_at: if state == SandboxState::Running {
                st.started_at.as_deref().and_then(parse_rfc3339)
            } else {
                None
            },
            proxy,
        }))
    }

    async fn list(&self) -> Result<Vec<SandboxInfo>> {
        let opts = ListContainersOptions {
            all: true,
            filters: Some(HashMap::from([(
                "label".to_string(),
                vec![LABEL_SESSION.to_string()],
            )])),
            ..Default::default()
        };
        let summaries = self
            .docker
            .list_containers(Some(opts))
            .await
            .map_err(map_err)?;
        let mut out = vec![];
        for s in summaries {
            if let Some(id) = s.id
                && let Some(info) = self.inspect(&id).await?
            {
                out.push(info);
            }
        }
        Ok(out)
    }

    async fn update_resources(&self, name: &str, r: &Resources) -> Result<()> {
        let memory = i64::try_from(r.memory_bytes)
            .map_err(|_| DriverError::InvalidSpec("memory limit too large".into()))?;
        let body = ContainerUpdateBody {
            nano_cpus: Some((r.cpus * 1e9).round() as i64),
            memory: Some(memory),
            memory_swap: Some(memory),
            pids_limit: Some(r.pids as i64),
            ..Default::default()
        };
        self.docker
            .update_container(name, body)
            .await
            .map_err(map_err)
    }

    async fn exec(&self, name: &str, req: ExecRequest) -> Result<ExecSession> {
        let config = ExecConfig {
            attach_stdin: Some(req.stdin),
            attach_stdout: Some(true),
            attach_stderr: Some(true),
            tty: Some(req.tty),
            console_size: req.size.map(|s| vec![s.rows as usize, s.cols as usize]),
            env: Some(req.env.iter().map(|(k, v)| format!("{k}={v}")).collect()),
            cmd: Some(req.cmd.clone()),
            working_dir: req.workdir.clone(),
            privileged: Some(false),
            ..Default::default()
        };
        let created = self
            .docker
            .create_exec(name, config)
            .await
            .map_err(map_err)?;
        let opts = StartExecOptions {
            detach: false,
            tty: req.tty,
            output_capacity: None,
        };
        let StartExecResults::Attached { output, input } = self
            .docker
            .start_exec(&created.id, Some(opts))
            .await
            .map_err(map_err)?
        else {
            return Err(DriverError::Runtime("exec started detached".into()));
        };
        let output = output
            .filter_map(|r| async move {
                match r {
                    Ok(bollard::container::LogOutput::StdOut { message })
                    | Ok(bollard::container::LogOutput::Console { message }) => {
                        Some(Ok(ExecOutput::Stdout(message)))
                    }
                    Ok(bollard::container::LogOutput::StdErr { message }) => {
                        Some(Ok(ExecOutput::Stderr(message)))
                    }
                    Ok(bollard::container::LogOutput::StdIn { .. }) => None,
                    Err(e) => Some(Err(map_err(e))),
                }
            })
            .boxed();
        let control = Arc::new(DockerExec {
            docker: self.docker.clone(),
            id: created.id,
            size: std::sync::Mutex::new(req.size),
        });
        // `console_size` at creation is not honoured by every runtime (gVisor
        // starts the PTY at 0x0), so resize once the process runs, as the Docker
        // CLI does. The later tries cover a console that is not ready yet; each
        // applies the latest size, so they never undo a resize made meanwhile.
        if req.tty && req.size.is_some() {
            let c = control.clone();
            tokio::spawn(async move {
                for delay_ms in [0, 100, 500] {
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    let latest = *c.size.lock().unwrap();
                    if let Some(size) = latest {
                        let _ = c.apply_size(size).await;
                    }
                }
            });
        }
        Ok(ExecSession {
            stdin: input,
            output,
            control,
        })
    }

    async fn proxy_channel(&self, name: &str) -> Result<ProxyChannel> {
        let opts = AttachContainerOptions {
            stdin: true,
            stdout: true,
            stderr: true,
            stream: true,
            logs: false,
            ..Default::default()
        };
        let r = self
            .docker
            .attach_container(&proxy_name(name), Some(opts))
            .await
            .map_err(map_err)?;
        let output = r
            .output
            .filter_map(|r| async move {
                match r {
                    Ok(bollard::container::LogOutput::StdOut { message })
                    | Ok(bollard::container::LogOutput::Console { message }) => {
                        Some(Ok(ExecOutput::Stdout(message)))
                    }
                    Ok(bollard::container::LogOutput::StdErr { message }) => {
                        Some(Ok(ExecOutput::Stderr(message)))
                    }
                    Ok(_) => None,
                    Err(e) => Some(Err(map_err(e))),
                }
            })
            .boxed();
        Ok(ProxyChannel {
            stdin: r.input,
            output,
        })
    }

    async fn has_image(&self, tag: &str) -> Result<bool> {
        Ok(self
            .docker
            .inspect_image(tag, None::<bollard::query_parameters::InspectImageOptions>)
            .await
            .is_ok())
    }

    async fn image_id(&self, image: &str) -> Result<String> {
        self.ensure_image(image, false).await?;
        let found = self
            .docker
            .inspect_image(
                image,
                None::<bollard::query_parameters::InspectImageOptions>,
            )
            .await
            .map_err(map_err)?;
        found
            .id
            .ok_or_else(|| DriverError::Runtime(format!("the engine gave no ID for '{image}'")))
    }

    async fn build_image(&self, req: &BuildRequest) -> Result<bool> {
        if self
            .docker
            .inspect_image(
                &req.tag,
                None::<bollard::query_parameters::InspectImageOptions>,
            )
            .await
            .is_ok()
        {
            return Ok(false);
        }
        let mut b = tar::Builder::new(Vec::new());
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(tar::EntryType::Regular);
        h.set_mode(0o644);
        h.set_size(req.dockerfile.len() as u64);
        b.append_data(&mut h, "Dockerfile", req.dockerfile.as_bytes())
            .map_err(|e| DriverError::Runtime(format!("packing the build: {e}")))?;
        for f in &req.files {
            if f.path == "Dockerfile"
                || f.path.starts_with('/')
                || f.path
                    .split('/')
                    .any(|c| c.is_empty() || c == "." || c == "..")
            {
                return Err(DriverError::InvalidSpec(format!(
                    "build file path '{}' is not a plain relative path",
                    f.path
                )));
            }
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::Regular);
            h.set_mode(f.mode);
            h.set_size(f.data.len() as u64);
            b.append_data(&mut h, &f.path, f.data.as_slice())
                .map_err(|e| DriverError::Runtime(format!("packing the build: {e}")))?;
        }
        let context = b
            .into_inner()
            .map_err(|e| DriverError::Runtime(format!("packing the build: {e}")))?;
        let opts = BuildImageOptions {
            t: Some(req.tag.clone()),
            dockerfile: "Dockerfile".into(),
            rm: true,
            forcerm: true,
            labels: Some(req.labels.clone().into_iter().collect()),
            ..Default::default()
        };
        let mut stream =
            self.docker
                .build_image(opts, None, Some(bollard::body_full(context.into())));
        let mut tail: Vec<String> = vec![];
        while let Some(item) = stream.next().await {
            // A failed step arrives as a stream error: keep the output before it,
            // which says why (e.g. apt's own message).
            let info = item.map_err(|e| {
                DriverError::Runtime(format!("building {}: {e}\n{}", req.tag, tail.join("\n")))
            })?;
            if let Some(line) = info
                .stream
                .as_deref()
                .map(str::trim_end)
                .filter(|l| !l.is_empty())
            {
                tracing::debug!(image = %req.tag, "{line}");
                tail.push(line.to_string());
                if tail.len() > 20 {
                    tail.remove(0);
                }
            }
            if let Some(err) = info.error_detail.and_then(|d| d.message) {
                return Err(DriverError::Runtime(format!(
                    "building {}: {err}\n{}",
                    req.tag,
                    tail.join("\n")
                )));
            }
        }
        Ok(true)
    }

    async fn run_tool(&self, image: &str, cmd: Vec<String>) -> Result<String> {
        let body = ContainerCreateBody {
            image: Some(image.to_string()),
            user: Some("65534:65534".into()),
            entrypoint: Some(vec![]),
            cmd: Some(cmd.clone()),
            env: Some(vec!["HOME=/tmp".into()]),
            labels: Some(HashMap::from([(
                LABEL_ROLE.to_string(),
                "tool".to_string(),
            )])),
            host_config: Some(HostConfig {
                cap_drop: Some(vec!["ALL".into()]),
                security_opt: Some(vec!["no-new-privileges:true".into()]),
                readonly_rootfs: Some(true),
                tmpfs: Some(HashMap::from([(
                    "/tmp".to_string(),
                    "size=256m".to_string(),
                )])),
                ..Default::default()
            }),
            ..Default::default()
        };
        let (code, out, err) = self.run_once("fortling-tool", body).await?;
        if code != 0 {
            return Err(DriverError::Runtime(format!(
                "{} exited {code}: {}",
                cmd.join(" "),
                err.trim()
            )));
        }
        Ok(out)
    }

    async fn remove_volumes(&self, name: &str) -> Result<Vec<String>> {
        let list = self
            .docker
            .list_volumes(Some(ListVolumesOptions {
                filters: Some(HashMap::from([(
                    "label".to_string(),
                    vec![format!("{LABEL_SESSION}={name}")],
                )])),
            }))
            .await
            .map_err(map_err)?;
        let mut removed = vec![];
        for v in list.volumes.unwrap_or_default() {
            match self
                .docker
                .remove_volume(&v.name, None::<RemoveVolumeOptions>)
                .await
            {
                Ok(()) => removed.push(v.name),
                Err(e) if is_not_found(&e) => {}
                Err(e) => return Err(map_err(e)),
            }
        }
        Ok(removed)
    }

    async fn connect_port(&self, name: &str, port: u16) -> Result<PortConn> {
        let req = ExecRequest {
            cmd: vec![RELAY_PATH.to_string(), port.to_string()],
            tty: false,
            size: None,
            env: Default::default(),
            workdir: None,
            stdin: true,
        };
        Ok(PortConn::from_exec(self.exec(name, req).await?))
    }

    async fn list_listening_ports(&self, name: &str) -> Result<Vec<ListeningPort>> {
        // tcp6 is missing when IPv6 is disabled; cat still prints tcp and exits 1.
        let (_, out, _) =
            run_to_completion(self, name, &["cat", "/proc/net/tcp", "/proc/net/tcp6"]).await?;
        Ok(parse_proc_net_tcp(&without_docker_dns(
            &String::from_utf8_lossy(&out),
        )))
    }
}

/// `/proc/net/tcp` lines without Docker's embedded DNS server. On a
/// user-defined network (every sandbox with egress), Docker binds it inside the
/// container's network namespace at 127.0.0.11 on a random high port, from the
/// engine rather than any process in the sandbox. It is not a dev server: as a
/// preview it only fails ("connection closed before message completed").
fn without_docker_dns(text: &str) -> String {
    /// 127.0.0.11 as /proc/net/tcp writes it (little-endian hex), then ':'.
    const DOCKER_DNS: &str = "0B00007F:";
    text.lines()
        .filter(|l| {
            l.split_whitespace()
                .nth(1)
                .is_none_or(|addr| !addr.starts_with(DOCKER_DNS))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

struct DockerExec {
    docker: Docker,
    id: String,
    /// The size last asked for.
    size: std::sync::Mutex<Option<TermSize>>,
}

impl DockerExec {
    async fn apply_size(&self, size: TermSize) -> Result<()> {
        let opts = ResizeExecOptions {
            h: size.rows as i32,
            w: size.cols as i32,
        };
        self.docker
            .resize_exec(&self.id, opts)
            .await
            .map_err(map_err)
    }
}

#[async_trait]
impl ExecControl for DockerExec {
    async fn resize(&self, size: TermSize) -> Result<()> {
        *self.size.lock().unwrap() = Some(size);
        self.apply_size(size).await
    }

    async fn exit_code(&self) -> Result<Option<i64>> {
        // The output stream can end a moment before the engine records the exit.
        for _ in 0..20 {
            let r = self.docker.inspect_exec(&self.id).await.map_err(map_err)?;
            if r.running != Some(true) {
                return Ok(r.exit_code);
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        Ok(None)
    }
}

/// Parse Docker's RFC 3339 timestamps (`2026-12-17T10:00:00.123456789Z`). Returns
/// `None` for Docker's zero time (`0001-01-01T00:00:00Z`) and anything unparsable.
/// Go's name for a CPU architecture (Docker reports Go's, but be lenient).
fn go_arch(a: &str) -> String {
    match a {
        "x86_64" => "amd64".into(),
        "aarch64" => "arm64".into(),
        other => other.into(),
    }
}

/// The `fortling-relay` file from a `GET /containers/{id}/archive` tarball.
fn relay_from_archive(archive: &[u8]) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut ar = tar::Archive::new(archive);
    let entries = ar
        .entries()
        .map_err(|e| DriverError::Runtime(format!("reading the helper image: {e}")))?;
    for entry in entries {
        let mut entry =
            entry.map_err(|e| DriverError::Runtime(format!("reading the helper image: {e}")))?;
        let is_relay = entry
            .path()
            .ok()
            .is_some_and(|p| p.file_name().is_some_and(|n| n == "fortling-relay"));
        if is_relay && entry.header().entry_type().is_file() {
            let mut data = Vec::new();
            entry
                .read_to_end(&mut data)
                .map_err(|e| DriverError::Runtime(format!("reading the helper image: {e}")))?;
            return Ok(data);
        }
    }
    Err(DriverError::Runtime(
        "the helper image has no /fortling-relay: remove it (docker rmi) and Start again to rebuild it".into(),
    ))
}

/// A tarball placing `relay` at [`RELAY_PATH`]: root-owned, 0755, read-only to
/// the sandbox user.
fn relay_tarball(relay: &[u8]) -> Result<bytes::Bytes> {
    let err = |e: std::io::Error| DriverError::Runtime(format!("packing the relay: {e}"));
    let mut b = tar::Builder::new(Vec::new());
    let path = RELAY_PATH.trim_start_matches('/');
    let dir = Path::new(path).parent().expect("relay path has a parent");
    let mut dirs: Vec<&Path> = dir
        .ancestors()
        .filter(|d| !d.as_os_str().is_empty())
        .collect();
    dirs.reverse();
    for d in dirs {
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(tar::EntryType::Directory);
        h.set_mode(0o755);
        h.set_uid(0);
        h.set_gid(0);
        h.set_size(0);
        b.append_data(&mut h, format!("{}/", d.display()), std::io::empty())
            .map_err(err)?;
    }
    let mut h = tar::Header::new_gnu();
    h.set_entry_type(tar::EntryType::Regular);
    h.set_mode(0o755);
    h.set_uid(0);
    h.set_gid(0);
    h.set_size(relay.len() as u64);
    b.append_data(&mut h, path, relay).map_err(err)?;
    Ok(bytes::Bytes::from(b.into_inner().map_err(err)?))
}

pub fn parse_rfc3339(s: &str) -> Option<SystemTime> {
    let (date, rest) = s.split_once('T')?;
    let mut d = date.splitn(3, '-').map(|p| p.parse::<i64>().ok());
    let (y, mo, da) = (d.next()??, d.next()??, d.next()??);
    if y < 1970 {
        return None;
    }
    // Time, optional fraction, then Z or ±hh:mm.
    let (time, offset_secs) = if let Some(t) = rest.strip_suffix('Z') {
        (t, 0)
    } else {
        let idx = rest.rfind(['+', '-'])?;
        let (t, off) = rest.split_at(idx);
        let sign = if off.starts_with('-') { -1 } else { 1 };
        let (oh, om) = off[1..].split_once(':')?;
        (
            t,
            sign * (oh.parse::<i64>().ok()? * 3600 + om.parse::<i64>().ok()? * 60),
        )
    };
    let (hms, frac) = time.split_once('.').unwrap_or((time, ""));
    let mut t = hms.splitn(3, ':').map(|p| p.parse::<i64>().ok());
    let (h, mi, se) = (t.next()??, t.next()??, t.next()??);
    let nanos: u32 = if frac.is_empty() {
        0
    } else {
        format!("{:0<9}", &frac[..frac.len().min(9)]).parse().ok()?
    };
    // Days from civil (Howard Hinnant's algorithm).
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (mo + if mo > 2 { -3 } else { 9 }) + 2) / 5 + da - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let secs = days * 86400 + h * 3600 + mi * 60 + se - offset_secs;
    let secs = u64::try_from(secs).ok()?;
    Some(UNIX_EPOCH + Duration::new(secs, nanos))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docker_dns_is_not_a_listening_port() {
        // Seen in a proxied sandbox with nothing running: only Docker's DNS.
        let text = "  sl  local_address rem_address   st\n   0: 0B00007F:B0A9 00000000:0000 0A x\n   1: 00000000:0BB8 00000000:0000 0A x\n   2: 0100007F:1435 00000000:0000 0A x\n";
        let ports: Vec<u16> = parse_proc_net_tcp(&without_docker_dns(text))
            .into_iter()
            .map(|p| p.port)
            .collect();
        assert_eq!(ports, [3000, 5173]);
    }

    #[test]
    fn relay_tarball_round_trips_to_a_root_owned_executable() {
        let tar = relay_tarball(b"\x7fELF-relay").unwrap();
        let mut ar = tar::Archive::new(&tar[..]);
        let mut seen = vec![];
        for e in ar.entries().unwrap() {
            let e = e.unwrap();
            let h = e.header();
            assert_eq!((h.uid().unwrap(), h.gid().unwrap()), (0, 0));
            assert_eq!(h.mode().unwrap(), 0o755);
            seen.push(e.path().unwrap().display().to_string());
        }
        assert_eq!(
            seen,
            ["opt/", "opt/fortling/", "opt/fortling/fortling-relay"]
        );
        // What the engine returns for GET /archive?path=/fortling-relay: one file.
        let mut b = tar::Builder::new(Vec::new());
        let mut h = tar::Header::new_gnu();
        h.set_size(5);
        h.set_mode(0o755);
        h.set_entry_type(tar::EntryType::Regular);
        b.append_data(&mut h, "fortling-relay", &b"relay"[..])
            .unwrap();
        let archive = b.into_inner().unwrap();
        assert_eq!(relay_from_archive(&archive).unwrap(), b"relay");
        assert!(relay_from_archive(&relay_tarball(b"x").unwrap()[..0]).is_err());
    }
    use std::collections::BTreeMap;

    #[test]
    fn mountpoints_inside_volumes_are_found() {
        let mut s = spec();
        for target in ["/home/agent/.codex/AGENTS.md", "/home/agentx/a"] {
            s.mounts.push(Mount {
                host: "/state/note".into(),
                target: target.into(),
                readonly: true,
            });
        }
        let v = VolumeMount {
            name: "fortling-x-home".into(),
            target: "/home/agent".into(),
        };
        assert_eq!(volume_mountpoints(&s, &v), ["/home/agent/.codex/AGENTS.md"]);
    }

    fn spec() -> SandboxSpec {
        SandboxSpec {
            local_image: false,
            helper_image: None,
            name: "fortling-x".into(),
            image: "node:24-bookworm-slim".into(),
            isolation: Isolation::Container,
            resources: Resources {
                cpus: 1.5,
                memory_bytes: 2 << 30,
                pids: 4096,
            },
            mounts: vec![Mount {
                host: "/repo".into(),
                target: "/workspace".into(),
                readonly: false,
            }],
            volumes: vec![],
            tmpfs: vec![Tmpfs {
                target: "/home/agent".into(),
                size_bytes: 1 << 30,
            }],
            network: NetworkSpec::None,
            env: BTreeMap::from([("HOME".into(), "/home/agent".into())]),
            user: "1000:1000".into(),
            workdir: "/workspace".into(),
            hostname: "x".into(),
            labels: BTreeMap::from([(LABEL_SESSION.into(), "x".into())]),
        }
    }

    #[test]
    fn container_is_hardened() {
        let b = container_body(&spec(), None).unwrap();
        let hc = b.host_config.unwrap();
        assert_eq!(hc.cap_drop, Some(vec!["ALL".into()]));
        assert_eq!(hc.security_opt, Some(vec!["no-new-privileges:true".into()]));
        assert_eq!(hc.network_mode.as_deref(), Some("none"));
        assert_eq!(hc.privileged, Some(false));
        assert_eq!(hc.nano_cpus, Some(1_500_000_000));
        assert_eq!(hc.memory, Some(2 << 30));
        assert_eq!(hc.memory_swap, hc.memory, "no swap beyond the memory limit");
        assert_eq!(hc.pids_limit, Some(4096));
        assert!(hc.binds.is_none(), "only typed mounts, never raw binds");
        assert!(hc.runtime.is_none());
        let mounts = hc.mounts.unwrap();
        assert_eq!(mounts.len(), 2);
        assert_eq!(mounts[0].typ, Some(MountType::BIND));
        assert_eq!(mounts[1].typ, Some(MountType::TMPFS));
        assert_eq!(b.user.as_deref(), Some("1000:1000"));
        assert_eq!(b.entrypoint, Some(vec!["sleep".to_string()]));
        assert!(hc.port_bindings.is_none() && hc.publish_all_ports.is_none());
    }

    #[test]
    fn gvisor_selects_runsc() {
        let mut s = spec();
        s.isolation = Isolation::Gvisor;
        assert_eq!(
            container_body(&s, None)
                .unwrap()
                .host_config
                .unwrap()
                .runtime
                .as_deref(),
            Some("runsc")
        );
    }

    #[test]
    fn refuses_root() {
        for u in ["", "root", "0", "0:0"] {
            let mut s = spec();
            s.user = u.into();
            assert!(container_body(&s, None).is_err(), "{u:?}");
        }
    }

    #[test]
    fn proxied_sandbox_only_sees_its_network_and_the_proxy_resolver() {
        let mut s = spec();
        let p = ProxySpec {
            image: "fortling-proxy:0.1.0".into(),
            scratch_dir: "/state/x".into(),
        };
        s.network = NetworkSpec::Proxied(p.clone());
        assert!(container_body(&s, None).is_err(), "needs the proxy address");
        let b = container_body(&s, Some("10.9.0.2".parse().unwrap())).unwrap();
        let hc = b.host_config.unwrap();
        assert_eq!(hc.network_mode.as_deref(), Some("fortling-x-net"));
        assert_eq!(hc.dns, Some(vec!["10.9.0.2".to_string()]));
        let rc = hc
            .mounts
            .unwrap()
            .into_iter()
            .find(|m| m.target.as_deref() == Some("/etc/resolv.conf"))
            .unwrap();
        assert_eq!(rc.read_only, Some(true));
        assert_eq!(rc.source.as_deref(), Some("/state/x/resolv.conf"));
        assert!(hc.port_bindings.is_none());

        let pb = proxy_body(&s, &p);
        let ph = pb.host_config.unwrap();
        assert_eq!(pb.user.as_deref(), Some("65532:65532"));
        assert_eq!(ph.cap_drop, Some(vec!["ALL".into()]));
        assert_eq!(ph.security_opt, Some(vec!["no-new-privileges:true".into()]));
        assert_eq!(ph.readonly_rootfs, Some(true));
        assert_eq!(ph.network_mode.as_deref(), Some(EGRESS_NETWORK));
        assert!(
            ph.mounts.is_none() && ph.binds.is_none(),
            "the proxy mounts nothing"
        );
        assert!(
            ph.port_bindings.is_none() && ph.publish_all_ports.is_none(),
            "control is over stdio, no ports"
        );
        assert!(
            pb.env.is_none(),
            "no configuration (let alone secrets) in the container definition"
        );
        let labels = pb.labels.unwrap();
        assert!(
            !labels.contains_key(LABEL_SESSION),
            "list() must not return the proxy"
        );
        assert_eq!(labels[LABEL_OWNER], "fortling-x");
    }

    #[test]
    fn resolv_conf_fails_closed() {
        assert!(resolv_conf(None).contains("nameserver 127.0.0.1"));
        assert!(resolv_conf(Some("10.9.0.2".parse().unwrap())).contains("nameserver 10.9.0.2\n"));
    }

    #[test]
    fn rfc3339() {
        let t = parse_rfc3339("2026-12-17T10:00:00.5Z").unwrap();
        assert_eq!(
            t.duration_since(UNIX_EPOCH).unwrap(),
            Duration::new(1_797_501_600, 500_000_000)
        );
        assert_eq!(
            parse_rfc3339("2026-12-17T12:00:00+02:00"),
            parse_rfc3339("2026-12-17T10:00:00Z")
        );
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z"), Some(UNIX_EPOCH));
        assert!(parse_rfc3339("0001-01-01T00:00:00Z").is_none());
        assert!(parse_rfc3339("nonsense").is_none());
    }
}
