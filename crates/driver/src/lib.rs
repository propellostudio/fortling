//! The sandbox driver interface, like Kubernetes' CRI.
//!
//! Everything above this crate (the daemon, the CLI, the app) talks to sandboxes
//! only through [`SandboxDriver`]. This crate must never depend on a runtime
//! library (`bollard`, a VM SDK, ...): those live in `driver-*` crates, and only
//! the `fortling` binary wires them into a [`Registry`].
//!
//! Types here describe *what* a sandbox is (image, mounts, limits, isolation
//! tier), never *how* a particular runtime provides it.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::SystemTime;

use async_trait::async_trait;
use futures_core::Stream;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWrite;

pub mod ports;

pub use ports::{ListeningPort, parse_proc_net_tcp};

/// Where drivers put fortling's port relay inside sandboxes that have a
/// [`SandboxSpec::helper_image`]. Usage: `fortling-relay <port>`; it pipes
/// stdin/stdout to that port on the sandbox's loopback.
pub const RELAY_PATH: &str = "/opt/fortling/fortling-relay";

/// Label every driver must attach to sandboxes it creates for fortling, holding the
/// session id. `list` filters on it.
pub const LABEL_SESSION: &str = "dev.fortling.session";
/// Label holding the digest of the spec the sandbox was created from.
pub const LABEL_SPEC_DIGEST: &str = "dev.fortling.spec-digest";
/// Label on helper resources (proxy, networks) naming the sandbox they serve.
/// Helpers never carry [`LABEL_SESSION`], so `list` does not return them.
pub const LABEL_OWNER: &str = "dev.fortling.owner";

pub type Result<T, E = DriverError> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum DriverError {
    /// The driver does not implement this operation (e.g. snapshots).
    #[error("{op} is not supported by the {driver} driver")]
    Unsupported { driver: String, op: &'static str },
    /// The requested isolation tier is not available on this host.
    #[error("isolation tier '{tier}' is not available: {reason}")]
    IsolationUnavailable { tier: Isolation, reason: String },
    #[error("sandbox '{0}' not found")]
    NotFound(String),
    /// The runtime itself is unreachable (daemon down, socket missing, ...).
    #[error("runtime unavailable: {0}")]
    Unavailable(String),
    #[error("invalid sandbox spec: {0}")]
    InvalidSpec(String),
    #[error("{0}")]
    Runtime(String),
}

/// Isolation tiers, weakest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Isolation {
    Container,
    Gvisor,
}

impl fmt::Display for Isolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Isolation::Container => "container",
            Isolation::Gvisor => "gvisor",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Resources {
    /// CPU limit in whole or fractional cores.
    pub cpus: f64,
    /// Memory limit in bytes (swap is not granted on top).
    pub memory_bytes: u64,
    /// Process count limit.
    pub pids: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mount {
    /// Absolute, canonical host path. The daemon has already checked it is allowed.
    pub host: PathBuf,
    /// Absolute path inside the sandbox.
    pub target: String,
    pub readonly: bool,
}

/// A named volume owned by fortling (per-repo caches and agent home). Created on
/// first use, labelled with the session, owned by the sandbox user, and kept
/// when the sandbox is destroyed ([`SandboxDriver::remove_volumes`] deletes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeMount {
    pub name: String,
    pub target: String,
}

/// An image to build on this machine from a Dockerfile and the files listed.
/// The Dockerfile and files are fortling's own, but it may build on an image
/// agent.yaml names. The build has network access (package installs).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildRequest {
    pub tag: String,
    pub dockerfile: String,
    pub labels: BTreeMap<String, String>,
    /// Build context beside the Dockerfile.
    #[serde(default)]
    pub files: Vec<BuildFile>,
}

/// One file of a [`BuildRequest`]'s context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildFile {
    /// Relative, `/`-separated.
    pub path: String,
    pub mode: u32,
    pub data: Vec<u8>,
}

/// A tmpfs mount (scratch space that never touches the host).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tmpfs {
    pub target: String,
    pub size_bytes: u64,
}

