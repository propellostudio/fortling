//! The agent terminal: `agent.command` running in a PTY inside the sandbox,
//! owned by the daemon so it outlives any one window (API: `fortling_api::agent`).
//!
//! One agent per session. It starts on the first attach, keeps the last
//! [`SCROLLBACK`] bytes of output for clients that attach later, and fans live
//! output out to every attached client. When it exits by itself it stays exited
//! until a client asks for a restart. When fortling stops or replaces the
//! sandbox under it, it starts again with the sandbox.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::pin::Pin;
use std::sync::{Arc, Mutex as StdMutex};

use anyhow::{Result, bail};
use bytes::Bytes;
use fortling_api::TermSize;
use fortling_api::agent::{AgentState, ServerMsg};
use fortling_driver::{ExecControl, ExecOutput, ExecRequest, SandboxDriver};
use futures_util::StreamExt;
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::sync::{Mutex, broadcast};

/// The running agent's stdin, with the generation it belongs to.
type AgentStdin = Pin<Box<dyn AsyncWrite + Send>>;

/// Output kept for clients that attach later.
pub const SCROLLBACK: usize = 256 * 1024;
/// Live events buffered per client before it counts as too slow.
const CLIENT_BACKLOG: usize = 1024;

/// Name the agent wrapper runs under (`$0` of the shell script).
pub const WRAPPER_NAME: &str = "fortling-agent";

/// Runs the agent through `sh`, first stopping an agent left over from before a
/// daemon restart (the daemon cannot reattach to it, and two agents editing the
/// same workspace would fight). The pid file lives in the sandbox's tmpfs /tmp,
/// so it does not survive a sandbox restart. The agent can rewrite it, but that
/// only lets it signal its own processes.
const WRAPPER: &str = r#"f=/tmp/.fortling-agent.pid
if [ -s "$f" ] && old=$(cat "$f") && [ "$old" != "$$" ] && kill -HUP "$old" 2>/dev/null; then
  sleep 1; kill -KILL "$old" 2>/dev/null
fi
echo $$ > "$f"
exec "$@""#;

/// The full command the daemon execs for `agent.command`.
pub fn wrapped(command: &[String]) -> Vec<String> {
    let mut cmd = vec![
        "sh".to_string(),
        "-c".to_string(),
        WRAPPER.to_string(),
        WRAPPER_NAME.to_string(),
    ];
    cmd.extend(command.iter().cloned());
    cmd
}

#[derive(Debug, Clone)]
pub enum Event {
    Output(Bytes),
    Msg(ServerMsg),
}

/// What a newly attached client gets: state, replay, then live events.
pub struct Attachment {
    pub state: AgentState,
    pub scrollback: Vec<u8>,
    pub events: broadcast::Receiver<Event>,
    pub term: Arc<AgentTerm>,
}

/// What to run, from the applied spec.
#[derive(Debug, Clone, PartialEq)]
pub struct Launch {
    pub command: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub workdir: String,
}

#[derive(Default)]
pub struct Terminals {
    map: StdMutex<HashMap<String, Arc<AgentTerm>>>,
    log: Option<Arc<crate::activity::Log>>,
}

impl Terminals {
    /// Terminals that note agent starts and exits in the session log.
    pub fn with_log(log: Arc<crate::activity::Log>) -> Self {
        Self {
            map: StdMutex::default(),
            log: Some(log),
        }
    }

    /// Attach to the session's agent, starting it if it never ran.
    pub async fn attach(
        &self,
        session: &str,
        driver: Arc<dyn SandboxDriver>,
        launch: Launch,
        size: Option<TermSize>,
    ) -> Result<Attachment> {
        let term = self
            .map
            .lock()
            .unwrap()
            .entry(session.to_string())
            .or_insert_with(|| Arc::new(AgentTerm::new(session, self.log.clone())))
            .clone();
        term.attach(driver, launch, size).await
    }

    fn get(&self, session: &str) -> Option<Arc<AgentTerm>> {
        self.map.lock().unwrap().get(session).cloned()
    }

    /// fortling stopped or replaced the sandbox, taking the agent with it. The
    /// next attach starts it again.
    pub async fn interrupted(&self, session: &str) {
        if let Some(term) = self.get(session) {
            term.interrupted().await;
        }
    }

    /// The sandbox is back: start an interrupted agent now if clients are still
    /// attached. Otherwise the next attach does.
    pub async fn resume(
        &self,
        session: &str,
        driver: Arc<dyn SandboxDriver>,
        launch: Launch,
    ) -> Result<()> {
        match self.get(session) {
            Some(term) => term.resume(driver, launch).await,
            None => Ok(()),
        }
    }

