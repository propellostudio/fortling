//! Where the daemon keeps its socket and state (DECISIONS D2).

use std::path::PathBuf;

use anyhow::{Context, Result};

pub fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

/// `AGENTD_STATE_DIR`, else `~/Library/Application Support/agentd` on macOS and
/// `$XDG_STATE_HOME/agentd` (default `~/.local/state/agentd`) on Linux.
pub fn state_dir() -> Result<PathBuf> {
    if let Some(d) = std::env::var_os("AGENTD_STATE_DIR") {
        return Ok(PathBuf::from(d));
    }
    let home = home().context("HOME is not set")?;
    if cfg!(target_os = "macos") {
        return Ok(home.join("Library/Application Support/agentd"));
    }
    let base = std::env::var_os("XDG_STATE_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/state"));
    Ok(base.join("agentd"))
}

/// `AGENTD_SOCKET`, else `~/Library/Application Support/agentd/agentd.sock` on
/// macOS and `$XDG_RUNTIME_DIR/agentd.sock` on Linux (falling back to the state
/// dir when `XDG_RUNTIME_DIR` is unset).
pub fn socket() -> Result<PathBuf> {
    if let Some(s) = std::env::var_os("AGENTD_SOCKET") {
        return Ok(PathBuf::from(s));
    }
    if !cfg!(target_os = "macos")
        && let Some(d) = std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty())
    {
        return Ok(PathBuf::from(d).join("agentd.sock"));
    }
    Ok(state_dir()?.join("agentd.sock"))
}