/// Network attachment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "lowercase")]
pub enum NetworkSpec {
    /// No network interfaces beyond loopback.
    None,
    /// The sandbox's only route out is an egress proxy (`fortling-proxy`) that the
    /// driver runs beside it. The driver must guarantee:
    /// - the sandbox can reach nothing but the proxy (no other route, no host);
    /// - the sandbox's DNS resolver is the proxy;
    /// - the proxy, and only the proxy, can reach the internet;
    /// - the proxy's stdin/stdout are available through `proxy_channel`.
    Proxied(ProxySpec),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxySpec {
    /// Runtime artefact that runs `fortling-proxy` (for Docker, a local image).
    pub image: String,
    /// Host directory the driver may write per-sandbox files to (e.g. resolv.conf).
    pub scratch_dir: PathBuf,
}

/// The egress proxy of a running sandbox, as the runtime reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyInfo {
    /// The proxy's address on the sandbox's network: where it must listen.
    pub address: Option<std::net::IpAddr>,
    pub running: bool,
}

/// Control stream to a sandbox's egress proxy: JSON lines both ways.
pub struct ProxyChannel {
    pub stdin: Pin<Box<dyn AsyncWrite + Send>>,
    pub output: OutputStream,
}

/// Everything needed to create a sandbox. Runtime-neutral.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SandboxSpec {
    /// Stable, unique name; also the session id.
    pub name: String,
    /// Image reference understood by the driver.
    pub image: String,
    /// Local image holding fortling's helper binaries (the port relay at
    /// `/fortling-relay`). The driver copies them into the sandbox at creation, at
    /// [`RELAY_PATH`], owned by root. `None`: no previews.
    #[serde(default)]
    pub helper_image: Option<String>,
    /// The image is built on this machine (fortling's catalog): never pull it, since
    /// a registry name could be squatted. Missing means "build it".
    #[serde(default)]
    pub local_image: bool,
    pub isolation: Isolation,
    pub resources: Resources,
    pub mounts: Vec<Mount>,
    #[serde(default)]
    pub volumes: Vec<VolumeMount>,
    pub tmpfs: Vec<Tmpfs>,
    pub network: NetworkSpec,
    /// Environment for every process in the sandbox. Never contains real secrets.
    pub env: BTreeMap<String, String>,
    /// `uid:gid` to run as. Never root.
    pub user: String,
    pub workdir: String,
    pub hostname: String,
    pub labels: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SandboxState {
    Created,
    Running,
    Stopped,
    /// The runtime reports something we do not model (paused, restarting, dead...).
    Other,
}

