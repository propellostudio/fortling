//! Starting the daemon when a client finds none running (D71).

use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use tokio::net::UnixStream;

use crate::paths;

/// Held while starting or stopping the daemon: the app makes several calls at
/// once, and one daemon is enough.
pub(crate) static STARTING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const TIMEOUT: Duration = Duration::from_secs(15);
/// A log larger than this is started afresh.
const MAX_LOG: u64 = 5 << 20;

/// Nothing listens on the socket (as opposed to, say, no permission).
pub(crate) fn not_running(e: &std::io::Error) -> bool {
    matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused)
}

/// Where a daemon started by a client writes its log.
pub fn log_path() -> Result<PathBuf> {
    Ok(paths::state_dir()?.join("daemon.log"))
}

/// Start `<exe> daemon` in the background and connect to it. It outlives this
/// process: agents keep running when the app or terminal closes.
pub(crate) async fn launch(socket: &Path, exe: &Path) -> Result<UnixStream> {
    let _starting = STARTING.lock().await;
    if let Ok(s) = UnixStream::connect(socket).await {
        return Ok(s);
    }
    let state = std::path::absolute(paths::state_dir()?)?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&state)
        .with_context(|| format!("creating {}", state.display()))?;
    let log_path = log_path()?;
    if std::fs::metadata(&log_path).is_ok_and(|m| m.len() > MAX_LOG) {
        let _ = std::fs::remove_file(&log_path);
    }
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&log_path)
        .with_context(|| format!("opening {}", log_path.display()))?;
    let log_start = log.metadata()?.len();

    let mut child = Command::new(exe)
        .arg("daemon")
        // It must not hold on to the directory this client was run from.
        .current_dir("/")
        .env("FORTLING_SOCKET", std::path::absolute(socket)?)
        .env("FORTLING_STATE_DIR", &state)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        // Ctrl-C in this terminal is not for the daemon.
        .process_group(0)
        .spawn()
        .with_context(|| format!("cannot start the fortling daemon ({})", exe.display()))?;

    let deadline = Instant::now() + TIMEOUT;
    loop {
        let exited = child.try_wait()?;
        // Checked after `exited`: another client's daemon may have won.
        if let Ok(s) = UnixStream::connect(socket).await {
            // Reap it whenever it exits; this process may outlive it.
            std::thread::spawn(move || child.wait());
            return Ok(s);
        }
        if let Some(status) = exited {
            bail!(
                "the fortling daemon did not start ({status}):\n{}",
                tail(&log_path, log_start)
            );
        }
        if Instant::now() > deadline {
            std::thread::spawn(move || child.wait());
            bail!(
                "the fortling daemon is not answering; see {}",
                log_path.display()
            );
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

/// The end of what the log gained since `from`.
fn tail(path: &Path, from: u64) -> String {
    let read = || -> std::io::Result<String> {
        let mut f = std::fs::File::open(path)?;
        let len = f.metadata()?.len();
        f.seek(SeekFrom::Start(from.max(len.saturating_sub(4096))))?;
        let mut b = vec![];
        f.read_to_end(&mut b)?;
        Ok(String::from_utf8_lossy(&b).trim().to_string())
    };
    read().unwrap_or_default()
}
