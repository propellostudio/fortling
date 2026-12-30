//! An in-memory [`SandboxDriver`] for tests.
//!
//! It records every call, so tests can assert *how* a change was reconciled
//! (updated in place vs recreated). `exec` simulates a few commands, enough to
//! exercise the daemon's exec path and the "no host paths" checks:
//!
//! - `ls /`: a base root filesystem plus the top-level dir of every mount
//! - `cat /proc/self/mountinfo`: one line per mount, in kernel format
//! - `cat /proc/net/tcp /proc/net/tcp6`: listeners set with [`FakeDriver::set_listening`]
//! - `cat` (no args): echoes stdin
//! - `echo ...`, `true`, `false`
//! - `env`: the sandbox's environment
//! - fortling's check for the agent CLI: finds those set with [`FakeDriver::set_cli`]
//! - fortling's attachment script: keeps the archive ([`FakeDriver::attached`])
//!
//! Anything else exits 127.
//!
//! `NetworkSpec::Proxied` sandboxes get a fake proxy: `proxy_channel` answers
//! `hello` and acknowledges every `config` (recorded for assertions), and tests can
//! make it emit events with [`FakeDriver::proxy_emit`].

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use async_trait::async_trait;
use bytes::Bytes;
use fortling_driver::*;
use futures_util::StreamExt;
use futures_util::stream;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

#[derive(Debug, Clone, PartialEq)]
pub enum Call {
    Create(String),
    Start(String),
    Stop(String),
    Destroy(String),
    UpdateResources(String, Resources),
    Exec(String, Vec<String>),
    ConnectPort(String, u16),
    BuildImage(String),
    RunTool(String, Vec<String>),
    RemoveVolumes(String),
}

#[derive(Debug, Clone)]
struct Sandbox {
    spec: SandboxSpec,
    info: SandboxInfo,
    listening: Vec<ListeningPort>,
    /// Commands "run by bash" in the sandbox, as fortling's hook would note
    /// them: (unix micros, cwd, command).
    noted: Vec<(u64, String, String)>,
}

#[derive(Default)]
struct State {
    sandboxes: BTreeMap<String, Sandbox>,
    /// Real addresses that stand in for sandbox ports (`connect_port`).
    port_targets: HashMap<(String, u16), std::net::SocketAddr>,
    /// Images built with `build_image` (tag → request).
    images: BTreeMap<String, BuildRequest>,
    /// Volumes: name → owning session.
    volumes: BTreeMap<String, String>,
    /// `run_tool` replies by joined command; default `"1.0.0\n"`.
    tool_output: HashMap<String, String>,
    /// Agent CLIs in every sandbox: command → what `--version` prints.
    clis: HashMap<String, String>,
    /// What fortling's image probe finds besides CLIs; `None`: `git` and `gh`'s
    /// requirements.
    image_features: Option<Vec<String>>,
    /// Image IDs; default: derived from the name.
    image_ids: HashMap<String, String>,
    /// Builds whose tag starts with this fail.
    failing_builds: Option<String>,
    calls: Vec<Call>,
    exec_requests: Vec<(String, ExecRequest)>,
    /// Attachment archives, as sent to the script's stdin.
    attached: Vec<Vec<u8>>,
    next_id: u64,
}

pub struct FakeDriver {
    name: String,
    state: Arc<Mutex<State>>,
    isolation: Vec<Isolation>,
    proxy: Arc<Mutex<ProxyState>>,
}

#[derive(Default)]
struct ProxyState {
    /// Every config line received, per sandbox, parsed as JSON.
    configs: HashMap<String, Vec<serde_json::Value>>,
    /// Writer to the currently attached channel, per sandbox.
    out: HashMap<String, mpsc::UnboundedSender<String>>,
    channels_opened: HashMap<String, usize>,
}

/// Where the fake proxy "listens" on the sandbox network.
pub const FAKE_PROXY_ADDR: &str = "10.89.0.2";

impl Default for FakeDriver {
    fn default() -> Self {
        Self::new("fake")
    }
}

impl FakeDriver {
    /// A driver offering only `container` isolation.
    pub fn new(name: &str) -> Self {
        Self {
            name: name.into(),
            state: Arc::default(),
            isolation: vec![Isolation::Container],
            proxy: Arc::default(),
        }
    }

