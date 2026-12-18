//! Desktop backend: a thin client of the daemon's Unix socket. It holds no state
//! that agent.yaml or the daemon does not; closing the window detaches from the
//! agent, which keeps running in the daemon.
//!
//! Every command is listed in build.rs and granted to the main webview only
//! (capabilities/default.json). Preview webviews (M4) get none.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

use agentd_api::agent::{self, AgentState, ServerMsg};
use agentd_api::{Change, NeedsApproval, SessionStatus, TermSize, UpRequest, UpResponse};
use agentd_client::{Client, Reply, error_from};
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use tauri::ipc::Channel;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

#[derive(Serialize)]
struct ResolvedView {
    #[serde(flatten)]
    resolved: agentd_spec::Resolved,
    warnings: Vec<String>,
}

#[tauri::command]
fn resolve_spec(repo: String, profile: Option<String>) -> Result<ResolvedView, String> {
    let path = PathBuf::from(repo).join(agentd_spec::SPEC_FILE_NAME);
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let (resolved, _, warnings) =
        agentd_spec::resolve(&text, profile.as_deref()).map_err(|e| e.to_string())?;
    Ok(ResolvedView { resolved, warnings })
}

fn client() -> Result<Client, String> {
    agentd_client::paths::socket()
        .map(Client::new)
        .map_err(|e| format!("{e:#}"))
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum OpenResult {
    Ready {
        session: Box<SessionStatus>,
        actions: Vec<String>,
        warnings: Vec<String>,
    },
    /// Widening changes: show them; call again with `approve: digest` if the
    /// person accepts.
    NeedsApproval {
        changes: Vec<Change>,
        digest: String,
    },
}

/// `agentd up` for a repository folder.
#[tauri::command]
async fn open_repo(
    repo: String,
    profile: Option<String>,
    approve: Option<String>,
) -> Result<OpenResult, String> {
    let dir = std::fs::canonicalize(&repo).map_err(|e| format!("{repo}: {e}"))?;
    let spec_path = dir.join(agentd_spec::SPEC_FILE_NAME);
    if !spec_path.is_file() {
        return Err(format!(
            "{} has no {}: run `agentd init` there first",
            dir.display(),
            agentd_spec::SPEC_FILE_NAME
        ));
    }
    let req = UpRequest {
        spec_path,
        profile: profile.filter(|p| !p.is_empty()),
        approve,
    };
    let reply = client()?
        .call::<_, UpResponse>(agentd_client::Method::POST, "/v1/up", Some(&req))
        .await
        .map_err(|e| format!("{e:#}"))?;
    match reply {
        Reply::Ok(r) => Ok(OpenResult::Ready {
            session: Box::new(r.session),
            actions: r.actions,
            warnings: r.warnings,
        }),
        Reply::Status(s, body) if s.as_u16() == 409 => {
            let n: NeedsApproval = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
            Ok(OpenResult::NeedsApproval {
                changes: n.changes,
                digest: n.digest,
            })
        }
        Reply::Status(s, body) => Err(format!("{:#}", error_from(s, &body))),
    }
}

/// Events for the frontend's terminal, in order.
#[derive(Clone, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum TermEvent {
    Attached {
        state: AgentState,
    },
    /// Terminal output, base64.
    Output {
        data: String,
    },
    Started {
        state: AgentState,
    },
    Exited {
        code: Option<i64>,
    },
    Error {
        message: String,
    },
    /// The connection ended; the frontend may reattach.
    Closed,
}

enum TermCmd {
    Input(Vec<u8>),
    Resize(TermSize),
    Restart,
    Detach,
}

#[derive(Default)]
struct Terminals {
    next: AtomicU32,
    handles: Mutex<HashMap<u32, mpsc::UnboundedSender<TermCmd>>>,
}

impl Terminals {
    fn send(&self, handle: u32, cmd: TermCmd) -> Result<(), String> {
        let tx = self.handles.lock().unwrap().get(&handle).cloned();
        tx.ok_or_else(|| "terminal is not attached".to_string())?
            .send(cmd)
            .map_err(|_| "terminal is not attached".to_string())
    }
}

