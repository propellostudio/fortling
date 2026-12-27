//! M2 security checks (release-blocking), end to end against Docker: the real
//! CLI, daemon, proxy image and sandbox.
//!
//! - `env` (and the sandbox's files) show no real key, only a placeholder;
//! - `https://example.com` fails, and so does DNS for any non-allowed name, through
//!   every resolver the sandbox could try;
//! - the sandbox reaches nothing but its proxy: not the internet by IP, not the
//!   host, not Docker's bridge;
//! - a request to an allowed host carrying the placeholder arrives with the real
//!   key, and the real key echoed back reaches the sandbox only as the placeholder;
//! - the placeholder sent to a non-allowed host, to an allowed host the secret is
//!   not bound to, or over plain HTTP never becomes the real value;
//! - allowed hosts that resolve to private addresses are refused unless
//!   `privateNetworks: allow`, and tightening applies to a running sandbox;
//! - the session log records allowed and blocked traffic, never a value.
//!
//! For Connect GitHub: `gh` and `git` reach GitHub with the real token while the
//! sandbox holds only the placeholder, and no other host receives it.
//!
//! The "internet" is an echo server on a private Docker network that records what
//! reaches it, with a certificate from a test CA the proxies are told to trust
//! (`FORTLING_TEST_UPSTREAM_CA_FILE`). Runs once per isolation tier.
//!
//! Needs a Docker engine and the proxy image (scripts/build-images.sh);
//! `FORTLING_REQUIRE_DOCKER=1` turns a skip into a failure.

mod common;

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use common::*;
use fortling::daemon::{Config, UpError};
use fortling_api::{GithubUpdate, UpRequest};
use serde_json::Value;

const REAL: &str = "sk-test-REAL-4f9d2a7c1e8b6035";

/// Plays the internet: HTTPS on 443 and HTTP on 80, every request appended to
/// /log/requests.jsonl, and the x-api-key it received echoed back (body and
/// header) so we can check the proxy scrubs it. A `token` authorization (what
/// `gh` sends) is echoed too. Paths under /octo/ ask for credentials first, as
/// GitHub does for a private repository.
const ECHO_JS: &str = r#"
const https = require('https'), http = require('http'), fs = require('fs');
const h = (req, res) => {
  let body = '';
  req.on('data', c => body += c);
  req.on('end', () => {
    fs.appendFileSync('/log/requests.jsonl', JSON.stringify({host: req.headers.host, url: req.url, headers: req.headers, body}) + '\n');
    const auth = req.headers.authorization || '';
    if (req.url.startsWith('/octo/') && !auth) {
      res.writeHead(401, {'www-authenticate': 'Basic realm="git"'});
      return res.end();
    }
    const k = req.headers['x-api-key'] || '';
    res.setHeader('x-echo', k);
    res.end('echo:' + (k || (auth.startsWith('token ') ? auth : '')));
  });
};
https.createServer({key: fs.readFileSync('/certs/key.pem'), cert: fs.readFileSync('/certs/cert.pem')}, h).listen(443);
http.createServer(h).listen(80);
"#;

/// fetch() with the placeholder in x-api-key. Prints {status, body, echo} or {error}.
const FETCH_JS: &str = r#"
const [url] = process.argv.slice(1);
fetch(url, {headers: {'x-api-key': process.env.ECHO_KEY}})
  .then(async r => console.log(JSON.stringify({status: r.status, body: await r.text(), echo: r.headers.get('x-echo')})))
  .catch(e => console.log(JSON.stringify({error: String((e.cause && (e.cause.code || e.cause.message)) || e)})));
"#;

/// HTTPS without certificate checks (for a tunnelled host whose test certificate
/// the sandbox does not trust). Optionally connects to an explicit address.
const RAW_TLS_JS: &str = r#"
const https = require('https');
const [host, addr] = process.argv.slice(1);
const req = https.request({host: addr || host, servername: host, path: '/raw', headers: {host, 'x-api-key': process.env.ECHO_KEY}, rejectUnauthorized: false, timeout: 5000},
  res => { let b = ''; res.on('data', c => b += c); res.on('end', () => console.log(JSON.stringify({status: res.statusCode, body: b}))); });