    /// Offer these isolation tiers instead.
    pub fn with_isolation(mut self, tiers: Vec<Isolation>) -> Self {
        self.isolation = tiers;
        self
    }

    pub fn calls(&self) -> Vec<Call> {
        self.state.lock().unwrap().calls.clone()
    }

    /// Every exec request, in order, with the sandbox name.
    pub fn exec_requests(&self) -> Vec<(String, ExecRequest)> {
        self.state.lock().unwrap().exec_requests.clone()
    }

    pub fn attached(&self) -> Vec<Vec<u8>> {
        self.state.lock().unwrap().attached.clone()
    }

    pub fn clear_calls(&self) {
        self.state.lock().unwrap().calls.clear();
    }

    /// The spec a sandbox was created from.
    pub fn spec(&self, name: &str) -> Option<SandboxSpec> {
        self.state
            .lock()
            .unwrap()
            .sandboxes
            .get(name)
            .map(|s| s.spec.clone())
    }

    /// Make `port` in sandbox `name` reachable through `connect_port`, backed by
    /// a real server at `target` (for preview tests).
    pub fn route_port(&self, name: &str, port: u16, target: std::net::SocketAddr) {
        self.state
            .lock()
            .unwrap()
            .port_targets
            .insert((name.to_string(), port), target);
    }

    pub fn set_listening(&self, name: &str, ports: Vec<ListeningPort>) {
        if let Some(s) = self.state.lock().unwrap().sandboxes.get_mut(name) {
            s.listening = ports;
        }
    }

    /// Pretend the sandbox started at `t` (for timeout tests).
    pub fn set_started_at(&self, name: &str, t: SystemTime) {
        if let Some(s) = self.state.lock().unwrap().sandboxes.get_mut(name) {
            s.info.started_at = Some(t);
        }
    }

    /// Configs the sandbox's proxy has received, oldest first.
    pub fn proxy_configs(&self, name: &str) -> Vec<serde_json::Value> {
        self.proxy
            .lock()
            .unwrap()
            .configs
            .get(name)
            .cloned()
            .unwrap_or_default()
    }

    /// How many times the daemon attached to the sandbox's proxy.
    pub fn proxy_channels_opened(&self, name: &str) -> usize {
        self.proxy
            .lock()
            .unwrap()
            .channels_opened
            .get(name)
            .copied()
            .unwrap_or(0)
    }

    /// Make the proxy write a line (e.g. an event) to the attached daemon.
    pub fn proxy_emit(&self, name: &str, line: &str) -> bool {
        self.proxy
            .lock()
            .unwrap()
            .out
            .get(name)
            .is_some_and(|tx| tx.send(line.to_string()).is_ok())
    }

    /// Simulate the proxy dying: it stops, and its channel closes.
    pub fn kill_proxy(&self, name: &str) {
        if let Some(s) = self.state.lock().unwrap().sandboxes.get_mut(name)
            && let Some(p) = s.info.proxy.as_mut()
        {
            p.running = false;
        }
        self.proxy.lock().unwrap().out.remove(name);
    }

    /// Simulate the runtime losing a sandbox behind our back.
    pub fn vanish(&self, name: &str) {
        self.state.lock().unwrap().sandboxes.remove(name);
    }

    fn with<T>(&self, name: &str, f: impl FnOnce(&mut Sandbox) -> T) -> Result<T> {
        let mut st = self.state.lock().unwrap();
        st.sandboxes
            .get_mut(name)
            .map(f)
            .ok_or_else(|| DriverError::NotFound(name.into()))
    }