    /// The session is gone: drop its terminal (the process went with the sandbox).
    pub fn forget(&self, session: &str) {
        self.map.lock().unwrap().remove(session);
    }
}

pub struct AgentTerm {
    session: String,
    state: Mutex<State>,
    /// Separate from `state` so a blocked write never stalls the output pump.
    stdin: Mutex<Option<(u64, AgentStdin)>>,
    events: broadcast::Sender<Event>,
    log: Option<Arc<crate::activity::Log>>,
}

struct State {
    run: Option<Run>,
    ever_started: bool,
    command: Vec<String>,
    exit_code: Option<i64>,
    scrollback: VecDeque<u8>,
    size: Option<TermSize>,
    generation: u64,
    driver: Option<Arc<dyn SandboxDriver>>,
    launch: Option<Launch>,
}

struct Run {
    control: Arc<dyn ExecControl>,
}

impl State {
    fn snapshot(&self) -> AgentState {
        AgentState {
            command: self.command.clone(),
            running: self.run.is_some(),
            exit_code: if self.run.is_some() {
                None
            } else {
                self.exit_code
            },
        }
    }

    fn record(&mut self, data: &[u8]) {
        self.scrollback.extend(data);
        let excess = self.scrollback.len().saturating_sub(SCROLLBACK);
        self.scrollback.drain(..excess);
    }
}

impl AgentTerm {
    fn new(session: &str, log: Option<Arc<crate::activity::Log>>) -> Self {
        Self {
            log,
            session: session.to_string(),
            state: Mutex::new(State {
                run: None,
                ever_started: false,
                command: vec![],
                exit_code: None,
                scrollback: VecDeque::new(),
                size: None,
                generation: 0,
                driver: None,
                launch: None,
            }),
            stdin: Mutex::new(None),
            events: broadcast::channel(CLIENT_BACKLOG).0,
        }
    }

    async fn attach(
        self: &Arc<Self>,
        driver: Arc<dyn SandboxDriver>,
        launch: Launch,
        size: Option<TermSize>,
    ) -> Result<Attachment> {
        let mut st = self.state.lock().await;
        if size.is_some() {
            st.size = size;
        }
        st.driver = Some(driver);
        st.launch = Some(launch);
        if !st.ever_started {
            self.start(&mut st).await?;
        } else if let (Some(run), Some(size)) = (&st.run, size) {
            let _ = run.control.resize(size).await;
        }
        // Subscribe under the lock: nothing is lost between replay and live.
        Ok(Attachment {
            state: st.snapshot(),
            scrollback: st.scrollback.iter().copied().collect(),
            events: self.events.subscribe(),
            term: self.clone(),
        })
    }

    async fn interrupted(&self) {
        let mut st = self.state.lock().await;
        st.ever_started = false;
        if st.run.take().is_none() {
            return;
        }
        // The output pump of this run no longer speaks for the agent.
        st.generation += 1;
        st.exit_code = None;
        *self.stdin.lock().await = None;
        let note = b"\r\n[agent stopped with the sandbox]\r\n";
        st.record(note);
        let _ = self.events.send(Event::Output(Bytes::from_static(note)));
        let _ = self
            .events
            .send(Event::Msg(ServerMsg::Exited { code: None }));
    }

    async fn resume(
        self: &Arc<Self>,
        driver: Arc<dyn SandboxDriver>,
        launch: Launch,
    ) -> Result<()> {
        let mut st = self.state.lock().await;
        if st.ever_started || self.events.receiver_count() == 0 {
            return Ok(());
        }
        st.driver = Some(driver);
        st.launch = Some(launch);
        self.start(&mut st).await
    }