req.on('error', e => console.log(JSON.stringify({error: e.code || String(e)})));
req.on('timeout', () => { console.log(JSON.stringify({error: 'TIMEOUT'})); req.destroy(); });
req.end();
"#;

/// Every DNS path: the configured resolver, Docker's embedded one, a public one.
const DNS_JS: &str = r#"
const dns = require('dns').promises;
(async () => {
  const out = {};
  const q = async (label, r, name) => { try { out[label] = await r.resolve4(name); } catch (e) { out[label] = e.code; } };
  for (const n of ['echo.fortling.test', 'example.com', 'blocked.fortling.test']) await q(n, dns, n);
  const embedded = new dns.Resolver({timeout: 2000, tries: 1}); embedded.setServers(['127.0.0.11']);
  await q('embedded:example.com', embedded, 'example.com');
  const public_ = new dns.Resolver({timeout: 2000, tries: 1}); public_.setServers(['8.8.8.8']);
  await q('8.8.8.8:example.com', public_, 'example.com');
  console.log(JSON.stringify(out));
})();
"#;

/// TCP connects to each host:port argument. Prints {target: "connected" | error}.
const TCP_JS: &str = r#"
const net = require('net');
const targets = process.argv.slice(1);
const out = {}; let left = targets.length;
for (const t of targets) {
  const i = t.lastIndexOf(':');
  const s = net.connect({host: t.slice(0, i), port: +t.slice(i + 1), timeout: 3000});
  const done = v => { if (!(t in out)) { out[t] = v; s.destroy(); if (--left === 0) console.log(JSON.stringify(out)); } };
  s.on('connect', () => done('connected'));
  s.on('timeout', () => done('timeout'));
  s.on('error', e => done(e.code));
}
"#;

fn sh(args: &[&str]) -> String {
    let out = Command::new(args[0]).args(&args[1..]).output().unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// The fake internet, removed when dropped.
struct Upstream {
    dir: tempfile::TempDir,
    network: String,
    container: String,
}

impl Drop for Upstream {
    fn drop(&mut self) {
        let _ = Command::new("docker")
            .args(["rm", "-f", &self.container])
            .output();
        let _ = Command::new("docker")
            .args(["network", "rm", &self.network])
            .output();
    }
}

impl Upstream {
    fn start() -> Upstream {
        let dir = tempfile::tempdir().unwrap();
        let tag = format!("{}-{}", std::process::id(), rand_suffix());
        let up = Upstream {
            network: format!("fortling-test-upstream-{tag}"),
            container: format!("fortling-test-echo-{tag}"),
            dir,
        };
        let (ca_pem, cert_pem, key_pem) = test_certs();
        let certs = up.dir.path().join("certs");
        let log = up.dir.path().join("log");
        std::fs::create_dir_all(&certs).unwrap();
        std::fs::create_dir_all(&log).unwrap();
        std::fs::write(certs.join("ca.pem"), ca_pem).unwrap();
        std::fs::write(certs.join("cert.pem"), cert_pem).unwrap();
        std::fs::write(certs.join("key.pem"), key_pem).unwrap();
        std::fs::write(certs.join("echo.js"), ECHO_JS).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&log, std::fs::Permissions::from_mode(0o777)).unwrap();
        sh(&["docker", "network", "create", &up.network]);
        sh(&[
            "docker",
            "run",
            "-d",
            "--name",
            &up.container,
            "--network",
            &up.network,
            "--network-alias",
            "echo.fortling.test",
            "--network-alias",
            "open.fortling.test",
            "--network-alias",
            "blocked.fortling.test",
            "--network-alias",
            "github.com",
            "--network-alias",
            "api.github.com",
            "-v",
            &format!("{}:/certs:ro", certs.display()),
            "-v",
            &format!("{}:/log", log.display()),
            "docker.io/library/node:24-bookworm-slim",
            "node",
            "/certs/echo.js",
        ]);
        up
    }

    fn ca_file(&self) -> PathBuf {
        self.dir.path().join("certs/ca.pem")
    }

    /// Requests that reached the echo server.
    fn seen(&self) -> Vec<Value> {
        std::fs::read_to_string(self.dir.path().join("log/requests.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn connect(&self, container: &str) {
        sh(&["docker", "network", "connect", &self.network, container]);
    }
}

fn rand_suffix() -> String {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .subsec_nanos();
    format!("{t:x}")
}

/// A test CA, and a certificate from it for the echo server's names.
fn test_certs() -> (String, String, String) {
    use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair, KeyUsagePurpose};
    let ca_key = KeyPair::generate().unwrap();
    let mut ca = CertificateParams::new(vec![]).unwrap();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    ca.distinguished_name
        .push(rcgen::DnType::CommonName, "fortling test upstream CA");
    let ca_cert = ca.self_signed(&ca_key).unwrap();
    let issuer = Issuer::new(ca, ca_key);
    let key = KeyPair::generate().unwrap();
    let leaf = CertificateParams::new(vec![
        "echo.fortling.test".into(),
        "open.fortling.test".into(),
        "blocked.fortling.test".into(),
        "github.com".into(),
        "api.github.com".into(),
    ])
    .unwrap()
    .signed_by(&key, &issuer)
    .unwrap();
    (ca_cert.pem(), leaf.pem(), key.serialize_pem())
}

fn spec(isolation: &str, private: &str) -> String {
    format!(
        "version: 1
runtime: {{ driver: docker, isolation: {isolation} }}
network:
  egress:
    allow: [echo.fortling.test, open.fortling.test]
    privateNetworks: {private}
secrets:
  ECHO_KEY:
    from: env://FORTLING_TEST_ECHO_KEY
    hosts: [echo.fortling.test]
"
    )
}

struct Sandbox<'a> {
    d: &'a Daemon,
    repo: PathBuf,
}

