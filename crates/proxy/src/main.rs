//! `fortling-proxy`: reads config lines on stdin, writes hello/ready/events on stdout.

use fortling_proxy::{FromProxy, Proxy, ToProxy, protocol::PROTOCOL};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

#[tokio::main]
async fn main() {
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<FromProxy>();
    let writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(msg) = out_rx.recv().await {
            let mut line = serde_json::to_vec(&msg).expect("serialisable");
            line.push(b'\n');
            if stdout.write_all(&line).await.is_err() || stdout.flush().await.is_err() {
                // Nobody is listening; keep enforcing policy regardless.
                continue;
            }
        }
    });
    let _ = out_tx.send(FromProxy::Hello {
        protocol: PROTOCOL,
        version: env!("CARGO_PKG_VERSION").to_string(),
    });

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let fwd = out_tx.clone();
    tokio::spawn(async move {
        while let Some(e) = ev_rx.recv().await {
            let _ = fwd.send(FromProxy::Event(e));
        }
    });
    let proxy = Proxy::new(ev_tx, Default::default());

    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    loop {
        match lines.next_line().await {
            Ok(Some(line)) if line.trim().is_empty() => continue,
            Ok(Some(line)) => match serde_json::from_str::<ToProxy>(&line) {
                Ok(ToProxy::Hello) => {
                    let _ = out_tx.send(FromProxy::Hello {
                        protocol: PROTOCOL,
                        version: env!("CARGO_PKG_VERSION").to_string(),
                    });
                }
                Ok(ToProxy::Config(cfg)) => {
                    let generation = cfg.generation;
                    match proxy.apply(*cfg).await {
                        Ok(_) => {
                            let _ = out_tx.send(FromProxy::Ready { generation });
                        }
                        Err(message) => {
                            let _ = out_tx.send(FromProxy::Error { message });
                        }
                    }
                }
                // Never echo the line: it may contain secret values.
                Err(e) => {
                    let _ = out_tx.send(FromProxy::Error {
                        message: format!("bad control message at column {}", e.column()),
                    });
                }
            },
            // The daemon went away. Keep serving with the last config; it will
            // reattach and resend.
            Ok(None) | Err(_) => break,
        }
    }
    drop(out_tx);
    std::future::pending::<()>().await;
    let _ = writer.await;
}
