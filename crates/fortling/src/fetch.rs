//! A small HTTPS GET for `fortling catalog update <url>`: public roots only,
//! https only (redirects included), a size cap. The catalog's signature is
//! what makes it trustworthy; TLS only keeps the download private.

use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail};
use http_body_util::{BodyExt, Empty, Limited};
use hyper::Uri;
use hyper_util::rt::TokioIo;

pub async fn https_get(url: &str, max_bytes: usize) -> Result<Vec<u8>> {
    fortling_proxy::tls::install_crypto_provider();
    let tls = fortling_proxy::tls::client_config(None).map_err(|e| anyhow!(e))?;
    let mut url = url.to_string();
    for _ in 0..5 {
        let uri: Uri = url
            .parse()
            .with_context(|| format!("'{url}' is not a URL"))?;
        if uri.scheme_str() != Some("https") {
            bail!("only https:// URLs are fetched ({url})");
        }
        let host = uri
            .host()
            .ok_or_else(|| anyhow!("no host in {url}"))?
            .to_string();
        let port = uri.port_u16().unwrap_or(443);
        let tcp = tokio::net::TcpStream::connect((host.as_str(), port))
            .await
            .with_context(|| format!("connecting to {host}:{port}"))?;
        let name = rustls_pki_types::ServerName::try_from(host.clone())
            .map_err(|_| anyhow!("'{host}' is not a valid server name"))?;
        let stream = tokio_rustls::TlsConnector::from(Arc::clone(&tls))
            .connect(name, tcp)
            .await
            .with_context(|| format!("TLS with {host}"))?;
        let (mut send, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
        tokio::spawn(conn);
        let path = uri.path_and_query().map(|p| p.as_str()).unwrap_or("/");
        let req = hyper::Request::get(path)
            .header(hyper::header::HOST, &host)
            .header(
                hyper::header::USER_AGENT,
                concat!("fortling/", env!("CARGO_PKG_VERSION")),
            )
            .body(Empty::<bytes::Bytes>::new())?;
        let resp = send.send_request(req).await?;
        let status = resp.status();
        if status.is_redirection() {
            let loc = resp
                .headers()
                .get(hyper::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| anyhow!("{url}: redirect without a location"))?;
            url = if loc.starts_with('/') {
                format!(
                    "https://{host}{}{loc}",
                    if port == 443 {
                        String::new()
                    } else {
                        format!(":{port}")
                    }
                )
            } else {
                loc.to_string()
            };
            continue;
        }
        if !status.is_success() {
            bail!("{url}: HTTP {status}");
        }
        let body = Limited::new(resp.into_body(), max_bytes)
            .collect()
            .await
            .map_err(|e| anyhow!("{url}: {e}"))?;
        return Ok(body.to_bytes().to_vec());
    }
    bail!("{url}: too many redirects")
}