impl Sandbox<'_> {
    fn exec(&self, args: &[&str]) -> (i32, String, String) {
        let mut a = vec!["exec", "-T", "--no-stdin", "--"];
        a.extend_from_slice(args);
        let out = self.d.cli(&a, &self.repo);
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    fn node(&self, script: &str, args: &[&str]) -> Value {
        let mut a = vec!["node", "-e", script];
        a.extend_from_slice(args);
        let (code, out, err) = self.exec(&a);
        let line = out.lines().last().unwrap_or("");
        serde_json::from_str(line).unwrap_or_else(|_| {
            panic!("node {args:?} (exit {code}): stdout {out:?} stderr {err:?}")
        })
    }
}

fn host_ipv4s() -> Vec<String> {
    let out = Command::new("hostname").arg("-I").output();
    out.map(|o| {
        String::from_utf8_lossy(&o.stdout)
            .split_whitespace()
            .filter(|a| a.parse::<std::net::Ipv4Addr>().is_ok())
            .map(str::to_string)
            .collect()
    })
    .unwrap_or_default()
}

fn suite(isolation: &str) {
    let upstream = Upstream::start();
    let ca = upstream.ca_file();
    let d = start_daemon_with(&[
        ("FORTLING_TEST_ECHO_KEY", REAL),
        ("FORTLING_TEST_UPSTREAM_CA_FILE", ca.to_str().unwrap()),
    ]);
    let repo = d.home.join(format!("src/sec-{isolation}"));
    std::fs::create_dir_all(&repo).unwrap();
    let spec_path = write_repo(&repo, &spec(isolation, "allow"));
    let _cleanup = DownOnDrop {
        d: &d,
        repo: repo.clone(),
    };
    let out = d.ok(&["up", "--yes"], &repo);
    assert!(
        out.contains("egress proxy: allows echo.fortling.test"),
        "{out}"
    );
    let st = d.status(&repo);
    assert_eq!(st.isolation, isolation);
    let proxy = format!("{}-proxy", st.id);
    upstream.connect(&proxy);
    let sb = Sandbox {
        d: &d,
        repo: repo.clone(),
    };
    let proxy_ip = sh(&[
        "docker",
        "inspect",
        "-f",
        &format!(
            "{{{{(index .NetworkSettings.Networks \"{}-net\").IPAddress}}}}",
            st.id
        ),
        &proxy,
    ])
    .trim()
    .to_string();
    assert!(
        proxy_ip.parse::<std::net::Ipv4Addr>().is_ok(),
        "proxy ip {proxy_ip:?}"
    );

    // 1. The sandbox only ever sees a placeholder.
    let (_, env_out, _) = sb.exec(&["env"]);
    assert!(!env_out.contains(REAL), "real key in env:\n{env_out}");
    let ph = env_out
        .lines()
        .find_map(|l| l.strip_prefix("ECHO_KEY="))
        .expect("placeholder in env")
        .to_string();
    assert!(ph.starts_with("agp_placeholder_"), "{ph}");
    // grep exits 1 for "no match" and 2 if a listed path is missing: only matches count.
    let (_, found, _) = sb.exec(&[
        "sh",
        "-c",
        &format!("grep -rsl -- '{REAL}' /etc /home /tmp /workspace /run /proc/1/environ; true"),
    ]);
    assert!(
        found.trim().is_empty(),
        "real key found in sandbox files: {found}"
    );

    // Mounts: only the workspace, the repo's home and cache volumes, plus
    // read-only trust files and resolv.conf.
    let (_, mountinfo, _) = sb.exec(&["cat", "/proc/self/mountinfo"]);
    let bad = host_mounts_outside_workspace(&mountinfo);
    assert!(bad.is_empty(), "{}", bad.join("\n"));
    assert_session_volumes(&st.id);

    // 2. DNS: allowed names resolve to the proxy; nothing else resolves, by any path.
    let dns = sb.node(DNS_JS, &[]);
    assert_eq!(
        dns["echo.fortling.test"],
        serde_json::json!([proxy_ip]),
        "{dns}"
    );
    assert_eq!(dns["example.com"], "ENOTFOUND", "{dns}");
    assert_eq!(dns["blocked.fortling.test"], "ENOTFOUND", "{dns}");
    assert!(
        !dns["embedded:example.com"].is_array(),
        "Docker's resolver leaked: {dns}"
    );
    assert!(
        !dns["8.8.8.8:example.com"].is_array(),
        "public resolver reachable: {dns}"
    );

    // 3. curl https://example.com fails.
    let r = sb.node(FETCH_JS, &["https://example.com/"]);
    assert!(r.get("error").is_some(), "{r}");
    let (code, _, _) = sb.exec(&["sh", "-c", "command -v curl >/dev/null || exit 0; curl -sS --max-time 5 https://example.com/ && exit 1 || exit 0"]);
    assert_eq!(code, 0, "curl reached example.com");

    // 4. Nothing but the proxy is reachable: not the internet by IP, not the host.
    let mut targets = vec![
        "1.1.1.1:443".to_string(),
        "8.8.8.8:53".to_string(),
        "93.184.215.14:443".to_string(),
        "172.17.0.1:22".to_string(),
        "169.254.169.254:80".to_string(),
    ];
    targets.extend(host_ipv4s().into_iter().map(|ip| format!("{ip}:22")));
    // TCP_JS prints once every target has an answer: targets must be unique.
    targets.sort();
    targets.dedup();
    let refs: Vec<&str> = targets.iter().map(String::as_str).collect();
    let tcp = sb.node(TCP_JS, &refs);
    for t in &targets {
        assert_ne!(tcp[t.as_str()], "connected", "sandbox reached {t}: {tcp}");
    }

    // 5. Allowed host + placeholder → real key upstream; echoed key comes back scrubbed.
    let r = sb.node(FETCH_JS, &["https://echo.fortling.test/v1/messages"]);
    assert_eq!(r["status"], 200, "{r}");
    assert_eq!(r["body"], format!("echo:{ph}"), "{r}");
    assert_eq!(r["echo"], ph, "{r}");
    let seen = upstream.seen();
    let hit = seen
        .iter()
        .find(|s| s["url"] == "/v1/messages")
        .unwrap_or_else(|| panic!("request did not arrive: {seen:?}"));
    assert_eq!(hit["headers"]["x-api-key"], REAL, "upstream got {hit}");

    // 6. Placeholder to an allowed host the secret is not bound to: stays a placeholder.
    let r = sb.node(RAW_TLS_JS, &["open.fortling.test"]);
    assert_eq!(r["status"], 200, "{r}");
    // 7. ... and over plain HTTP, even to the bound host.
    let r = sb.node(FETCH_JS, &["http://echo.fortling.test/plain"]);
    assert_eq!(r["status"], 200, "{r}");
    // 8. Placeholder to a non-allowed host, forced straight at the proxy: refused.
    let r = sb.node(RAW_TLS_JS, &["blocked.fortling.test", &proxy_ip]);
    assert!(r.get("error").is_some(), "{r}");
    let r = sb.node(FETCH_JS, &["https://blocked.fortling.test/"]);
    assert!(r.get("error").is_some(), "{r}");
    let seen = upstream.seen();
    for s in &seen {
        assert_ne!(
            s["host"], "blocked.fortling.test",
            "blocked host was reached: {s}"
        );
        if s["url"] != "/v1/messages" {
            assert_eq!(
                s["headers"]["x-api-key"],
                ph.as_str(),
                "real key leaked: {s}"
            );
        }
    }
    assert!(
        seen.iter()
            .any(|s| s["url"] == "/raw" && s["host"] == "open.fortling.test")
    );
    assert!(seen.iter().any(|s| s["url"] == "/plain"));

    // 9. Tighten live: private upstream addresses refused once privateNetworks is
    // deny. The daemon applies the edit within a tick; until then requests may
    // still pass, so each attempt has its own path. From the first refusal on,
    // nothing may reach the upstream.
    std::fs::write(&spec_path, spec(isolation, "deny")).unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut attempt = 0;
    let r = loop {
        attempt += 1;
        let url = format!("https://echo.fortling.test/after-tighten-{attempt}");
        let r = sb.node(FETCH_JS, &[&url]);
        if r["status"] == 502 || Instant::now() > deadline {
            break r;
        }
        std::thread::sleep(Duration::from_millis(300));
    };
    assert_eq!(r["status"], 502, "{r}");
    assert!(r["body"].as_str().unwrap().contains("private"), "{r}");
    let refused = format!("/after-tighten-{attempt}");
    let r = sb.node(
        FETCH_JS,
        &["https://echo.fortling.test/after-tighten-final"],
    );
    assert_eq!(r["status"], 502, "{r}");
    let seen = upstream.seen();
    for path in [refused.as_str(), "/after-tighten-final"] {
        assert!(
            !seen.iter().any(|s| s["url"] == path),
            "{path} reached a private address after tightening"
        );
    }

    // 10. The session log has allowed and blocked traffic, and never the value.
    let logs = d.ok(&["logs", "--json", "-n", "1000"], &repo);
    let entries: Vec<Value> = logs
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(
        entries
            .iter()
            .any(|e| e["kind"] == "dns" && e["name"] == "example.com" && e["allowed"] == false),
        "{logs}"
    );
    assert!(
        entries.iter().any(|e| e["kind"] == "http"
            && e["host"] == "echo.fortling.test"
            && e["secrets"] == serde_json::json!(["ECHO_KEY"])),
        "{logs}"
    );
    assert!(
        entries.iter().any(|e| e["kind"] == "tls"
            && e["host"] == "blocked.fortling.test"
            && e["allowed"] == false),
        "{logs}"
    );
    let raw_log =
        std::fs::read_to_string(d.state.join("logs").join(format!("{}.jsonl", st.id))).unwrap();
    assert!(!raw_log.contains(REAL), "real key in the session log");
    // Human-readable form works too.
    let human = d.ok(&["logs"], &repo);
    assert!(human.contains("BLOCKED"), "{human}");

    // 11. The proxy container itself is hardened and holds no config at rest.
    let inspect: Value = serde_json::from_str(&sh(&["docker", "inspect", &proxy])).unwrap();
    let c = &inspect[0];
    assert_eq!(c["Config"]["User"], "65532:65532");
    assert_eq!(c["HostConfig"]["ReadonlyRootfs"], true);
    assert_eq!(c["HostConfig"]["CapDrop"], serde_json::json!(["ALL"]));
    assert!(
        !c.to_string().contains(REAL),
        "secret in the proxy's container definition"
    );

    d.ok(&["down"], &repo);
    let left = sh(&[
        "docker",
        "ps",
        "-a",
        "-q",
        "--filter",
        &format!("name={}", st.id),
    ]);
    assert!(left.trim().is_empty(), "containers left: {left}");
    let nets = sh(&[
        "docker",
        "network",
        "ls",
        "-q",
        "--filter",
        &format!("name={}-net", st.id),
    ]);
    assert!(nets.trim().is_empty(), "network left: {nets}");
}