/// What the runtime reports about a sandbox.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SandboxInfo {
    /// Runtime-specific id.
    pub id: String,
    pub name: String,
    pub state: SandboxState,
    pub image: String,
    pub isolation: Isolation,
    /// Limits as the runtime currently enforces them.
    pub resources: Resources,
    pub labels: BTreeMap<String, String>,
    pub started_at: Option<SystemTime>,
    /// Present for `NetworkSpec::Proxied` sandboxes.
    #[serde(default)]
    pub proxy: Option<ProxyInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecRequest {
    pub cmd: Vec<String>,
    pub tty: bool,
    /// Initial terminal size, when `tty`.
    pub size: Option<TermSize>,
    pub env: BTreeMap<String, String>,
    pub workdir: Option<String>,
    /// Whether the caller will write to stdin.
    pub stdin: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TermSize {
    pub cols: u16,
    pub rows: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecOutput {
    /// With a TTY, all output arrives as stdout.
    Stdout(bytes::Bytes),
    Stderr(bytes::Bytes),
}

pub type OutputStream = Pin<Box<dyn Stream<Item = Result<ExecOutput>> + Send>>;

/// Out-of-band control of a running exec.
#[async_trait]
pub trait ExecControl: Send + Sync {
    async fn resize(&self, size: TermSize) -> Result<()>;
    /// Exit code, available once the output stream has ended.
    async fn exit_code(&self) -> Result<Option<i64>>;
}

/// A process running in a sandbox.
pub struct ExecSession {
    pub stdin: Pin<Box<dyn AsyncWrite + Send>>,
    pub output: OutputStream,
    pub control: Arc<dyn ExecControl>,
}

/// What a driver can do on this host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    pub isolation: Vec<Isolation>,
    /// Isolation tiers the driver knows but cannot offer here, with the reason.
    pub unavailable: Vec<(Isolation, String)>,
    pub snapshot: bool,
    /// `connect_port` works (previews).
    pub port_forward: bool,
    /// CPU architecture images run on, as Go names it (`amd64`, `arm64`),
    /// when the runtime says.
    pub arch: Option<String>,
}

/// A byte stream to a TCP port inside a sandbox (see
/// [`SandboxDriver::connect_port`]).
pub struct PortConn {
    reader: Pin<Box<dyn tokio::io::AsyncRead + Send>>,
    writer: Pin<Box<dyn AsyncWrite + Send>>,
}

impl PortConn {
    pub fn new(
        reader: Pin<Box<dyn tokio::io::AsyncRead + Send>>,
        writer: Pin<Box<dyn AsyncWrite + Send>>,
    ) -> Self {
        Self { reader, writer }
    }

    /// From a relay process: its stdin is the write side, its stdout the read
    /// side. Its stderr is dropped.
    pub fn from_exec(session: ExecSession) -> Self {
        use futures_util::StreamExt;
        let control = session.control;
        let bytes = session.output.filter_map(move |chunk| {
            // Keep the exec alive as long as its output is read.
            let _keep = &control;
            let item = match chunk {
                Ok(ExecOutput::Stdout(b)) => Some(Ok(b)),
                Ok(ExecOutput::Stderr(_)) => None,
                Err(e) => Some(Err(std::io::Error::other(e.to_string()))),
            };
            std::future::ready(item)
        });
        Self {
            reader: Box::pin(tokio_util::io::StreamReader::new(bytes)),
            writer: session.stdin,
        }
    }
}

impl tokio::io::AsyncRead for PortConn {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        self.reader.as_mut().poll_read(cx, buf)
    }
}

impl AsyncWrite for PortConn {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        self.writer.as_mut().poll_write(cx, buf)
    }
    fn poll_flush(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        self.writer.as_mut().poll_flush(cx)
    }
    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        self.writer.as_mut().poll_shutdown(cx)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotRef(pub String);

/// The interface every sandbox runtime implements.
#[async_trait]
pub trait SandboxDriver: Send + Sync {
    /// Registry name, e.g. "docker".
    fn name(&self) -> &str;

    /// What this driver can do on this host. May probe the runtime.
    async fn capabilities(&self) -> Result<Capabilities>;

    /// Create (but do not start) a sandbox, and its proxy if it has one.
    async fn create(&self, spec: &SandboxSpec) -> Result<SandboxInfo>;
    /// Start the sandbox (and its proxy first). Idempotent.
    async fn start(&self, name: &str) -> Result<()>;
    async fn stop(&self, name: &str) -> Result<()>;
    /// Remove the sandbox and everything it owns. Idempotent.
    async fn destroy(&self, name: &str) -> Result<()>;

    async fn inspect(&self, name: &str) -> Result<Option<SandboxInfo>>;
    /// Sandboxes this driver created for fortling (carrying [`LABEL_SESSION`]).
    async fn list(&self) -> Result<Vec<SandboxInfo>>;

    /// Change limits in place, without restarting.
    async fn update_resources(&self, name: &str, resources: &Resources) -> Result<()>;

    async fn exec(&self, name: &str, req: ExecRequest) -> Result<ExecSession>;

    /// TCP ports processes in the sandbox are listening on.
    async fn list_listening_ports(&self, name: &str) -> Result<Vec<ListeningPort>>;

    /// Whether an image with this tag exists locally (never pulls).
    async fn has_image(&self, _tag: &str) -> Result<bool> {
        Err(self.unsupported("has_image"))
    }

    /// The ID of `image`, pulling it first if the engine doesn't have it.
    async fn image_id(&self, _image: &str) -> Result<String> {
        Err(self.unsupported("image_id"))
    }

    /// Build `req` unless an image with its tag already exists. Returns whether
    /// it built.
    async fn build_image(&self, _req: &BuildRequest) -> Result<bool> {
        Err(self.unsupported("build_image"))
    }