/// Attach to a session's agent terminal. Returns a handle for input, resize,
/// restart and detach; events arrive on `on_event`.
#[tauri::command]
async fn terminal_attach(
    terms: tauri::State<'_, Terminals>,
    session: String,
    cols: u16,
    rows: u16,
    on_event: Channel<TermEvent>,
) -> Result<u32, String> {
    if !session
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return Err("invalid session id".into());
    }
    let ws = client()?
        .websocket(&format!("/v1/sessions/{session}/agent"))
        .await
        .map_err(|e| format!("{e:#}"))?;
    let (mut ws_tx, mut ws_rx) = ws.split();
    let attach = agent::Attach {
        size: Some(TermSize { cols, rows }),
    };
    ws_tx
        .send(Message::Text(
            serde_json::to_string(&attach).unwrap().into(),
        ))
        .await
        .map_err(|e| e.to_string())?;

    let handle = terms.next.fetch_add(1, Ordering::SeqCst) + 1;
    let (tx, mut rx) = mpsc::unbounded_channel();
    terms.handles.lock().unwrap().insert(handle, tx);

    tokio::spawn(async move {
        let b64 = base64::engine::general_purpose::STANDARD;
        loop {
            tokio::select! {
                msg = ws_rx.next() => {
                    let ev = match msg {
                        Some(Ok(Message::Binary(b))) if b.is_empty() => continue,
                        Some(Ok(Message::Binary(b))) => TermEvent::Output { data: b64.encode(&b) },
                        Some(Ok(Message::Text(t))) => match serde_json::from_str::<ServerMsg>(&t) {
                            Ok(ServerMsg::Attached(state)) => TermEvent::Attached { state },
                            Ok(ServerMsg::Started(state)) => TermEvent::Started { state },
                            Ok(ServerMsg::Exited { code }) => TermEvent::Exited { code },
                            Ok(ServerMsg::Error(message)) => TermEvent::Error { message },
                            Err(_) => continue,
                        },
                        Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                        Some(Ok(_)) => continue,
                    };
                    if on_event.send(ev).is_err() {
                        break;
                    }
                }
                cmd = rx.recv() => {
                    let msg = match cmd {
                        Some(TermCmd::Input(data)) => Message::Binary(data.into()),
                        Some(TermCmd::Resize(size)) => text(&agent::ClientMsg::Resize(size)),
                        Some(TermCmd::Restart) => text(&agent::ClientMsg::Restart),
                        Some(TermCmd::Detach) | None => {
                            let _ = ws_tx.close().await;
                            break;
                        }
                    };
                    if ws_tx.send(msg).await.is_err() {
                        break;
                    }
                }
            }
        }
        let _ = on_event.send(TermEvent::Closed);
    });
    Ok(handle)
}

fn text(m: &agent::ClientMsg) -> Message {
    Message::Text(serde_json::to_string(m).unwrap().into())
}

#[tauri::command]
fn terminal_input(
    terms: tauri::State<'_, Terminals>,
    handle: u32,
    data: Vec<u8>,
) -> Result<(), String> {
    terms.send(handle, TermCmd::Input(data))
}

#[tauri::command]
fn terminal_resize(
    terms: tauri::State<'_, Terminals>,
    handle: u32,
    cols: u16,
    rows: u16,
) -> Result<(), String> {
    terms.send(handle, TermCmd::Resize(TermSize { cols, rows }))
}

#[tauri::command]
fn terminal_restart(terms: tauri::State<'_, Terminals>, handle: u32) -> Result<(), String> {
    terms.send(handle, TermCmd::Restart)
}

/// Stop showing the terminal. The agent keeps running in the daemon.
#[tauri::command]
fn terminal_detach(terms: tauri::State<'_, Terminals>, handle: u32) -> Result<(), String> {
    let tx = terms.handles.lock().unwrap().remove(&handle);
    if let Some(tx) = tx {
        let _ = tx.send(TermCmd::Detach);
    }
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(Terminals::default())
        .invoke_handler(tauri::generate_handler![
            resolve_spec,
            open_repo,
            terminal_attach,
            terminal_input,
            terminal_resize,
            terminal_restart,
            terminal_detach,
        ])
        .run(tauri::generate_context!())
        .expect("error while running agentd app");
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // These shapes are what src/lib/backend.ts expects.
    #[test]
    fn events_match_the_frontend_types() {
        let state = AgentState {
            command: vec!["claude".into()],
            running: false,
            exit_code: Some(0),
        };
        let v = |e: TermEvent| serde_json::to_value(e).unwrap();
        assert_eq!(
            v(TermEvent::Attached {
                state: state.clone()
            }),
            json!({"type": "attached", "state": {"command": ["claude"], "running": false, "exit_code": 0}})
        );
        assert_eq!(
            v(TermEvent::Output {
                data: "aGk=".into()
            }),
            json!({"type": "output", "data": "aGk="})
        );
        assert_eq!(
            v(TermEvent::Exited { code: None }),
            json!({"type": "exited", "code": null})
        );
        assert_eq!(v(TermEvent::Closed), json!({"type": "closed"}));
        let r = serde_json::to_value(OpenResult::NeedsApproval {
            changes: vec![],
            digest: "d".into(),
        })
        .unwrap();
        assert_eq!(
            r,
            json!({"kind": "needsApproval", "changes": [], "digest": "d"})
        );
    }
}
