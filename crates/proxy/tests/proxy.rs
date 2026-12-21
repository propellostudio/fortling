//! End-to-end proxy behaviour, in-process: real TLS on both sides, upstream
//! servers on loopback that record exactly what reached them.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use fortling_proxy::protocol::{Ca, Config, Egress, Event, Inject, Listen, Secret};
use fortling_proxy::{Dialer, Proxy, dns, tls};
use http_body_util::{BodyExt, Full};
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::mpsc;

const REAL: &str = "sk-ant-REAL-VALUE-0123456789";
const PH: &str = "agp_placeholder_7f3a9c2e5b1d4f6a8c0e2b4d6f8a1c3e";

#[derive(Debug, Clone)]
struct Seen {
    host: String,
    uri: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

type Log = Arc<Mutex<Vec<Seen>>>;

/// An upstream "internet": a test CA and a TLS + plain HTTP server for several
/// names. Every request is recorded; the response echoes the x-api-key header.
struct Upstream {
    ca_pem: String,
    tls_addr: SocketAddr,
    http_addr: SocketAddr,
    log: Log,
}

async fn upstream() -> Upstream {
    tls::install_crypto_provider();
    let ca = tls::generate_ca("upstream test CA").unwrap();
    let minter = Arc::new(tls::Minter::new(&ca).unwrap());
    let cfg = tls::server_config(minter);
    let log: Log = Arc::default();
    let tls_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (tls_addr, http_addr) = (tls_l.local_addr().unwrap(), http_l.local_addr().unwrap());
    let acceptor = tokio_rustls::TlsAcceptor::from(cfg);
    let l = log.clone();
    tokio::spawn(async move {
        loop {
            let (s, _) = tls_l.accept().await.unwrap();
            let (acceptor, l) = (acceptor.clone(), l.clone());
            tokio::spawn(async move {
                if let Ok(t) = acceptor.accept(s).await {
                    serve(t, l).await;
                }
            });
        }
    });
    let l = log.clone();
    tokio::spawn(async move {
        loop {
            let (s, _) = http_l.accept().await.unwrap();
            tokio::spawn(serve(s, l.clone()));
        }
    });
    Upstream {
        ca_pem: ca.cert_pem,
        tls_addr,
        http_addr,
        log,
    }
}

async fn serve<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static>(
    s: S,
    log: Log,
) {
    let svc = hyper::service::service_fn(move |req: Request<hyper::body::Incoming>| {
        let log = log.clone();
        async move {
            let (parts, body) = req.into_parts();
            let body = body.collect().await.unwrap().to_bytes().to_vec();
            let headers: Vec<(String, String)> = parts
                .headers
                .iter()
                .map(|(k, v)| (k.to_string(), String::from_utf8_lossy(v.as_bytes()).into()))
                .collect();
            let key = parts
                .headers
                .get("x-api-key")
                .map(|v| v.to_str().unwrap().to_string())
                .unwrap_or_default();
            log.lock().unwrap().push(Seen {
                host: parts
                    .headers
                    .get("host")
                    .map(|h| h.to_str().unwrap().to_string())
                    .unwrap_or_default(),
                uri: parts.uri.to_string(),
                headers,
                body,
            });
            let mut r = Response::new(Full::new(Bytes::from(format!("echo:{key}"))));
            r.headers_mut().insert(
                "x-echo",
                key.parse().unwrap_or_else(|_| "?".parse().unwrap()),
            );
            Ok::<_, std::convert::Infallible>(r)
        }
    });
    let _ = hyper::server::conn::http1::Builder::new()
        .serve_connection(TokioIo::new(s), svc)
        .await;
}

struct Harness {
    proxy: Arc<Proxy>,
    bound: fortling_proxy::Bound,
    events: mpsc::UnboundedReceiver<Event>,
    up: Upstream,
    sandbox_ca: Ca,
}

fn config(up: &Upstream, ca: &Ca, allow: &[&str], inject: Inject) -> Config {
    Config {
        generation: 1,
        listen: Listen {
            ip: "127.0.0.1".parse().unwrap(),
            dns_port: 0,
            http_port: 0,
            https_port: 0,
        },
        egress: Egress {
            default_allow: false,
            allow: allow.iter().map(|s| s.to_string()).collect(),
            private_networks: false,
        },
        secrets: vec![Secret {
            name: "ANTHROPIC_API_KEY".into(),
            placeholder: PH.into(),
            value: REAL.into(),
            hosts: vec!["api.test".into()],
            inject,
        }],
        ca: Some(ca.clone()),
        extra_upstream_roots_pem: Some(up.ca_pem.clone()),
    }
}

const HEADERS_ONLY: Inject = Inject {
    headers: true,
    query: false,
    body: false,
};

async fn harness(allow: &[&str], inject: Inject) -> Harness {
    let up = upstream().await;
    let mut routes = HashMap::new();
    for h in ["api.test", "open.test", "blocked.test"] {
        routes.insert((h.to_string(), 443), up.tls_addr);
        routes.insert((h.to_string(), 80), up.http_addr);
    }
    let (tx, events) = mpsc::unbounded_channel();
    let proxy = Proxy::new(tx, Dialer::with_test_routes(routes));
    let sandbox_ca = tls::generate_ca("sandbox CA").unwrap();
    let bound = proxy
        .apply(config(&up, &sandbox_ca, allow, inject))
        .await
        .unwrap();
    Harness {
        proxy,
        bound,
        events,
        up,
        sandbox_ca,
    }
}

impl Harness {
    /// What the sandbox trusts: the system roots (here: the upstream test CA,
    /// standing in for public roots) plus the sandbox CA.
    fn sandbox_client(&self) -> Arc<rustls::ClientConfig> {
        let pem = format!("{}{}", self.up.ca_pem, self.sandbox_ca.cert_pem);
        let mut roots = rustls::RootCertStore::empty();
        for c in tls::pem_certs(&pem).unwrap() {
            roots.add(c).unwrap();
        }
        Arc::new(
            rustls::ClientConfig::builder_with_provider(tls::provider())
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_root_certificates(roots)
                .with_no_client_auth(),
        )
    }