    /// Pretend bash ran `cmd` in `cwd` inside the sandbox, so fortling's
    /// command collector finds it (as `/tmp/.fortling-commands/*.cmd`).
    pub fn note_command(&self, name: &str, cwd: &str, cmd: &str) {
        let micros = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_micros() as u64)
            .unwrap_or(1);
        let _ = self.with(name, |s| s.noted.push((micros, cwd.into(), cmd.into())));
    }

    /// The spec a sandbox was created from.
    pub fn sandbox_spec(&self, name: &str) -> Option<SandboxSpec> {
        self.state
            .lock()
            .unwrap()
            .sandboxes
            .get(name)
            .map(|s| s.spec.clone())
    }

    /// Images built so far (tag → request).
    pub fn images(&self) -> BTreeMap<String, BuildRequest> {
        self.state.lock().unwrap().images.clone()
    }

    /// Volumes that exist (name → session).
    pub fn volumes(&self) -> BTreeMap<String, String> {
        self.state.lock().unwrap().volumes.clone()
    }

    /// What `run_tool` prints for `cmd` (joined with spaces).
    pub fn set_tool_output(&self, cmd: &str, out: &str) {
        self.state
            .lock()
            .unwrap()
            .tool_output
            .insert(cmd.to_string(), out.to_string());
    }

    /// Put an agent CLI in the images, printing `version` for `--version`.
    pub fn set_cli(&self, cmd: &str, version: &str) {
        self.state
            .lock()
            .unwrap()
            .clis
            .insert(cmd.to_string(), version.to_string());
    }

    /// What fortling's image probe finds in every image: `alpine`, `git`,
    /// `gh-ready`.
    pub fn set_image_features(&self, features: &[&str]) {
        self.state.lock().unwrap().image_features =
            Some(features.iter().map(|f| f.to_string()).collect());
    }

    pub fn set_image_id(&self, image: &str, id: &str) {
        self.state
            .lock()
            .unwrap()
            .image_ids
            .insert(image.to_string(), id.to_string());
    }

    /// Make builds of tags starting with `prefix` fail.
    pub fn fail_builds(&self, prefix: &str) {
        self.state.lock().unwrap().failing_builds = Some(prefix.to_string());
    }

    fn record(&self, c: Call) {
        self.state.lock().unwrap().calls.push(c);
    }
}

#[async_trait]
impl SandboxDriver for FakeDriver {
    fn name(&self) -> &str {
        &self.name
    }

    async fn capabilities(&self) -> Result<Capabilities> {
        let unavailable = [Isolation::Container, Isolation::Gvisor]
            .into_iter()
            .filter(|t| !self.isolation.contains(t))
            .map(|t| (t, "not offered by this fake".to_string()))
            .collect();
        Ok(Capabilities {
            isolation: self.isolation.clone(),
            unavailable,
            snapshot: false,
            port_forward: true,
            arch: Some("amd64".into()),
        })
    }

    async fn create(&self, spec: &SandboxSpec) -> Result<SandboxInfo> {
        if !self.isolation.contains(&spec.isolation) {
            return Err(DriverError::IsolationUnavailable {
                tier: spec.isolation,
                reason: "not offered by this fake".into(),
            });
        }
        if spec.user.starts_with("0:") || spec.user == "0" || spec.user == "root" {
            return Err(DriverError::InvalidSpec("refusing to run as root".into()));
        }
        self.record(Call::Create(spec.name.clone()));
        let mut st = self.state.lock().unwrap();
        if spec.local_image && !st.images.contains_key(&spec.image) {
            return Err(DriverError::Unavailable(format!(
                "local image '{}' was never built",
                spec.image
            )));
        }
        for v in &spec.volumes {
            st.volumes
                .entry(v.name.clone())
                .or_insert_with(|| spec.name.clone());
        }
        if st.sandboxes.contains_key(&spec.name) {
            return Err(DriverError::Runtime(format!(
                "sandbox '{}' already exists",
                spec.name
            )));
        }
        st.next_id += 1;
        let info = SandboxInfo {
            id: format!("fake-{}", st.next_id),
            name: spec.name.clone(),
            state: SandboxState::Created,
            image: spec.image.clone(),
            isolation: spec.isolation,
            resources: spec.resources,
            labels: spec.labels.clone(),
            started_at: None,
            proxy: match spec.network {
                NetworkSpec::None => None,
                NetworkSpec::Proxied(_) => Some(ProxyInfo {
                    address: None,
                    running: false,
                }),
            },
        };
        st.sandboxes.insert(
            spec.name.clone(),
            Sandbox {
                spec: spec.clone(),
                info: info.clone(),
                listening: vec![],
                noted: vec![],
            },
        );
        Ok(info)
    }