    /// Run `cmd` once in a throwaway container of `image` (non-root, with
    /// network, no mounts) and return its stdout. For fortling's own lookups
    /// (`npm view ...`), never for agent code.
    async fn run_tool(&self, _image: &str, _cmd: Vec<String>) -> Result<String> {
        Err(self.unsupported("run_tool"))
    }

    /// Delete the volumes created for sandbox `name`. Returns their names.
    async fn remove_volumes(&self, _name: &str) -> Result<Vec<String>> {
        Err(self.unsupported("remove_volumes"))
    }

    /// Open a connection to `port` inside the sandbox, including servers bound
    /// to its loopback only. Needs a sandbox created with a `helper_image` (or a
    /// driver that can reach its ports some other way).
    async fn connect_port(&self, _name: &str, _port: u16) -> Result<PortConn> {
        Err(self.unsupported("connect_port"))
    }

    /// Attach to the egress proxy's control stream (`NetworkSpec::Proxied`).
    async fn proxy_channel(&self, _name: &str) -> Result<ProxyChannel> {
        Err(self.unsupported("proxy_channel"))
    }

    async fn snapshot(&self, _name: &str) -> Result<SnapshotRef> {
        Err(self.unsupported("snapshot"))
    }

    fn unsupported(&self, op: &'static str) -> DriverError {
        DriverError::Unsupported {
            driver: self.name().to_string(),
            op,
        }
    }
}

/// Makes a driver, or says why its runtime cannot be reached now.
pub type Connect = dyn Fn() -> Result<Arc<dyn SandboxDriver>> + Send + Sync;

#[derive(Clone)]
struct Entry {
    connect: Arc<Connect>,
    /// Set by the first `connect` that succeeds.
    driver: Arc<OnceLock<Arc<dyn SandboxDriver>>>,
}

/// Drivers by name.
#[derive(Default, Clone)]
pub struct Registry {
    drivers: HashMap<String, Entry>,
}

impl Registry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, driver: Arc<dyn SandboxDriver>) {
        let d = driver.clone();
        self.register_lazy(driver.name(), move || Ok(d.clone()));
    }

    /// Register a driver whose runtime may not be running yet: `connect` is
    /// tried at each use until it succeeds.
    pub fn register_lazy(
        &mut self,
        name: &str,
        connect: impl Fn() -> Result<Arc<dyn SandboxDriver>> + Send + Sync + 'static,
    ) {
        self.drivers.insert(
            name.to_string(),
            Entry {
                connect: Arc::new(connect),
                driver: Arc::default(),
            },
        );
    }

    /// The driver, or why it is unavailable; `None` if there is no such driver.
    pub fn connect(&self, name: &str) -> Option<Result<Arc<dyn SandboxDriver>>> {
        let e = self.drivers.get(name)?;
        if let Some(d) = e.driver.get() {
            return Some(Ok(d.clone()));
        }
        Some((e.connect)().map(|d| e.driver.get_or_init(|| d).clone()))
    }

    /// The driver, if it exists and its runtime can be reached.
    pub fn get(&self, name: &str) -> Option<Arc<dyn SandboxDriver>> {
        self.connect(name)?.ok()
    }

    pub fn names(&self) -> Vec<String> {
        let mut v: Vec<_> = self.drivers.keys().cloned().collect();
        v.sort();
        v
    }
}

/// Collect an exec's output and exit code. For short, non-interactive commands.
pub async fn run_to_completion(
    driver: &dyn SandboxDriver,
    name: &str,
    cmd: &[&str],
) -> Result<(i64, Vec<u8>, Vec<u8>)> {
    use futures_util::StreamExt;
    let mut s = driver
        .exec(
            name,
            ExecRequest {
                cmd: cmd.iter().map(|s| s.to_string()).collect(),
                tty: false,
                size: None,
                env: BTreeMap::new(),
                workdir: None,
                stdin: false,
            },
        )
        .await?;
    let (mut out, mut err) = (vec![], vec![]);
    while let Some(chunk) = s.output.next().await {
        match chunk? {
            ExecOutput::Stdout(b) => out.extend_from_slice(&b),
            ExecOutput::Stderr(b) => err.extend_from_slice(&b),
        }
    }
    let code = s.control.exit_code().await?.unwrap_or(-1);
    Ok((code, out, err))
}