    /// Only the given CA.
    fn client_trusting(&self, pem: &str) -> Arc<rustls::ClientConfig> {
        let mut roots = rustls::RootCertStore::empty();
        for c in tls::pem_certs(pem).unwrap() {
            roots.add(c).unwrap();
        }
        Arc::new(
            rustls::ClientConfig::builder_with_provider(tls::provider())
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_root_certificates(roots)
                .with_no_client_auth(),
        )
    }

    async fn https(
        &self,
        client: Arc<rustls::ClientConfig>,
        sni: &str,
        req: Request<Full<Bytes>>,
    ) -> Result<(u16, Vec<(String, String)>, String), String> {
        let tcp = TcpStream::connect(self.bound.https).await.unwrap();
        let name = rustls_pki_types::ServerName::try_from(sni.to_string()).unwrap();
        let tls = tokio_rustls::TlsConnector::from(client)
            .connect(name, tcp)
            .await
            .map_err(|e| format!("tls: {e}"))?;
        send(tls, req).await
    }

    async fn http(
        &self,
        req: Request<Full<Bytes>>,
    ) -> Result<(u16, Vec<(String, String)>, String), String> {
        let tcp = TcpStream::connect(self.bound.http).await.unwrap();
        send(tcp, req).await
    }

    fn seen(&self) -> Vec<Seen> {
        self.up.log.lock().unwrap().clone()
    }

    async fn dns(&self, name: &str) -> (u8, Vec<std::net::Ipv4Addr>) {
        let s = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        s.send_to(&dns_query(name), self.bound.dns).await.unwrap();
        let mut buf = [0u8; 512];
        let n = tokio::time::timeout(Duration::from_secs(2), s.recv(&mut buf))
            .await
            .unwrap()
            .unwrap();
        parse_reply(&buf[..n])
    }

