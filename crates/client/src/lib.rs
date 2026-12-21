//! Client side of the daemon API: HTTP/JSON and WebSocket over the Unix socket.
//! Shared by the `fortling` CLI and the desktop app.

pub mod paths;
pub mod spec_file;

pub use hyper::{Method, StatusCode};

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use bytes::Bytes;
use fortling_api::ErrorBody;
use http_body_util::{BodyExt, Full};
use hyper::Request;
use hyper_util::rt::TokioIo;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::net::UnixStream;

pub struct Client {
    socket: PathBuf,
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
        }
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    async fn connect(&self) -> Result<UnixStream> {
        UnixStream::connect(&self.socket).await.with_context(|| {
            format!(
                "cannot reach the fortling daemon at {} (start it with `fortling daemon`)",
                self.socket.display()
            )
        })
    }

    pub async fn call<B: Serialize, T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&B>,
    ) -> Result<Reply<T>> {
        let stream = self.connect().await?;
        let (mut sender, conn) =
            hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
        tokio::spawn(async move {
            let _ = conn.await;
        });
        let body = match body {
            Some(b) => Full::new(Bytes::from(serde_json::to_vec(b)?)),
            None => Full::new(Bytes::new()),
        };
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header("host", "fortling")
            .header("content-type", "application/json")
            .body(body)?;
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