    async fn start(&self, name: &str) -> Result<()> {
        self.record(Call::Start(name.into()));
        self.with(name, |s| {
            s.info.state = SandboxState::Running;
            if s.info.started_at.is_none() {
                s.info.started_at = Some(SystemTime::now());
            }
            if let Some(p) = s.info.proxy.as_mut() {
                p.running = true;
                p.address = Some(FAKE_PROXY_ADDR.parse().unwrap());
            }
        })
    }

    async fn stop(&self, name: &str) -> Result<()> {
        self.record(Call::Stop(name.into()));
        self.proxy.lock().unwrap().out.remove(name);
        self.with(name, |s| {
            s.info.state = SandboxState::Stopped;
            s.info.started_at = None;
            if let Some(p) = s.info.proxy.as_mut() {
                p.running = false;
            }
        })
    }

    async fn destroy(&self, name: &str) -> Result<()> {
        self.record(Call::Destroy(name.into()));
        self.state.lock().unwrap().sandboxes.remove(name);
        let mut p = self.proxy.lock().unwrap();
        p.out.remove(name);
        p.configs.remove(name);
        Ok(())
    }

    async fn inspect(&self, name: &str) -> Result<Option<SandboxInfo>> {
        Ok(self
            .state
            .lock()
            .unwrap()
            .sandboxes
            .get(name)
            .map(|s| s.info.clone()))
    }

    async fn list(&self) -> Result<Vec<SandboxInfo>> {
        Ok(self
            .state
            .lock()
            .unwrap()
            .sandboxes
            .values()
            .map(|s| s.info.clone())
            .collect())
    }

    async fn update_resources(&self, name: &str, resources: &Resources) -> Result<()> {
        self.record(Call::UpdateResources(name.into(), *resources));
        self.with(name, |s| {
            s.info.resources = *resources;
            s.spec.resources = *resources;
        })
    }

