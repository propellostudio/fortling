//! Egress and secrets for a session: the per-session CA and trust bundle, the
//! placeholders the sandbox sees, the config the proxy enforces, and the control
//! connection to the proxy (through the driver).
//!
//! Real secret values are read from the [`SecretStore`] when a config is pushed,
//! written once to the proxy's control stream, and not kept.

use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::net::IpAddr;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agentd_driver::{ExecOutput, ProxyChannel, SandboxDriver};
use agentd_proxy::protocol::{self, Ca, Egress, FromProxy, Inject, Listen, PROTOCOL, ToProxy};
use agentd_secrets::{SecretRef, SecretStore};
use agentd_spec::ResolvedSpec;
use agentd_spec::model::EgressDefault;
use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use futures_util::StreamExt;
use tokio::io::AsyncWriteExt;
use tokio::sync::{Mutex, watch};

/// Where the sandbox finds the trust bundle and the sandbox CA.
pub const BUNDLE_TARGET: &str = "/etc/ssl/certs/ca-certificates.crt";
pub const CA_TARGET: &str = "/etc/agentd/ca.pem";

const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
const READY_TIMEOUT: Duration = Duration::from_secs(15);

/// Does this spec need a network (and so a proxy)? With nothing allowed and no
/// secrets the sandbox gets no network at all, which is stronger.
pub fn needs_proxy(spec: &ResolvedSpec) -> bool {
    spec.network.egress.default == EgressDefault::Allow
        || !spec.network.egress.allow.is_empty()
        || !spec.secrets.is_empty()
}

/// Files under `<state>/sessions/<id>/`.
pub struct SessionFiles {
    pub dir: PathBuf,
}

impl SessionFiles {
    pub fn new(state_dir: &Path, id: &str) -> Self {
        SessionFiles {
            dir: state_dir.join("sessions").join(id),
        }
    }
    pub fn ca_cert(&self) -> PathBuf {
        self.dir.join("ca.pem")
    }
    fn ca_key(&self) -> PathBuf {
        self.dir.join("ca.key")
    }
    pub fn bundle(&self) -> PathBuf {
        self.dir.join("ca-bundle.pem")
    }
    /// Driver scratch space (resolv.conf). Holds nothing secret.
    pub fn net_dir(&self) -> PathBuf {
        self.dir.join("net")
    }

    /// Load the session CA, creating it (and the trust bundle) the first time.
    pub fn ensure_ca(&self, id: &str) -> Result<Ca> {
        std::fs::create_dir_all(&self.dir)?;
        std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o700))?;
        let ca = match (
            std::fs::read_to_string(self.ca_cert()),
            std::fs::read_to_string(self.ca_key()),
        ) {
            (Ok(cert_pem), Ok(key_pem)) => Ca { cert_pem, key_pem },
            _ => {
                let ca = agentd_proxy::tls::generate_ca(&format!("agentd sandbox CA ({id})"))
                    .map_err(|e| anyhow!(e))?;
                write_file(&self.ca_key(), ca.key_pem.as_bytes(), 0o600)?;
                write_file(&self.ca_cert(), ca.cert_pem.as_bytes(), 0o644)?;
                ca
            }
        };
        // Public roots plus the sandbox CA: replaces the image's system bundle, so
        // tools that read it (curl, git, Python, Go) trust inspected hosts too.
        let mut bundle = public_roots_pem();
        bundle.push_str(&ca.cert_pem);
        write_file(&self.bundle(), bundle.as_bytes(), 0o644)?;
        Ok(ca)
    }
}

