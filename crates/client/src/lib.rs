//! Client side of the daemon API: HTTP/JSON and WebSocket over the Unix socket.
//! Shared by the `fortling` CLI and the desktop app.

pub mod attach;
mod launch;
pub mod paths;
pub mod spec_file;

pub use launch::log_path;

pub use hyper::{Method, StatusCode};

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use bytes::Bytes;
use fortling_api::{ErrorBody, Version};
use http_body_util::{BodyExt, Full};
use hyper::Request;
use hyper_util::rt::TokioIo;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::net::UnixStream;

pub struct Client {
    socket: PathBuf,
    /// The `fortling` binary to start the daemon with when none is running.
    start_with: Option<PathBuf>,
}

pub enum Reply<T> {
    Ok(T),
    /// Non-2xx, with the raw body (callers may decode a typed error).
    Status(StatusCode, Bytes),
}

impl Client {
    pub fn new(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: socket.into(),
            start_with: None,
        }
    }

    /// Start the daemon with this `fortling` binary when none is running (D71).
    pub fn start_with(mut self, fortling: impl Into<PathBuf>) -> Self {
        self.start_with = Some(fortling.into());
        self
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    async fn connect(&self) -> Result<UnixStream> {
        match (UnixStream::connect(&self.socket).await, &self.start_with) {
            (Err(e), Some(exe)) if launch::not_running(&e) => {
                return launch::launch(&self.socket, exe).await;
            }
            (r, _) => r,
        }
        .with_context(|| {
            format!(
                "cannot reach the fortling daemon at {} (start it with `fortling daemon`)",
                self.socket.display()
            )
        })
    }

    pub async fn version(&self) -> Result<Version> {
        self.expect::<(), _>(Method::GET, "/v1/version", None).await
    }

    /// Stop the running daemon and wait until it is gone; `false` if none was
    /// running. Sandboxes keep running, but agents' terminals end (D36).
    pub async fn shutdown(&self) -> Result<bool> {
        // Never start a daemon only to stop it.
        let c = Client::new(&self.socket);
        // Keep this process's other calls from starting one meanwhile.
        let _starting = launch::STARTING.lock().await;
        match UnixStream::connect(&c.socket).await {
            Err(e) if launch::not_running(&e) => return Ok(false),
            _ => {}
        }
        let old = c.version().await?.pid;
        c.expect::<(), ()>(Method::POST, "/v1/shutdown", None)
            .await?;
        let deadline = Instant::now() + Duration::from_secs(10);
        // Gone, or already replaced by one another client started.
        while c.version().await.is_ok_and(|v| v.pid == old) {
            if Instant::now() > deadline {
                bail!("the fortling daemon (pid {old}) did not stop");
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Ok(true)
    }

    pub async fn call<B: Serialize, T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&B>,
    ) -> Result<Reply<T>> {
        let body = match body {
            Some(b) => Bytes::from(serde_json::to_vec(b)?),
            None => Bytes::new(),
        };
        self.send(method, path, "application/json", body).await
    }

    async fn send<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        content_type: &str,
        body: Bytes,
    ) -> Result<Reply<T>> {
        let stream = self.connect().await?;
        let (mut sender, conn) =
            hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
        tokio::spawn(async move {
            let _ = conn.await;
        });
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header("host", "fortling")
            .header("content-type", content_type)
            .body(Full::new(body))?;
        let res = sender.send_request(req).await?;
        let status = res.status();
        let bytes = res.into_body().collect().await?.to_bytes();
        if status.is_success() {
            let v = if bytes.is_empty() {
                serde_json::from_slice(b"null")?
            } else {
                serde_json::from_slice(&bytes)?
            };
            Ok(Reply::Ok(v))
        } else {
            Ok(Reply::Status(status, bytes))
        }
    }

    /// Like [`call`], treating any non-2xx as an error.
    pub async fn expect<B: Serialize, T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&B>,
    ) -> Result<T> {
        match self.call(method, path, body).await? {
            Reply::Ok(v) => Ok(v),
            Reply::Status(s, b) => Err(error_from(s, &b)),
        }
    }

    pub async fn websocket(
        &self,
        path: &str,
    ) -> Result<tokio_tungstenite::WebSocketStream<UnixStream>> {
        let stream = self.connect().await?;
        let (ws, _) =
            tokio_tungstenite::client_async(format!("ws://fortling{path}"), stream).await?;
        Ok(ws)
    }
}

pub fn error_from(status: StatusCode, body: &[u8]) -> anyhow::Error {
    match serde_json::from_slice::<ErrorBody>(body) {
        Ok(e) => anyhow!("{}", e.error),
        Err(_) => anyhow!(
            "daemon returned {status}: {}",
            String::from_utf8_lossy(body)
        ),
    }
}