    async fn exec(&self, name: &str, req: ExecRequest) -> Result<ExecSession> {
        self.record(Call::Exec(name.into(), req.cmd.clone()));
        self.state
            .lock()
            .unwrap()
            .exec_requests
            .push((name.to_string(), req.clone()));
        let sb = self.with(name, |s| s.clone())?;
        if sb.info.state != SandboxState::Running {
            return Err(DriverError::Runtime(format!(
                "sandbox '{name}' is not running"
            )));
        }
        let mut args: Vec<&str> = req.cmd.iter().map(String::as_str).collect();
        // `sh -c '<script ending in exec "$@">' NAME cmd...` (fortling's agent
        // wrapper): run cmd.
        if let ["sh", "-c", script, _name, ..] = args.as_slice()
            && script.trim_end().ends_with(r#"exec "$@""#)
        {
            args.drain(..4);
        }
        let control = Arc::new(FakeControl::default());

        // fortling's command collector: hand over (and forget) noted commands.
        if let ["sh", "-c", script] = args.as_slice()
            && script.contains(".fortling-commands")
        {
            let noted = self.with(name, |s| std::mem::take(&mut s.noted))?;
            let out: String = noted
                .iter()
                .enumerate()
                .map(|(i, (us, cwd, cmd))| {
                    let mut body = cwd.as_bytes().to_vec();
                    body.push(0);
                    body.extend_from_slice(cmd.as_bytes());
                    format!("{us}-{i}.cmd {}\n", base64(&body))
                })
                .collect();
            *control.code.lock().unwrap() = Some(0);
            return Ok(ExecSession {
                stdin: Box::pin(tokio::io::sink()),
                output: stream::iter(vec![Ok(ExecOutput::Stdout(Bytes::from(out)))]).boxed(),
                control,
            });
        }

        // fortling's attachment script: keep the archive it would unpack.
        if let ["sh", "-c", _, "fortling-attach", ..] = args.as_slice() {
            let mut s = cat_session(control);
            let state = self.state.clone();
            let mut input = s.output;
            s.output = stream::once(async move {
                let mut tar = vec![];
                while let Some(Ok(ExecOutput::Stdout(b))) = input.next().await {
                    tar.extend_from_slice(&b);
                }
                state.lock().unwrap().attached.push(tar);
                Ok(ExecOutput::Stdout(Bytes::new()))
            })
            .boxed();
            return Ok(s);
        }

        // fortling's check for the agent CLI.
        if let ["sh", "-c", _, "fortling-agent-check", cmd, version] = args.as_slice() {
            let out = match self.state.lock().unwrap().clis.get(*cmd) {
                Some(v) if *version == "version" => format!("found\n{v}"),
                Some(_) => "found\n".into(),
                None => "missing\n".into(),
            };
            *control.code.lock().unwrap() = Some(0);
            return Ok(ExecSession {
                stdin: Box::pin(tokio::io::sink()),
                output: stream::iter(vec![Ok(ExecOutput::Stdout(Bytes::from(out)))]).boxed(),
                control,
            });
        }

        // `cat` with no args: echo stdin back until EOF.
        if args == ["cat"] {
            return Ok(cat_session(control));
        }

        let (code, out, err) = simulate(&sb, &args);
        *control.code.lock().unwrap() = Some(code);
        let mut chunks = vec![];
        if !out.is_empty() {
            chunks.push(Ok(ExecOutput::Stdout(Bytes::from(out))));
        }
        if !err.is_empty() {
            chunks.push(Ok(ExecOutput::Stderr(Bytes::from(err))));
        }
        Ok(ExecSession {
            stdin: Box::pin(tokio::io::sink()),
            output: stream::iter(chunks).boxed(),
            control,
        })
    }

    async fn has_image(&self, tag: &str) -> Result<bool> {
        Ok(self.state.lock().unwrap().images.contains_key(tag))
    }

    async fn image_id(&self, image: &str) -> Result<String> {
        let st = self.state.lock().unwrap();
        Ok(st
            .image_ids
            .get(image)
            .cloned()
            .unwrap_or_else(|| format!("sha256:fake-{image}")))
    }

    async fn build_image(&self, req: &BuildRequest) -> Result<bool> {
        let mut st = self.state.lock().unwrap();
        if let Some(prefix) = &st.failing_builds
            && req.tag.starts_with(prefix.as_str())
        {
            return Err(DriverError::Runtime(format!(
                "building {}: failed",
                req.tag
            )));
        }
        if st.images.contains_key(&req.tag) {
            return Ok(false);
        }
        st.calls.push(Call::BuildImage(req.tag.clone()));
        st.images.insert(req.tag.clone(), req.clone());
        Ok(true)
    }

    async fn run_tool(&self, image: &str, cmd: Vec<String>) -> Result<String> {
        let mut st = self.state.lock().unwrap();
        st.calls.push(Call::RunTool(image.to_string(), cmd.clone()));
        // fortling's image probe.
        if let [_, _, _, name, bin] = cmd.as_slice()
            && name == "fortling-image-probe"
        {
            let mut found = st
                .image_features
                .clone()
                .unwrap_or_else(|| vec!["git".into(), "gh-ready".into()]);
            if st.clis.contains_key(bin) {
                found.push("cli".into());
            }
            found.push("probed".into());
            return Ok(found.join("\n") + "\n");
        }
        Ok(st
            .tool_output
            .get(&cmd.join(" "))
            .cloned()
            .unwrap_or_else(|| "1.0.0\n".into()))
    }

    async fn remove_volumes(&self, name: &str) -> Result<Vec<String>> {
        let mut st = self.state.lock().unwrap();
        st.calls.push(Call::RemoveVolumes(name.to_string()));
        let gone: Vec<String> = st
            .volumes
            .iter()
            .filter(|(_, s)| *s == name)
            .map(|(v, _)| v.clone())
            .collect();
        for v in &gone {
            st.volumes.remove(v);
        }
        Ok(gone)
    }

    async fn connect_port(&self, name: &str, port: u16) -> Result<PortConn> {
        self.record(Call::ConnectPort(name.into(), port));
        let running = self.with(name, |s| s.info.state == SandboxState::Running)?;
        if !running {
            return Err(DriverError::Runtime(format!(
                "sandbox '{name}' is not running"
            )));
        }
        let target = self
            .state
            .lock()
            .unwrap()
            .port_targets
            .get(&(name.to_string(), port))
            .copied()
            .ok_or_else(|| DriverError::Runtime(format!("port {port}: connection refused")))?;
        let stream = tokio::net::TcpStream::connect(target)
            .await
            .map_err(|e| DriverError::Runtime(format!("port {port}: {e}")))?;
        let (r, w) = stream.into_split();
        Ok(PortConn::new(Box::pin(r), Box::pin(w)))
    }

    async fn list_listening_ports(&self, name: &str) -> Result<Vec<ListeningPort>> {
        let (state, ports) = self.with(name, |s| (s.info.state, s.listening.clone()))?;
        if state != SandboxState::Running {
            return Err(DriverError::Runtime(format!(
                "sandbox '{name}' is not running"
            )));
        }
        Ok(ports)
    }

    async fn proxy_channel(&self, name: &str) -> Result<ProxyChannel> {
        let running = self.with(name, |s| s.info.proxy.as_ref().map(|p| p.running))?;
        match running {
            None => return Err(DriverError::InvalidSpec(format!("'{name}' has no proxy"))),
            Some(false) => {
                return Err(DriverError::Runtime(format!(
                    "the proxy of '{name}' is not running"
                )));
            }
            Some(true) => {}
        }
        let (daemon_end, proxy_end) = tokio::io::duplex(64 * 1024);
        let (daemon_r, daemon_w) = tokio::io::split(daemon_end);
        let (proxy_r, mut proxy_w) = tokio::io::split(proxy_end);
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        {
            let mut p = self.proxy.lock().unwrap();
            p.out.insert(name.to_string(), tx.clone());
            *p.channels_opened.entry(name.to_string()).or_default() += 1;
        }
        tokio::spawn(async move {
            while let Some(mut line) = rx.recv().await {
                line.push('\n');
                if proxy_w.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
            }
        });
        let state = self.proxy.clone();
        let sandbox = name.to_string();
        tokio::spawn(async move {
            let mut lines = tokio::io::BufReader::new(proxy_r).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else {
                    continue;
                };
                let reply = match v["type"].as_str() {
                    Some("hello") => {
                        r#"{"type":"hello","protocol":1,"version":"fake"}"#.to_string()
                    }
                    Some("config") => {
                        let g = v["generation"].as_u64().unwrap_or(0);
                        state
                            .lock()
                            .unwrap()
                            .configs
                            .entry(sandbox.clone())
                            .or_default()
                            .push(v);
                        format!(r#"{{"type":"ready","generation":{g}}}"#)
                    }
                    _ => continue,
                };
                if tx.send(reply).is_err() {
                    break;
                }
            }
        });
        let output = stream::unfold(daemon_r, |mut r| async move {
            let mut buf = vec![0u8; 8192];
            match r.read(&mut buf).await {
                Ok(0) | Err(_) => None,
                Ok(n) => {
                    buf.truncate(n);
                    Some((Ok(ExecOutput::Stdout(Bytes::from(buf))), r))
                }
            }
        })
        .boxed();
        Ok(ProxyChannel {
            stdin: Box::pin(daemon_w),
            output,
        })
    }
}

fn cat_session(control: Arc<FakeControl>) -> ExecSession {
    // stdin writes into one end of a pipe; stdout reads from the other end.
    let (stdin_end, stdout_end) = tokio::io::duplex(64 * 1024);
    let (_, write_half) = tokio::io::split(stdin_end);
    let read_half = stdout_end;
    let ctl = control.clone();
    let output = stream::unfold(read_half, move |mut r| {
        let ctl = ctl.clone();
        async move {
            let mut buf = vec![0u8; 8192];
            match r.read(&mut buf).await {
                Ok(0) | Err(_) => {
                    *ctl.code.lock().unwrap() = Some(0);
                    None
                }
                Ok(n) => {
                    buf.truncate(n);
                    Some((Ok(ExecOutput::Stdout(Bytes::from(buf))), r))
                }
            }
        }
    })
    .boxed();
    ExecSession {
        stdin: Box::pin(Loopback(write_half)),
        output,
        control,
    }
}

/// stdin writer for the `cat` simulation: shutting it down closes the pipe, which
/// ends the output stream (EOF), as a real `cat` would on stdin EOF.
struct Loopback(tokio::io::WriteHalf<tokio::io::DuplexStream>);

impl tokio::io::AsyncWrite for Loopback {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.0).poll_write(cx, buf)
    }
    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