fn write_file(path: &Path, data: &[u8], mode: u32) -> Result<()> {
    let tmp = path.with_extension("tmp");
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(mode)
        .open(&tmp)
        .with_context(|| tmp.display().to_string())?;
    f.write_all(data)?;
    f.sync_all()?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Mozilla's root set (the same list Debian ships) as PEM.
fn public_roots_pem() -> String {
    let mut out = String::new();
    for der in webpki_root_certs::TLS_SERVER_ROOT_CERTS {
        let b64 = base64::engine::general_purpose::STANDARD.encode(der.as_ref());
        out.push_str("-----BEGIN CERTIFICATE-----\n");
        for line in b64.as_bytes().chunks(64) {
            out.push_str(std::str::from_utf8(line).expect("base64 is ASCII"));
            out.push('\n');
        }
        out.push_str("-----END CERTIFICATE-----\n");
    }
    out
}

/// Placeholders for the spec's secrets: keep existing ones (the sandbox's
/// environment must not change under it), mint new ones, drop removed ones.
pub fn placeholders(
    spec: &ResolvedSpec,
    existing: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    spec.secrets
        .keys()
        .map(|name| {
            let p = existing
                .get(name)
                .cloned()
                .unwrap_or_else(agentd_secrets::placeholder);
            (name.clone(), p)
        })
        .collect()
}

/// Read every secret's real value. Fails with a hint naming the missing ones.
pub async fn read_secrets(
    store: Arc<dyn SecretStore>,
    spec: &ResolvedSpec,
) -> Result<HashMap<String, String>> {
    let refs: Vec<(String, String)> = spec
        .secrets
        .iter()
        .map(|(n, s)| (n.clone(), s.from.clone()))
        .collect();
    tokio::task::spawn_blocking(move || {
        let mut out = HashMap::new();
        let mut missing = vec![];
        for (name, from) in refs {
            let r: SecretRef = from.parse().map_err(|e| anyhow!("secrets.{name}: {e}"))?;
            match store.get(&r) {
                Ok(v) => {
                    out.insert(name, v.expose().to_string());
                }
                Err(agentd_secrets::SecretError::NotFound(_)) => missing.push((name, r)),
                Err(e) => bail!("secrets.{name}: {e}"),
            }
        }
        if !missing.is_empty() {
            let lines: Vec<String> = missing
                .iter()
                .map(|(n, r)| match r {
                    SecretRef::Keychain { .. } => format!("  {n}: {r} is not set. Store it with: agentd secrets set {r}"),
                    SecretRef::Env(v) => format!("  {n}: {r} is not set in the daemon's environment (export {v} before `agentd daemon`)"),
                })
                .collect();
            bail!("missing secrets:\n{}", lines.join("\n"));
        }
        Ok(out)
    })
    .await?
}

pub struct ConfigInputs<'a> {
    pub spec: &'a ResolvedSpec,
    pub placeholders: &'a BTreeMap<String, String>,
    pub values: &'a HashMap<String, String>,
    pub ca: Option<&'a Ca>,
    pub listen: IpAddr,
    pub extra_upstream_roots_pem: Option<&'a str>,
}

pub fn proxy_config(i: ConfigInputs<'_>, generation: u64) -> Result<protocol::Config> {
    let e = &i.spec.network.egress;
    let mut secrets = vec![];
    for (name, s) in &i.spec.secrets {
        secrets.push(protocol::Secret {
            name: name.clone(),
            placeholder: i
                .placeholders
                .get(name)
                .cloned()
                .ok_or_else(|| anyhow!("no placeholder for {name}"))?,
            value: i
                .values
                .get(name)
                .cloned()
                .ok_or_else(|| anyhow!("no value for {name}"))?,
            hosts: s.hosts.clone(),
            inject: Inject {
                headers: s.inject.headers,
                query: s.inject.query,
                body: s.inject.body,
            },
        });
    }
    if !secrets.is_empty() && i.ca.is_none() {
        bail!("secrets need the session CA");
    }
    Ok(protocol::Config {
        generation,
        listen: Listen {
            ip: i.listen,
            dns_port: 53,
            http_port: 80,
            https_port: 443,
        },
        egress: Egress {
            default_allow: e.default == EgressDefault::Allow,
            allow: e.allow.clone(),
            private_networks: e.private_networks == EgressDefault::Allow,
        },
        secrets,
        ca: i.ca.cloned(),
        extra_upstream_roots_pem: i.extra_upstream_roots_pem.map(str::to_string),
    })
}

#[derive(Debug, Clone, Default)]
struct ConnState {
    hello: Option<(u32, String)>,
    ready: u64,
    errors: u64,
    last_error: Option<String>,
    closed: bool,
}