    /// Start the agent; the caller holds the state lock.
    async fn start(self: &Arc<Self>, st: &mut State) -> Result<()> {
        let (Some(driver), Some(launch)) = (st.driver.clone(), st.launch.clone()) else {
            bail!("no agent to start");
        };
        if launch.command.is_empty() {
            bail!("agent.command is empty");
        }
        let mut env = launch.env.clone();
        env.insert("TERM".into(), "xterm-256color".into());
        env.insert("COLORTERM".into(), "truecolor".into());
        let req = ExecRequest {
            cmd: wrapped(&launch.command),
            tty: true,
            size: st.size,
            env,
            workdir: Some(launch.workdir.clone()),
            stdin: true,
        };
        let session = driver.exec(&self.session, req).await?;
        st.generation += 1;
        st.ever_started = true;
        st.command = launch.command.clone();
        st.exit_code = None;
        st.run = Some(Run {
            control: session.control.clone(),
        });
        *self.stdin.lock().await = Some((st.generation, session.stdin));
        let _ = self
            .events
            .send(Event::Msg(ServerMsg::Started(st.snapshot())));
        if let Some(log) = &self.log {
            log.append(
                &self.session,
                "fortling",
                serde_json::json!({
                    "kind": "command",
                    "via": "agent",
                    "event": "started",
                    "cmd": crate::activity::shell_join(&launch.command),
                }),
            );
        }

        let this = self.clone();
        let generation = st.generation;
        let control = session.control;
        let mut output = session.output;
        tokio::spawn(async move {
            while let Some(chunk) = output.next().await {
                let data = match chunk {
                    Ok(ExecOutput::Stdout(b) | ExecOutput::Stderr(b)) => b,
                    Err(e) => {
                        tracing::debug!(session = %this.session, "agent output: {e}");
                        break;
                    }
                };
                let mut st = this.state.lock().await;
                st.record(&data);
                let _ = this.events.send(Event::Output(data));
            }
            let code = control.exit_code().await.ok().flatten();
            let mut st = this.state.lock().await;
            if st.generation == generation {
                st.run = None;
                st.exit_code = code;
                let mut stdin = this.stdin.lock().await;
                if stdin.as_ref().is_some_and(|(g, _)| *g == generation) {
                    *stdin = None;
                }
                let note = match code {
                    Some(c) => format!("\r\n[agent exited with code {c}]\r\n"),
                    None => "\r\n[agent exited]\r\n".to_string(),
                };
                st.record(note.as_bytes());
                if let Some(log) = &this.log {
                    log.append(
                        &this.session,
                        "fortling",
                        serde_json::json!({
                            "kind": "command",
                            "via": "agent",
                            "event": "exited",
                            "cmd": crate::activity::shell_join(&st.command),
                            "exit": code,
                        }),
                    );
                }
                let _ = this.events.send(Event::Output(Bytes::from(note)));
                let _ = this.events.send(Event::Msg(ServerMsg::Exited { code }));
            }
        });
        Ok(())
    }

    pub async fn input(&self, data: &[u8]) {
        let mut stdin = self.stdin.lock().await;
        if let Some((_, w)) = stdin.as_mut()
            && (w.write_all(data).await.is_err() || w.flush().await.is_err())
        {
            *stdin = None;
        }
    }

    /// Last resize wins when several clients are attached.
    pub async fn resize(&self, size: TermSize) {
        let mut st = self.state.lock().await;
        st.size = Some(size);
        if let Some(run) = &st.run {
            let _ = run.control.resize(size).await;
        }
    }

    /// Show attached clients a line from fortling.
    pub async fn note(&self, text: &str) {
        let note = Bytes::from(format!("\r\n[{text}]\r\n"));
        let mut st = self.state.lock().await;
        st.record(&note);
        let _ = self.events.send(Event::Output(note));
    }

    /// Start again after an exit. No-op while running.
    pub async fn restart(self: &Arc<Self>) -> Result<()> {
        let mut st = self.state.lock().await;
        if st.run.is_some() {
            return Ok(());
        }
        st.record(b"\r\n[restarting the agent]\r\n");
        let _ = self.events.send(Event::Output(Bytes::from_static(
            b"\r\n[restarting the agent]\r\n",
        )));
        self.start(&mut st).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrollback_keeps_the_tail() {
        let t = AgentTerm::new("s", None);
        let mut st = t.state.try_lock().unwrap();
        st.record(&vec![b'a'; SCROLLBACK]);
        st.record(b"xyz");
        assert_eq!(st.scrollback.len(), SCROLLBACK);
        let tail: Vec<u8> = st.scrollback.iter().rev().take(3).rev().copied().collect();
        assert_eq!(tail, b"xyz");
    }

    #[test]
    fn wrapper_passes_the_command_as_arguments() {
        let cmd = wrapped(&["claude".into(), "--model".into(), "x y".into()]);
        assert_eq!(&cmd[..2], ["sh", "-c"]);
        assert_eq!(cmd[3], WRAPPER_NAME);
        assert_eq!(&cmd[4..], ["claude", "--model", "x y"]);
        assert!(cmd[2].ends_with(r#"exec "$@""#));
    }
}