#[derive(Default)]
struct FakeControl {
    code: Mutex<Option<i64>>,
    sizes: Mutex<Vec<TermSize>>,
}

#[async_trait]
impl ExecControl for FakeControl {
    async fn resize(&self, size: TermSize) -> Result<()> {
        self.sizes.lock().unwrap().push(size);
        Ok(())
    }
    async fn exit_code(&self) -> Result<Option<i64>> {
        Ok(*self.code.lock().unwrap())
    }
}

const BASE_ROOT: &[&str] = &[
    "bin", "boot", "dev", "etc", "home", "lib", "media", "mnt", "opt", "proc", "root", "run",
    "sbin", "srv", "sys", "tmp", "usr", "var",
];

/// Standard base64 with padding (what `base64 -w0` prints).
fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = ((c[0] as u32) << 16)
            | ((*c.get(1).unwrap_or(&0) as u32) << 8)
            | (*c.get(2).unwrap_or(&0) as u32);
        for i in 0..4 {
            if i <= c.len() {
                out.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn simulate(sb: &Sandbox, args: &[&str]) -> (i64, Vec<u8>, Vec<u8>) {
    match args {
        ["ls", "/"] => {
            let mut names: BTreeSet<String> = BASE_ROOT.iter().map(|s| s.to_string()).collect();
            let targets = sb.spec.mounts.iter().map(|m| &m.target);
            for t in targets.chain(sb.spec.tmpfs.iter().map(|t| &t.target)) {
                if let Some(top) = t.trim_start_matches('/').split('/').next() {
                    names.insert(top.to_string());
                }
            }
            let out = names.into_iter().collect::<Vec<_>>().join("\n") + "\n";
            (0, out.into_bytes(), vec![])
        }
        ["cat", "/proc/self/mountinfo"] => (0, mountinfo(&sb.spec).into_bytes(), vec![]),
        ["cat", "/proc/net/tcp", "/proc/net/tcp6"] => {
            let mut out = String::from("  sl  local_address rem_address   st\n");
            for (i, p) in sb.listening.iter().enumerate() {
                let addr = if p.loopback_only {
                    "0100007F"
                } else {
                    "00000000"
                };
                out += &format!("   {i}: {addr}:{:04X} 00000000:0000 0A\n", p.port);
            }
            (0, out.into_bytes(), vec![])
        }
        ["echo", rest @ ..] => (0, format!("{}\n", rest.join(" ")).into_bytes(), vec![]),
        ["env"] => {
            let out: String = sb
                .spec
                .env
                .iter()
                .map(|(k, v)| format!("{k}={v}\n"))
                .collect();
            (0, out.into_bytes(), vec![])
        }
        ["true"] => (0, vec![], vec![]),
        ["false"] => (1, vec![], vec![]),
        [cmd, ..] => (
            127,
            vec![],
            format!("fake: {cmd}: command not found\n").into_bytes(),
        ),
        [] => (127, vec![], b"fake: empty command\n".to_vec()),
    }
}

/// `/proc/self/mountinfo` as a container runtime would produce it: overlay root,
/// the usual pseudo filesystems, then the sandbox's own mounts.
fn mountinfo(spec: &SandboxSpec) -> String {
    let mut lines = vec![
        "1 0 0:30 / / rw,relatime - overlay overlay rw".to_string(),
        "2 1 0:31 / /proc rw,nosuid,nodev,noexec - proc proc rw".to_string(),
        "3 1 0:32 / /dev rw,nosuid - tmpfs tmpfs rw".to_string(),
        "4 1 0:33 / /sys ro,nosuid,nodev,noexec - sysfs sysfs ro".to_string(),
    ];
    let mut id = 10;
    for m in &spec.mounts {
        let opt = if m.readonly { "ro" } else { "rw" };
        lines.push(format!(
            "{id} 1 0:40 {} {} {opt},relatime - virtiofs share rw",
            m.host.display(),
            m.target
        ));
        id += 1;
    }
    for t in &spec.tmpfs {
        lines.push(format!(
            "{id} 1 0:41 / {} rw,nosuid,nodev - tmpfs tmpfs rw",
            t.target
        ));
        id += 1;
    }
    lines.join("\n") + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    fn spec(name: &str) -> SandboxSpec {
        SandboxSpec {
            local_image: false,
            helper_image: None,
            name: name.into(),
            image: "img".into(),
            isolation: Isolation::Container,
            resources: Resources {
                cpus: 1.0,
                memory_bytes: 1 << 30,
                pids: 100,
            },
            mounts: vec![Mount {
                host: "/repo".into(),
                target: "/workspace".into(),
                readonly: false,
            }],
            volumes: vec![],
            tmpfs: vec![Tmpfs {
                target: "/home/agent".into(),
                size_bytes: 1 << 20,
            }],
            network: NetworkSpec::None,
            env: Default::default(),
            user: "1000:1000".into(),
            workdir: "/workspace".into(),
            hostname: name.into(),
            labels: Default::default(),
        }
    }

    #[tokio::test]
    async fn lifecycle_and_exec() {
        let d = FakeDriver::default();
        d.create(&spec("a")).await.unwrap();
        assert!(
            d.exec(
                "a",
                ExecRequest {
                    cmd: vec!["true".into()],
                    tty: false,
                    size: None,
                    env: Default::default(),
                    workdir: None,
                    stdin: false
                }
            )
            .await
            .is_err()
        );
        d.start("a").await.unwrap();
        let (code, out, _) = run_to_completion(&d, "a", &["ls", "/"]).await.unwrap();
        assert_eq!(code, 0);
        let out = String::from_utf8(out).unwrap();
        assert!(out.lines().any(|l| l == "workspace"));
        let (code, _, err) = run_to_completion(&d, "a", &["nope"]).await.unwrap();
        assert_eq!(code, 127);
        assert!(!err.is_empty());
        d.destroy("a").await.unwrap();
        assert!(d.inspect("a").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn cat_echoes_stdin_until_eof() {
        let d = FakeDriver::default();
        d.create(&spec("a")).await.unwrap();
        d.start("a").await.unwrap();
        let mut s = d
            .exec(
                "a",
                ExecRequest {
                    cmd: vec!["cat".into()],
                    tty: false,
                    size: None,
                    env: Default::default(),
                    workdir: None,
                    stdin: true,
                },
            )
            .await
            .unwrap();
        s.stdin.write_all(b"hello").await.unwrap();
        s.stdin.shutdown().await.unwrap();
        let mut got = vec![];
        while let Some(Ok(ExecOutput::Stdout(b))) = s.output.next().await {
            got.extend_from_slice(&b);
        }
        assert_eq!(got, b"hello");
        assert_eq!(s.control.exit_code().await.unwrap(), Some(0));
    }

    #[tokio::test]
    async fn refuses_root_and_unavailable_isolation() {
        let d = FakeDriver::default();
        let mut s = spec("a");
        s.user = "0:0".into();
        assert!(matches!(
            d.create(&s).await,
            Err(DriverError::InvalidSpec(_))
        ));
        let mut s = spec("b");
        s.isolation = Isolation::Gvisor;
        assert!(matches!(
            d.create(&s).await,
            Err(DriverError::IsolationUnavailable { .. })
        ));
    }

    #[tokio::test]
    async fn listening_ports_round_trip_through_proc_format() {
        let d = FakeDriver::default();
        d.create(&spec("a")).await.unwrap();
        d.start("a").await.unwrap();
        d.set_listening(
            "a",
            vec![ListeningPort {
                port: 3000,
                loopback_only: false,
            }],
        );
        let (_, out, _) = run_to_completion(&d, "a", &["cat", "/proc/net/tcp", "/proc/net/tcp6"])
            .await
            .unwrap();
        assert_eq!(
            parse_proc_net_tcp(&String::from_utf8(out).unwrap()),
            d.list_listening_ports("a").await.unwrap()
        );
    }
}