    async fn drain(&mut self) -> Vec<Event> {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let mut v = vec![];
        while let Ok(e) = self.events.try_recv() {
            v.push(e);
        }
        v
    }
}

async fn send<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static>(
    s: S,
    req: Request<Full<Bytes>>,
) -> Result<(u16, Vec<(String, String)>, String), String> {
    let (mut tx, conn) = hyper::client::conn::http1::handshake(TokioIo::new(s))
        .await
        .map_err(|e| e.to_string())?;
    tokio::spawn(conn);
    let r = tx.send_request(req).await.map_err(|e| e.to_string())?;
    let status = r.status().as_u16();
    let headers = r
        .headers()
        .iter()
        .map(|(k, v)| (k.to_string(), String::from_utf8_lossy(v.as_bytes()).into()))
        .collect();
    let body = r
        .into_body()
        .collect()
        .await
        .map_err(|e| e.to_string())?
        .to_bytes();
    Ok((status, headers, String::from_utf8_lossy(&body).into()))
}

fn get(host: &str, path: &str) -> hyper::http::request::Builder {
    Request::builder().uri(path).header("host", host)
}

fn empty() -> Full<Bytes> {
    Full::new(Bytes::new())
}

fn dns_query(name: &str) -> Vec<u8> {
    let mut q = vec![0x12, 0x34, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0];
    for l in name.split('.') {
        q.push(l.len() as u8);
        q.extend_from_slice(l.as_bytes());
    }
    q.extend_from_slice(&[0, 0, 1, 0, 1]);
    q
}

fn parse_reply(r: &[u8]) -> (u8, Vec<std::net::Ipv4Addr>) {
    let rcode = r[3] & 0xf;
    let an = u16::from_be_bytes([r[6], r[7]]);
    let mut i = 12;
    while r[i] != 0 {
        i += r[i] as usize + 1;
    }
    i += 5;
    let mut ips = vec![];
    for _ in 0..an {
        i += 10;
        ips.push(std::net::Ipv4Addr::new(
            r[i + 2],
            r[i + 3],
            r[i + 4],
            r[i + 5],
        ));
        i += 6;
    }
    (rcode, ips)
}

fn contains_real(seen: &[Seen]) -> bool {
    seen.iter().any(|s| {
        s.uri.contains(REAL)
            || s.headers.iter().any(|(_, v)| v.contains(REAL))
            || String::from_utf8_lossy(&s.body).contains(REAL)
    })
}

#[tokio::test]
async fn placeholder_becomes_real_key_only_for_its_host_and_never_comes_back() {
    let mut h = harness(&["api.test", "open.test"], HEADERS_ONLY).await;
    let (status, headers, body) = h
        .https(
            h.sandbox_client(),
            "api.test",
            get("api.test", "/v1/messages")
                .header("x-api-key", PH)
                .body(empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(status, 200);
    let seen = h.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].host, "api.test");
    let key = seen[0]
        .headers
        .iter()
        .find(|(k, _)| k == "x-api-key")
        .unwrap();
    assert_eq!(key.1, REAL, "upstream received the real key");
    // The upstream echoed the key back; the sandbox must only see the placeholder.
    assert_eq!(body, format!("echo:{PH}"));
    assert!(
        headers.iter().any(|(k, v)| k == "x-echo" && v == PH),
        "{headers:?}"
    );
    assert!(!format!("{headers:?}{body}").contains(REAL));
    let ev = h.drain().await;
    assert!(
        ev.iter().any(
            |e| matches!(e, Event::Http { host, secrets, status: Some(200), .. }
            if host == "api.test" && secrets == &["ANTHROPIC_API_KEY".to_string()])
        ),
        "{ev:?}"
    );
    assert!(
        !format!("{ev:?}").contains(REAL),
        "events never carry values"
    );
}

#[tokio::test]
async fn placeholder_to_an_allowed_but_unbound_host_is_not_swapped_and_not_decrypted() {
    let h = harness(&["api.test", "open.test"], HEADERS_ONLY).await;
    // Trusting only the *upstream* CA proves the proxy tunnelled instead of
    // decrypting: a certificate from the sandbox CA would fail here.
    let client = h.client_trusting(&h.up.ca_pem);
    let (status, _, body) = h
        .https(
            client,
            "open.test",
            get("open.test", "/")
                .header("x-api-key", PH)
                .body(empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(status, 200);
    assert_eq!(body, format!("echo:{PH}"));
    assert!(!contains_real(&h.seen()));
}

#[tokio::test]
async fn non_allowed_host_is_refused_before_any_byte_reaches_it() {
    let mut h = harness(&["api.test"], HEADERS_ONLY).await;
    let r = h
        .https(
            h.sandbox_client(),
            "blocked.test",
            get("blocked.test", "/")
                .header("x-api-key", PH)
                .body(empty())
                .unwrap(),
        )
        .await;
    assert!(r.is_err(), "{r:?}");
    assert!(h.seen().is_empty());
    let ev = h.drain().await;
    assert!(
        ev.iter().any(
            |e| matches!(e, Event::Tls { host: Some(host), allowed: false, rule, .. }
            if host == "blocked.test" && rule.contains("default: deny"))
        ),
        "{ev:?}"
    );
}

#[tokio::test]
async fn host_header_must_match_sni() {
    let h = harness(&["api.test", "blocked.test"], HEADERS_ONLY).await;
    let (status, _, _) = h
        .https(
            h.sandbox_client(),
            "api.test",
            get("blocked.test", "/")
                .header("x-api-key", PH)
                .body(empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(status, 421);
    assert!(h.seen().is_empty());
}

#[tokio::test]
async fn secrets_never_travel_over_plain_http() {
    let h = harness(&["api.test"], HEADERS_ONLY).await;
    let (status, _, body) = h
        .http(
            get("api.test", "/")
                .header("x-api-key", PH)
                .body(empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(status, 200);
    assert_eq!(body, format!("echo:{PH}"));
    assert!(!contains_real(&h.seen()));
    let (status, _, _) = h
        .http(get("blocked.test", "/").body(empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(status, 403);
    assert_eq!(h.seen().len(), 1);
}

#[tokio::test]
async fn query_and_body_substitution_are_opt_in() {
    let off = harness(&["api.test"], HEADERS_ONLY).await;
    let req = || {
        Request::builder()
            .method("POST")
            .uri(format!("/q?key={PH}"))
            .header("host", "api.test")
            .body(Full::new(Bytes::from(format!("{{\"key\":\"{PH}\"}}"))))
            .unwrap()
    };
    off.https(off.sandbox_client(), "api.test", req())
        .await
        .unwrap();
    assert!(!contains_real(&off.seen()));

    let on = harness(
        &["api.test"],
        Inject {
            headers: true,
            query: true,
            body: true,
        },
    )
    .await;
    on.https(on.sandbox_client(), "api.test", req())
        .await
        .unwrap();
    let s = &on.seen()[0];
    assert_eq!(s.uri, format!("/q?key={REAL}"));
    assert_eq!(
        String::from_utf8_lossy(&s.body),
        format!("{{\"key\":\"{REAL}\"}}")
    );
    let cl = s
        .headers
        .iter()
        .find(|(k, _)| k == "content-length")
        .unwrap();
    assert_eq!(cl.1, s.body.len().to_string());
}

#[tokio::test]
async fn dns_answers_only_allowed_names() {
    let mut h = harness(&["api.test", "*.npmjs.org"], HEADERS_ONLY).await;
    assert_eq!(
        h.dns("api.test").await,
        (0, vec!["127.0.0.1".parse().unwrap()])
    );
    assert_eq!(h.dns("registry.npmjs.org").await.0, 0);
    assert_eq!(h.dns("example.com").await, (3, vec![]));
    assert_eq!(h.dns("exfil-c2VjcmV0.attacker.example").await, (3, vec![]));
    let ev = h.drain().await;
    assert!(
        ev.iter()
            .any(|e| matches!(e, Event::Dns { name, allowed: false, .. } if name == "example.com"))
    );
}

#[tokio::test]
async fn tightening_applies_to_the_next_request() {
    let h = harness(&["api.test"], HEADERS_ONLY).await;
    let ok = h
        .https(
            h.sandbox_client(),
            "api.test",
            get("api.test", "/").body(empty()).unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok.0, 200);
    let mut tighter = config(&h.up, &h.sandbox_ca, &[], HEADERS_ONLY);
    tighter.generation = 2;
    h.proxy.apply(tighter).await.unwrap();
    let r = h
        .https(
            h.sandbox_client(),
            "api.test",
            get("api.test", "/").body(empty()).unwrap(),
        )
        .await;
    assert!(r.is_err(), "{r:?}");
    assert_eq!(h.dns("api.test").await.0, 3);
    assert_eq!(h.seen().len(), 1);
}

#[tokio::test]
async fn tls_without_sni_or_garbage_is_dropped() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let h = harness(&["api.test"], HEADERS_ONLY).await;
    let mut s = TcpStream::connect(h.bound.https).await.unwrap();
    s.write_all(b"GET / HTTP/1.1\r\nHost: api.test\r\n\r\n")
        .await
        .unwrap();
    let mut buf = vec![];
    let n = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut buf)).await;
    assert!(matches!(n, Ok(Ok(0)) | Ok(Err(_))), "{n:?}");
    assert!(h.seen().is_empty());
}

#[tokio::test]
async fn production_dialer_refuses_loopback_and_metadata() {
    let d = Dialer::default();
    let e = d.connect("localhost", 443, true).await.unwrap_err();
    assert!(e.contains("loopback"), "{e}");
    let e = d.connect("169.254.169.254", 80, true).await.unwrap_err();
    assert!(e.contains("link-local"), "{e}");
    let _ = dns::TYPE_A;
}
