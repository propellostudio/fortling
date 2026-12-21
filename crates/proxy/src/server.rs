//! The proxy's listeners and request handling.
//!
//! - DNS (UDP): allowed names resolve to the proxy; everything else is NXDOMAIN.
//! - HTTPS (:443, transparent): the SNI decides. Not allowed → closed. Allowed with
//!   no secret bound → tunnelled unchanged (never decrypted). Allowed with a
//!   secret bound → decrypted with a certificate from the sandbox CA, placeholders
//!   swapped, re-encrypted to the real host (verified against public roots).
//! - HTTP (:80, transparent): the Host header decides. Secrets are never sent
//!   over plain HTTP.
//!
//! Policy is re-read for every request, so a tightened config applies to
//! connections that are already open.

use std::collections::HashMap;
use std::convert::Infallible;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, RwLock};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::{Buf, Bytes};
use http_body_util::{BodyExt, Full, Limited, combinators::BoxBody};
use hyper::body::{Body, Frame, Incoming};
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::mpsc;

use crate::policy::{Decision, host_decision, normalize_host, secrets_for, upstream_ip_allowed};
use crate::protocol::{Config, Event, Listen};
use crate::sni::{Hello, read_client_hello};
use crate::subst::{self, Scrubber};
use crate::tls::{self, Minter};
use crate::{dns, protocol::Secret};

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;
type ProxyBody = BoxBody<Bytes, BoxError>;

/// Largest request body buffered for `inject.body` substitution.
pub const MAX_SUBST_BODY: usize = 16 << 20;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// How the proxy reaches upstream hosts.
#[derive(Clone, Default)]
pub struct Dialer {
    /// Tests only: fixed (host, port) → address routes, bypassing DNS and the
    /// address checks. Production proxies never set this.
    test_routes: Option<Arc<HashMap<(String, u16), SocketAddr>>>,
}

impl Dialer {
    pub fn with_test_routes(routes: HashMap<(String, u16), SocketAddr>) -> Self {
        Dialer {
            test_routes: Some(Arc::new(routes)),
        }
    }

    pub async fn connect(
        &self,
        host: &str,
        port: u16,
        private_ok: bool,
    ) -> Result<TcpStream, String> {
        let addrs: Vec<SocketAddr> = match &self.test_routes {
            Some(routes) => vec![
                *routes
                    .get(&(host.to_string(), port))
                    .ok_or_else(|| format!("no route to {host}:{port}"))?,
            ],
            None => {
                let resolved: Vec<SocketAddr> =
                    tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::lookup_host((host, port)))
                        .await
                        .map_err(|_| format!("resolving {host}: timed out"))?
                        .map_err(|e| format!("resolving {host}: {e}"))?
                        .collect();
                let mut ok = vec![];
                let mut first_err = None;
                for a in resolved {
                    match upstream_ip_allowed(a.ip(), private_ok) {
                        Ok(()) => ok.push(a),
                        Err(e) => {
                            first_err.get_or_insert(e);
                        }
                    }
                }
                if ok.is_empty() {
                    return Err(first_err.unwrap_or_else(|| format!("{host} has no addresses")));
                }
                ok
            }
        };
        let mut last = String::new();
        for a in addrs {
            match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(a)).await {
                Ok(Ok(s)) => {
                    let _ = s.set_nodelay(true);
                    return Ok(s);
                }
                Ok(Err(e)) => last = format!("connecting to {host} ({a}): {e}"),
                Err(_) => last = format!("connecting to {host} ({a}): timed out"),
            }
        }
        Err(last)
    }
}

/// A config in force, with what is derived from it.
struct Active {
    cfg: Config,
    server_tls: Option<Arc<rustls::ServerConfig>>,
    client_tls: Arc<rustls::ClientConfig>,
}

pub struct Proxy {
    active: RwLock<Option<Arc<Active>>>,
    events: mpsc::UnboundedSender<Event>,
    dialer: Dialer,
    bound: tokio::sync::Mutex<Option<(Listen, Bound)>>,
}

/// Addresses the listeners actually bound (ports may be 0 in tests).
#[derive(Debug, Clone, Copy)]
pub struct Bound {
    pub dns: SocketAddr,
    pub http: SocketAddr,
    pub https: SocketAddr,
}