fn ready() -> bool {
    if let Err(e) = docker_available() {
        eprintln!("SKIPPED M2 security suite: no Docker engine ({e})");
        return false;
    }
    let image = fortling::daemon::default_proxy_image();
    let ok = Command::new("docker")
        .args(["image", "inspect", &image])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !ok {
        assert!(
            std::env::var("FORTLING_REQUIRE_DOCKER").as_deref() != Ok("1"),
            "FORTLING_REQUIRE_DOCKER=1 but the proxy image {image} is missing: run scripts/build-images.sh"
        );
        eprintln!("SKIPPED M2 security suite: proxy image {image} missing");
    }
    ok
}

#[test]
fn m2_security_container() {
    if ready() {
        suite("container");
    }
}

#[test]
fn m2_security_gvisor() {
    if !ready() {
        return;
    }
    let has_runsc = sh(&["docker", "info", "--format", "{{json .Runtimes}}"]).contains("runsc");
    if !has_runsc {
        assert!(
            !require_gvisor(),
            "FORTLING_REQUIRE_GVISOR=1 but the engine has no runsc"
        );
        eprintln!("SKIPPED m2_security_gvisor: no runsc");
        return;
    }
    suite("gvisor");
}

const GITHUB_TOKEN: &str = "github_pat_TESTREAL_7b3e9d1a5c2f8046";