struct Conn {
    stdin: Mutex<std::pin::Pin<Box<dyn tokio::io::AsyncWrite + Send>>>,
    state: watch::Receiver<ConnState>,
}

/// Control connections to the sessions' proxies.
pub struct Controller {
    logs_dir: PathBuf,
    conns: Mutex<HashMap<String, Arc<Conn>>>,
    generation: AtomicU64,
}

impl Controller {
    pub fn new(state_dir: &Path) -> Self {
        // Generations only need to increase; start from the clock so they also
        // increase across daemon restarts.
        let start = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(1);
        Controller {
            logs_dir: state_dir.join("logs"),
            conns: Mutex::default(),
            generation: AtomicU64::new(start),
        }
    }

    pub fn next_generation(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn log_path(&self, id: &str) -> PathBuf {
        self.logs_dir.join(format!("{id}.jsonl"))
    }

    /// Is a live control connection open?
    pub async fn connected(&self, id: &str) -> bool {
        self.conns
            .lock()
            .await
            .get(id)
            .is_some_and(|c| !c.state.borrow().closed)
    }

    pub async fn forget(&self, id: &str) {
        self.conns.lock().await.remove(id);
    }

    async fn conn(&self, driver: &dyn SandboxDriver, id: &str) -> Result<Arc<Conn>> {
        let mut conns = self.conns.lock().await;
        if let Some(c) = conns.get(id)
            && !c.state.borrow().closed
        {
            return Ok(c.clone());
        }
        let ProxyChannel { stdin, mut output } = driver
            .proxy_channel(id)
            .await
            .context("attaching to the egress proxy")?;
        let (tx, rx) = watch::channel(ConnState::default());
        let log = self.log_path(id);
        let session = id.to_string();
        tokio::spawn(async move {
            let mut buf: Vec<u8> = vec![];
            while let Some(chunk) = output.next().await {
                match chunk {
                    Ok(ExecOutput::Stdout(b)) => {
                        buf.extend_from_slice(&b);
                        while let Some(nl) = buf.iter().position(|&c| c == b'\n') {
                            let line: Vec<u8> = buf.drain(..=nl).collect();
                            handle_line(&session, &line, &tx, &log);
                        }
                    }
                    Ok(ExecOutput::Stderr(b)) => {
                        tracing::debug!(session = %session, "proxy: {}", String::from_utf8_lossy(&b).trim_end())
                    }
                    Err(e) => {
                        tracing::debug!(session = %session, "proxy channel error: {e}");
                        break;
                    }
                }
            }
            tx.send_modify(|s| s.closed = true);
        });
        let conn = Arc::new(Conn {
            stdin: Mutex::new(stdin),
            state: rx,
        });
        // Version check before anything else is sent.
        send_line(&conn, &ToProxy::Hello).await?;
        let mut st = conn.state.clone();
        let hello = tokio::time::timeout(
            HELLO_TIMEOUT,
            st.wait_for(|s| s.hello.is_some() || s.closed),
        )
        .await
        .map_err(|_| anyhow!("the egress proxy did not answer"))?
        .map_err(|_| anyhow!("the egress proxy went away"))?
        .hello
        .clone();
        match hello {
            Some((p, _)) if p == PROTOCOL => {}
            Some((p, v)) => bail!(
                "the egress proxy image speaks protocol {p} (version {v}); this agentd needs {PROTOCOL}: rebuild it with scripts/build-proxy-image.sh"
            ),
            None => bail!("the egress proxy closed its control stream"),
        }
        conns.insert(id.to_string(), conn.clone());
        Ok(conn)
    }

    /// Send a config and wait until the proxy enforces it.
    pub async fn push(
        &self,
        driver: &dyn SandboxDriver,
        id: &str,
        cfg: protocol::Config,
    ) -> Result<()> {
        let conn = self.conn(driver, id).await?;
        let generation = cfg.generation;
        let errors_before = conn.state.borrow().errors;
        send_line(&conn, &ToProxy::Config(Box::new(cfg))).await?;
        let mut st = conn.state.clone();
        let s = tokio::time::timeout(
            READY_TIMEOUT,
            st.wait_for(|s| s.ready >= generation || s.errors > errors_before || s.closed),
        )
        .await
        .map_err(|_| anyhow!("the egress proxy did not confirm its configuration"))?
        .map_err(|_| anyhow!("the egress proxy went away"))?
        .clone();
        if s.ready >= generation {
            Ok(())
        } else if let Some(e) = s.last_error.filter(|_| s.errors > errors_before) {
            bail!("the egress proxy rejected its configuration: {e}")
        } else {
            self.forget(id).await;
            bail!("the egress proxy closed its control stream")
        }
    }
}

async fn send_line(conn: &Conn, msg: &ToProxy) -> Result<()> {
    let mut line = serde_json::to_vec(msg)?;
    line.push(b'\n');
    let mut w = conn.stdin.lock().await;
    w.write_all(&line)
        .await
        .context("writing to the egress proxy")?;
    w.flush().await.context("writing to the egress proxy")?;
    Ok(())
}

fn handle_line(session: &str, line: &[u8], tx: &watch::Sender<ConnState>, log: &Path) {
    let Ok(msg) = serde_json::from_slice::<FromProxy>(line) else {
        tracing::debug!(session, "unparsable line from the proxy");
        return;
    };
    match msg {
        FromProxy::Hello { protocol, version } => {
            tx.send_modify(|s| s.hello = Some((protocol, version)))
        }
        FromProxy::Ready { generation } => tx.send_modify(|s| s.ready = s.ready.max(generation)),
        FromProxy::Error { message } => {
            tracing::warn!(session, "egress proxy: {message}");
            tx.send_modify(|s| {
                s.errors += 1;
                s.last_error = Some(message);
            })
        }
        FromProxy::Event(e) => {
            if let Err(err) = append_event(log, &e) {
                tracing::warn!(session, "cannot write the session log: {err:#}");
            }
        }
    }
}

/// One JSON line per event: `{"ts": <unix millis>, "source": "egress", ...event}`.
fn append_event(path: &Path, e: &protocol::Event) -> Result<()> {
    let mut v = serde_json::to_value(e)?;
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    if let Some(o) = v.as_object_mut() {
        let mut out = serde_json::Map::new();
        out.insert("ts".into(), ts.into());
        out.insert("source".into(), "egress".into());
        out.extend(std::mem::take(o));
        *o = out;
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)?;
    let mut line = serde_json::to_vec(&v)?;
    line.push(b'\n');
    f.write_all(&line)?;
    Ok(())
}

/// The last `n` lines of a session's log.
pub fn tail_log(path: &Path, n: usize) -> Result<Vec<serde_json::Value>> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e.into()),
    };
    let lines: Vec<&str> = text.lines().collect();
    Ok(lines[lines.len().saturating_sub(n)..]
        .iter()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundle_is_pem_with_many_roots() {
        let pem = public_roots_pem();
        assert!(pem.matches("BEGIN CERTIFICATE").count() > 100);
        assert!(agentd_proxy::tls::pem_certs(&pem).unwrap().len() > 100);
    }

    #[test]
    fn placeholders_are_stable_and_follow_the_spec() {
        let (_, spec, _) = agentd_spec::resolve(
            "version: 1\nsecrets: { A: { from: 'env://A', hosts: [a.com] }, B: { from: 'env://B', hosts: [b.com] } }\n",
            None,
        )
        .unwrap();
        let first = placeholders(&spec, &BTreeMap::new());
        assert_eq!(first.len(), 2);
        assert!(first["A"].starts_with("agp_placeholder_"));
        let again = placeholders(&spec, &first);
        assert_eq!(first, again);
        let (_, only_a, _) = agentd_spec::resolve(
            "version: 1\nsecrets: { A: { from: 'env://A', hosts: [a.com] } }\n",
            None,
        )
        .unwrap();
        let p = placeholders(&only_a, &first);
        assert_eq!(p.len(), 1);
        assert_eq!(p["A"], first["A"]);
    }
}