impl Proxy {
    pub fn new(events: mpsc::UnboundedSender<Event>, dialer: Dialer) -> Arc<Self> {
        tls::install_crypto_provider();
        Arc::new(Proxy {
            active: RwLock::new(None),
            events,
            dialer,
            bound: tokio::sync::Mutex::new(None),
        })
    }

    fn current(&self) -> Option<Arc<Active>> {
        self.active.read().unwrap().clone()
    }

    fn emit(&self, e: Event) {
        let _ = self.events.send(e);
    }

    /// Put a config in force, binding the listeners the first time. Later configs
    /// must keep the same listen addresses.
    pub async fn apply(self: &Arc<Self>, cfg: Config) -> Result<Bound, String> {
        if !cfg.secrets.is_empty() && cfg.ca.is_none() {
            return Err("secrets are configured but no CA was given".into());
        }
        let server_tls = match &cfg.ca {
            Some(ca) => Some(tls::server_config(Arc::new(Minter::new(ca)?))),
            None => None,
        };
        let client_tls = tls::client_config(cfg.extra_upstream_roots_pem.as_deref())?;
        let mut bound = self.bound.lock().await;
        let b = match &*bound {
            Some((listen, b)) => {
                if *listen != cfg.listen {
                    return Err("listen addresses cannot change on a running proxy".into());
                }
                *b
            }
            None => {
                let b = self.bind(&cfg.listen).await?;
                *bound = Some((cfg.listen.clone(), b));
                b
            }
        };
        *self.active.write().unwrap() = Some(Arc::new(Active {
            cfg,
            server_tls,
            client_tls,
        }));
        Ok(b)
    }