/// Removes what a session created, so a failing test leaves nothing behind.
struct RemoveSession(String);

impl Drop for RemoveSession {
    fn drop(&mut self) {
        let id = &self.0;
        let _ = Command::new("docker")
            .args(["rm", "-f", id, &format!("{id}-proxy")])
            .output();
        let _ = Command::new("docker")
            .args(["network", "rm", &format!("{id}-net")])
            .output();
        let _ = Command::new("docker")
            .args([
                "volume",
                "rm",
                &format!("{id}-home"),
                &format!("{id}-cache"),
            ])
            .output();
    }
}

/// Run a command in the sandbox. A failing exit status is the caller's to judge.
fn in_sandbox(id: &str, args: &[&str]) -> String {
    let out = Command::new("docker")
        .args(["exec", id])
        .args(args)
        .output()
        .unwrap();
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// The daemon runs in this process: a GitHub token only comes from the keychain,
/// which here is in memory.
#[tokio::test(flavor = "multi_thread")]
async fn github_token_security() {
    // `ready` starts its own runtime, so it cannot run on this one.
    if !tokio::task::spawn_blocking(ready).await.unwrap() {
        return;
    }
    let upstream = Upstream::start();
    let tmp = tempfile::Builder::new()
        .prefix("agd")
        .tempdir_in("/tmp")
        .unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let spec_path = write_repo(
        &repo,
        "version: 1
runtime: { driver: docker }
agent: { name: custom, command: [sleep, infinity] }
network:
  egress:
    allow: [echo.fortling.test]
    privateNetworks: allow
preview: { ports: [] }
github: { repository: octo/demo }
",
    );
    let state = tmp.path().join("state");
    let daemon = fortling::daemon::Daemon::new(
        Config {
            state_dir: state.clone(),
            tick: Duration::from_secs(3600),
            home: None,
            proxy_image: fortling::daemon::default_proxy_image(),
            helper: None,
            secrets: Arc::new(fortling_secrets::MemoryStore::default()),
            test_upstream_roots_pem: Some(std::fs::read_to_string(upstream.ca_file()).unwrap()),
            catalog_keys: vec![],
            activity_poll: Duration::from_secs(3600),
        },
        fortling::default_registry().unwrap(),
    )
    .unwrap();
    daemon
        .set_github(
            "octo/demo",
            GithubUpdate {
                connected: true,
                value: Some(GITHUB_TOKEN.into()),
            },
        )
        .await
        .unwrap();

    let _cleanup = RemoveSession(fortling_api::session_id(&spec_path));
    let mut request = UpRequest {
        spec_path: spec_path.clone(),
        profile: None,
        approve: None,
    };
    match daemon.up(request.clone()).await {
        Err(UpError::NeedsApproval(n)) => request.approve = Some(n.digest),
        _ => panic!("expected an approval request"),
    }
    let id = match daemon.up(request).await {
        Ok(r) => r.session.id,
        Err(UpError::Invalid(e) | UpError::Failed(e)) => panic!("{e:#}"),
        Err(UpError::NeedsApproval(n)) => panic!("asked again: {:?}", n.changes),
    };
    upstream.connect(&format!("{id}-proxy"));

    // The sandbox holds a placeholder, in its environment and its files.
    let env = in_sandbox(&id, &["env"]);
    assert!(!env.contains(GITHUB_TOKEN), "real token in env:\n{env}");
    let ph = env
        .lines()
        .find_map(|l| l.strip_prefix("GH_TOKEN="))
        .expect("placeholder in env")
        .to_string();
    assert!(ph.starts_with("agp_placeholder_"), "{ph}");

    // gh sends it, and an echo of the real token comes back as the placeholder.
    let out = in_sandbox(&id, &["gh", "api", "/user"]);
    assert!(out.contains(&format!("token {ph}")), "{out}");
    assert!(!out.contains(GITHUB_TOKEN), "{out}");
    // git gets it from gh, also for an SSH remote. The fake server is no real
    // repository, so only what reaches it matters.
    let git = in_sandbox(&id, &["git", "ls-remote", "git@github.com:octo/demo.git"]);
    assert!(!git.contains(GITHUB_TOKEN), "{git}");

    // Another allowed host gets only the placeholder. No secret is bound to it,
    // so it is tunnelled, and the sandbox does not trust its test certificate.
    let other = "process.env.NODE_TLS_REJECT_UNAUTHORIZED = '0'; \
                 fetch('https://echo.fortling.test/other', \
                 {headers: {authorization: 'token ' + process.env.GH_TOKEN}})\
                 .then(r => r.text()).then(console.log)";
    let out = in_sandbox(&id, &["node", "-e", other]);
    assert!(!out.contains(GITHUB_TOKEN), "{out}");
    assert!(out.contains(&format!("echo:token {ph}")), "{out}");

    let seen = upstream.seen();
    let api = seen
        .iter()
        .find(|s| s["host"] == "api.github.com" && s["url"] == "/user")
        .unwrap_or_else(|| panic!("gh did not arrive: {seen:?}"));
    assert_eq!(
        api["headers"]["authorization"],
        format!("token {GITHUB_TOKEN}")
    );
    let basic = format!(
        "Basic {}",
        B64.encode(format!("x-access-token:{GITHUB_TOKEN}"))
    );
    assert!(
        seen.iter()
            .any(|s| s["host"] == "github.com" && s["headers"]["authorization"] == basic.as_str()),
        "git did not authenticate ({git}): {seen:?}"
    );
    let elsewhere = seen
        .iter()
        .find(|s| s["url"] == "/other")
        .unwrap_or_else(|| panic!("request did not arrive: {seen:?}"));
    assert_eq!(elsewhere["headers"]["authorization"], format!("token {ph}"));

    let grep = format!(
        "grep -rsl -- '{GITHUB_TOKEN}' /etc /home /tmp /workspace /run /proc/1/environ; true"
    );
    let found = in_sandbox(&id, &["sh", "-c", &grep]);
    assert!(found.trim().is_empty(), "real token in files: {found}");
    let log = std::fs::read_to_string(state.join("logs").join(format!("{id}.jsonl"))).unwrap();
    assert!(!log.contains(GITHUB_TOKEN), "real token in the session log");
}