    async fn bind(self: &Arc<Self>, l: &Listen) -> Result<Bound, String> {
        let err =
            |what: &str, port: u16, e: io::Error| format!("binding {what} on {}:{port}: {e}", l.ip);
        let udp = UdpSocket::bind((l.ip, l.dns_port))
            .await
            .map_err(|e| err("DNS", l.dns_port, e))?;
        let http = TcpListener::bind((l.ip, l.http_port))
            .await
            .map_err(|e| err("HTTP", l.http_port, e))?;
        let https = TcpListener::bind((l.ip, l.https_port))
            .await
            .map_err(|e| err("HTTPS", l.https_port, e))?;
        let b = Bound {
            dns: udp.local_addr().unwrap(),
            http: http.local_addr().unwrap(),
            https: https.local_addr().unwrap(),
        };
        let me = self.clone();
        tokio::spawn(async move { me.dns_loop(udp).await });
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                if let Ok((s, _)) = http.accept().await {
                    let me = me.clone();
                    tokio::spawn(async move { me.serve_http(s, None).await });
                }
            }
        });
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                if let Ok((s, _)) = https.accept().await {
                    let me = me.clone();
                    tokio::spawn(async move { me.handle_tls(s).await });
                }
            }
        });
        Ok(b)
    }

    async fn dns_loop(self: Arc<Self>, sock: UdpSocket) {
        let mut buf = vec![0u8; 1500];
        loop {
            let Ok((n, peer)) = sock.recv_from(&mut buf).await else {
                continue;
            };
            let Some(active) = self.current() else {
                continue;
            };
            let reply = match dns::parse_query(&buf[..n]) {
                Err(Some(r)) => r,
                Err(None) => continue,
                Ok(q) => {
                    let d = host_decision(&active.cfg, &q.name);
                    self.emit(Event::Dns {
                        name: q.name.clone(),
                        qtype: dns::qtype_name(q.qtype),
                        allowed: d.allowed,
                        rule: d.rule,
                    });
                    if d.allowed {
                        dns::answer(&q, active.cfg.listen.ip, 30)
                    } else {
                        dns::nxdomain(&q)
                    }
                }
            };
            let _ = sock.send_to(&reply, peer).await;
        }
    }

    fn tls_event(&self, host: Option<String>, d: &Decision, mode: Option<&str>) {
        self.emit(Event::Tls {
            host,
            allowed: d.allowed,
            rule: d.rule.clone(),
            mode: mode.map(str::to_string),
            bytes_up: None,
            bytes_down: None,
        });
    }

    async fn handle_tls(self: Arc<Self>, mut tcp: TcpStream) {
        let Some(active) = self.current() else {
            return;
        };
        let (hello, raw) =
            match tokio::time::timeout(HANDSHAKE_TIMEOUT, read_client_hello(&mut tcp)).await {
                Ok(Ok(x)) => x,
                _ => return,
            };
        let host = match hello {
            Hello::NotTls => {
                let d = Decision {
                    allowed: false,
                    rule: "not a TLS ClientHello".into(),
                };
                return self.tls_event(None, &d, None);
            }
            Hello::Sni(None) => {
                let d = Decision {
                    allowed: false,
                    rule: "TLS without a server name (SNI)".into(),
                };
                return self.tls_event(None, &d, None);
            }
            Hello::Sni(Some(h)) => h,
        };
        let d = host_decision(&active.cfg, &host);
        let Some(host) = normalize_host(&host).filter(|_| d.allowed) else {
            return self.tls_event(Some(host), &d, None);
        };
        if secrets_for(&active.cfg, &host).is_empty() {
            self.tunnel(tcp, raw, host, d, &active).await;
        } else {
            let Some(server_tls) = active.server_tls.clone() else {
                return;
            };
            let acceptor = tokio_rustls::TlsAcceptor::from(server_tls);
            let stream = Prefixed {
                prefix: Bytes::from(raw),
                inner: tcp,
            };
            match tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await {
                Ok(Ok(tls)) => {
                    self.tls_event(Some(host.clone()), &d, Some("inspect"));
                    self.serve_http(tls, Some(host)).await;
                }
                _ => self.emit(Event::Warning {
                    message: format!(
                        "TLS handshake with the sandbox failed for {host} (does the client trust the sandbox CA?)"
                    ),
                }),
            }
        }
    }

    async fn tunnel(
        &self,
        mut tcp: TcpStream,
        raw: Vec<u8>,
        host: String,
        d: Decision,
        active: &Active,
    ) {
        let mut up = match self
            .dialer
            .connect(&host, 443, active.cfg.egress.private_networks)
            .await
        {
            Ok(s) => s,
            Err(e) => {
                let blocked = Decision {
                    allowed: false,
                    rule: e,
                };
                return self.tls_event(Some(host), &blocked, Some("tunnel"));
            }
        };
        if up.write_all(&raw).await.is_err() {
            return;
        }
        let (a, b) = tokio::io::copy_bidirectional(&mut tcp, &mut up)
            .await
            .unwrap_or((0, 0));
        self.emit(Event::Tls {
            host: Some(host),
            allowed: true,
            rule: d.rule,
            mode: Some("tunnel".into()),
            bytes_up: Some(raw.len() as u64 + a),
            bytes_down: Some(b),
        });
    }

    async fn serve_http<S>(self: Arc<Self>, io: S, sni: Option<String>)
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let me = self.clone();
        let svc = hyper::service::service_fn(move |req| {
            let me = me.clone();
            let sni = sni.clone();
            async move { Ok::<_, Infallible>(me.handle(req, sni).await) }
        });
        let _ = hyper::server::conn::http1::Builder::new()
            .serve_connection(TokioIo::new(io), svc)
            .await;
    }

    async fn handle(&self, req: Request<Incoming>, sni: Option<String>) -> Response<ProxyBody> {
        let method = req.method().to_string();
        let path = req.uri().path().to_string();
        let host_header = req
            .headers()
            .get(header::HOST)
            .and_then(|h| h.to_str().ok())
            .or_else(|| req.uri().host())
            .map(strip_port)
            .and_then(normalize_host);
        let Some(active) = self.current() else {
            return text(
                StatusCode::SERVICE_UNAVAILABLE,
                "egress proxy not configured\n",
            );
        };
        let tls = sni.is_some();
        let ev =
            |host: &str, allowed: bool, rule: String, status: Option<u16>, secrets: Vec<String>| {
                self.emit(Event::Http {
                    host: host.to_string(),
                    method: method.clone(),
                    path: path.clone(),
                    allowed,
                    rule,
                    status,
                    secrets,
                })
            };
        let host = match (&sni, host_header) {
            (Some(s), Some(h)) if *s == h => h,
            (Some(s), _) => {
                ev(
                    s,
                    false,
                    "Host header does not match the TLS server name".into(),
                    Some(421),
                    vec![],
                );
                return text(
                    StatusCode::MISDIRECTED_REQUEST,
                    "Host does not match the TLS server name\n",
                );
            }
            (None, Some(h)) => h,
            (None, None) => {
                ev(
                    "",
                    false,
                    "missing or invalid Host header".into(),
                    Some(400),
                    vec![],
                );
                return text(StatusCode::BAD_REQUEST, "missing or invalid Host header\n");
            }
        };
        let d = host_decision(&active.cfg, &host);
        if !d.allowed {
            ev(&host, false, d.rule.clone(), Some(403), vec![]);
            return text(
                StatusCode::FORBIDDEN,
                &format!("fortling: egress to {host} is blocked ({})\n", d.rule),
            );
        }
        if req.headers().contains_key(header::UPGRADE) {
            ev(
                &host,
                false,
                "protocol upgrades are not supported yet".into(),
                Some(501),
                vec![],
            );
            return text(
                StatusCode::NOT_IMPLEMENTED,
                "fortling: protocol upgrades through the egress proxy are not supported yet\n",
            );
        }
        // Secrets only ever travel over TLS to a verified host.
        let secrets: Vec<&Secret> = if tls {
            secrets_for(&active.cfg, &host)
        } else {
            vec![]
        };

        let (mut parts, body) = req.into_parts();
        let pq = parts
            .uri
            .path_and_query()
            .map(|p| p.as_str().to_string())
            .unwrap_or_else(|| "/".into());
        let (pq, mut used) = subst::request_query(&pq, &secrets);
        match pq.parse() {
            Ok(u) => parts.uri = u,
            Err(_) => return text(StatusCode::BAD_REQUEST, "invalid request target\n"),
        }
        strip_hop_by_hop(&mut parts.headers);
        match subst::request_headers(&mut parts.headers, &secrets) {
            Ok(u) => merge(&mut used, u),
            Err(e) => {
                ev(&host, false, e.clone(), Some(500), vec![]);
                return text(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &format!("fortling: {e}\n"),
                );
            }
        }
        if tls && !secrets.is_empty() {
            // Responses must be readable to scrub real values out of them.
            parts.headers.insert(
                header::ACCEPT_ENCODING,
                HeaderValue::from_static("identity"),
            );
        }
        let body: ProxyBody = if secrets.iter().any(|s| s.inject.body) {
            let collected = match Limited::new(body, MAX_SUBST_BODY).collect().await {
                Ok(c) => c.to_bytes(),
                Err(_) => {
                    ev(
                        &host,
                        false,
                        "request body too large for secret substitution".into(),
                        Some(413),
                        vec![],
                    );
                    return text(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "fortling: request body too large for secret substitution\n",
                    );
                }
            };
            let (new, u) = subst::request_body(&collected, &secrets);
            merge(&mut used, u);
            let b = new.map(Bytes::from).unwrap_or(collected);
            parts.headers.remove(header::TRANSFER_ENCODING);
            parts
                .headers
                .insert(header::CONTENT_LENGTH, HeaderValue::from(b.len()));
            Full::new(b).map_err(|e| match e {}).boxed()
        } else {
            body.map_err(|e| Box::new(e) as BoxError).boxed()
        };
        let req = Request::from_parts(parts, body);

        let resp = match self.forward(req, &host, tls, &active).await {
            Ok(r) => r,
            Err(e) => {
                ev(&host, false, e.clone(), Some(502), used);
                return text(StatusCode::BAD_GATEWAY, &format!("fortling: {e}\n"));
            }
        };
        let status = resp.status().as_u16();
        ev(&host, true, d.rule, Some(status), used);
        let (mut rparts, rbody) = resp.into_parts();
        let pairs = subst::scrub_pairs(&secrets);
        if pairs.is_empty() {
            return Response::from_parts(
                rparts,
                rbody.map_err(|e| Box::new(e) as BoxError).boxed(),
            );
        }
        subst::scrub_headers(&mut rparts.headers, &pairs);
        let encoded = rparts
            .headers
            .get(header::CONTENT_ENCODING)
            .is_some_and(|v| !v.as_bytes().eq_ignore_ascii_case(b"identity"));
        if encoded {
            self.emit(Event::Warning {
                message: format!(
                    "{host} sent an encoded response; it was not scrubbed for secret values"
                ),
            });
            return Response::from_parts(
                rparts,
                rbody.map_err(|e| Box::new(e) as BoxError).boxed(),
            );
        }
        rparts.headers.remove(header::CONTENT_LENGTH);
        let body = ScrubBody {
            inner: rbody,
            scrubber: Scrubber::new(pairs),
            pending: None,
            done: false,
        };
        Response::from_parts(rparts, body.boxed())
    }

    async fn forward(
        &self,
        req: Request<ProxyBody>,
        host: &str,
        tls: bool,
        active: &Active,
    ) -> Result<Response<Incoming>, String> {
        let port = if tls { 443 } else { 80 };
        let tcp = self
            .dialer
            .connect(host, port, active.cfg.egress.private_networks)
            .await?;
        if tls {
            let name = rustls_pki_types::ServerName::try_from(host.to_string())
                .map_err(|e| e.to_string())?;
            let conn = tokio_rustls::TlsConnector::from(active.client_tls.clone());
            let stream = tokio::time::timeout(HANDSHAKE_TIMEOUT, conn.connect(name, tcp))
                .await
                .map_err(|_| format!("TLS to {host}: timed out"))?
                .map_err(|e| format!("TLS to {host}: {e}"))?;
            send(stream, req).await
        } else {
            send(tcp, req).await
        }
    }
}

async fn send<S>(io: S, req: Request<ProxyBody>) -> Result<Response<Incoming>, String>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut tx, conn) = hyper::client::conn::http1::handshake(TokioIo::new(io))
        .await
        .map_err(|e| e.to_string())?;
    tokio::spawn(conn);
    tx.send_request(req).await.map_err(|e| e.to_string())
}

fn merge(a: &mut Vec<String>, b: Vec<String>) {
    for x in b {
        if !a.contains(&x) {
            a.push(x);
        }
    }
}

fn strip_port(h: &str) -> &str {
    if h.starts_with('[') {
        return h;
    }
    h.rsplit_once(':').map(|(a, _)| a).unwrap_or(h)
}

fn strip_hop_by_hop(h: &mut HeaderMap) {
    let listed: Vec<String> = h
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(',').map(|s| s.trim().to_ascii_lowercase()))
        .collect();
    for name in listed {
        if name != "host" {
            h.remove(name.as_str());
        }
    }
    for name in [
        "connection",
        "keep-alive",
        "proxy-connection",
        "proxy-authenticate",
        "te",
        "trailer",
        "upgrade",
    ] {
        h.remove(name);
    }
}

fn text(status: StatusCode, msg: &str) -> Response<ProxyBody> {
    let mut r = Response::new(
        Full::new(Bytes::from(msg.to_string()))
            .map_err(|e| match e {})
            .boxed(),
    );
    *r.status_mut() = status;
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    r
}

/// A response body with real secret values replaced by their placeholders.
struct ScrubBody {
    inner: Incoming,
    scrubber: Scrubber,
    pending: Option<Frame<Bytes>>,
    done: bool,
}

impl Body for ScrubBody {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        if let Some(f) = self.pending.take() {
            return Poll::Ready(Some(Ok(f)));
        }
        if self.done {
            return Poll::Ready(None);
        }
        loop {
            match Pin::new(&mut self.inner).poll_frame(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Some(Err(e))) => return Poll::Ready(Some(Err(Box::new(e)))),
                Poll::Ready(Some(Ok(frame))) => match frame.into_data() {
                    Ok(data) => {
                        let out = self.scrubber.push(data.chunk());
                        if !out.is_empty() {
                            return Poll::Ready(Some(Ok(Frame::data(out))));
                        }
                    }
                    Err(trailers) => {
                        let tail = self.scrubber.finish();
                        self.done = true;
                        if tail.is_empty() {
                            return Poll::Ready(Some(Ok(trailers)));
                        }
                        self.pending = Some(trailers);
                        return Poll::Ready(Some(Ok(Frame::data(tail))));
                    }
                },
                Poll::Ready(None) => {
                    self.done = true;
                    let tail = self.scrubber.finish();
                    return if tail.is_empty() {
                        Poll::Ready(None)
                    } else {
                        Poll::Ready(Some(Ok(Frame::data(tail))))
                    };
                }
            }
        }
    }
}

/// A stream that first yields bytes already read (the ClientHello).
struct Prefixed<S> {
    prefix: Bytes,
    inner: S,
}

impl<S: AsyncRead + Unpin> AsyncRead for Prefixed<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if !self.prefix.is_empty() {
            let n = buf.remaining().min(self.prefix.len());
            let chunk = self.prefix.split_to(n);
            buf.put_slice(&chunk);
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Prefixed<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}
