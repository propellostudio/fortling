//! Whether an image fortling did not build has the agent's CLI (D78).
//!
//! fortling installs the CLI only on catalog images (`images`). Any other image
//! has to bring its own, so `up` looks for it in the running sandbox, with the
//! environment the agent will get. Nothing runs on the host.

use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use fortling_api::AgentCli;
use fortling_driver::{ExecOutput, ExecRequest, SandboxDriver};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};

use crate::images::{CATALOG, valid_version};
use crate::terminal::Launch;

/// Name the check runs under (`$0` of the shell script).
const CHECK_NAME: &str = "fortling-agent-check";

/// `$1`: the agent's command; `$2`: `version` to also ask for its version.
const CHECK: &str = r#"command -v "$1" >/dev/null 2>&1 || { echo missing; exit 0; }
echo found
if [ "$2" = version ]; then exec "$1" --version; fi"#;

/// `up` waits this long for an answer.
const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_OUTPUT: usize = 4096;

/// What the check found, saved with the session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Found {
    pub cli: AgentCli,
    pub version: Option<String>,
}

/// Look for the agent's command in running sandbox `id`. `bin` is the agent's
/// binary in the catalog: another command (a wrapper script, say) is not asked
/// for a version, which would not be the agent's. `None` if there is no answer.
pub async fn check(
    driver: &dyn SandboxDriver,
    id: &str,
    launch: &Launch,
    bin: &str,
) -> Option<Found> {
    let program = launch.command.first()?;
    let is_agent = Path::new(program).file_name().is_some_and(|n| n == bin);
    let req = ExecRequest {
        cmd: vec![
            "sh".into(),
            "-c".into(),
            CHECK.into(),
            CHECK_NAME.into(),
            program.clone(),
            if is_agent { "version" } else { "" }.into(),
        ],
        tty: false,
        size: None,
        env: launch.env.clone(),
        workdir: Some(launch.workdir.clone()),
        stdin: false,
    };
    let mut out = vec![];
    // On a timeout, what was printed so far still counts.
    match tokio::time::timeout(TIMEOUT, read(driver, id, req, &mut out)).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => tracing::debug!(session = %id, "looking for the agent CLI: {e:#}"),
        Err(_) => tracing::debug!(session = %id, "looking for the agent CLI: timed out"),
    }
    parse(&String::from_utf8_lossy(&out))
}

async fn read(
    driver: &dyn SandboxDriver,
    id: &str,
    req: ExecRequest,
    out: &mut Vec<u8>,
) -> Result<()> {
    let mut s = driver.exec(id, req).await?;
    while let Some(chunk) = s.output.next().await {
        if let ExecOutput::Stdout(b) = chunk? {
            out.extend_from_slice(&b);
            if out.len() > MAX_OUTPUT {
                break;
            }
        }
    }
    Ok(())
}

/// The output comes from the image, so only an exact version is taken from it.
fn parse(out: &str) -> Option<Found> {
    let (first, rest) = out.split_once('\n')?;
    match first {
        "missing" => Some(Found {
            cli: AgentCli::Missing,
            version: None,
        }),
        "found" => Some(Found {
            cli: AgentCli::Image,
            version: rest
                .split_whitespace()
                .map(|w| w.strip_prefix('v').unwrap_or(w))
                .find(|w| valid_version(w))
                .map(String::from),
        }),
        _ => None,
    }
}

/// Shown at `up` when `program` is not in `image`.
pub fn missing_warning(program: &str, image: &str) -> String {
    let catalog: Vec<String> = CATALOG.iter().map(|(n, _)| format!("base/{n}")).collect();
    format!(
        "'{program}' was not found in the image '{image}', so the agent cannot start: set runtime.image \
         to a catalog image ({}), or to an image that contains it",
        catalog.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(version: Option<&str>) -> Option<Found> {
        Some(Found {
            cli: AgentCli::Image,
            version: version.map(String::from),
        })
    }

    #[test]
    fn versions_as_agents_print_them() {
        assert_eq!(parse("found\n2.1.4 (Claude Code)\n"), image(Some("2.1.4")));
        assert_eq!(parse("found\ncodex-cli 0.9.1\n"), image(Some("0.9.1")));
        assert_eq!(parse("found\nv1.0.0-beta.2\n"), image(Some("1.0.0-beta.2")));
    }

    #[test]
    fn anything_else_is_no_version() {
        for out in ["found\n", "found\nusage: x\n", "found\n<b>2.1</b>\n"] {
            assert_eq!(parse(out), image(None), "{out:?}");
        }
        assert_eq!(parse("missing\n").unwrap().cli, AgentCli::Missing);
        for out in ["", "found", "OCI runtime exec failed: no sh\n"] {
            assert_eq!(parse(out), None, "{out:?}");
        }
    }

    /// The script itself, run by the host's `sh`.
    #[test]
    fn the_script_finds_commands() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path().join("claude");
        std::fs::write(&cli, "#!/bin/sh\necho \"2.1.4 (Claude Code) $1\"\n").unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
        let run = |program: &str, version: &str| {
            let out = std::process::Command::new("sh")
                .args(["-c", CHECK, CHECK_NAME, program, version])
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8(out.stdout).unwrap()
        };
        let cli = cli.to_str().unwrap();
        assert_eq!(
            run(cli, "version"),
            "found\n2.1.4 (Claude Code) --version\n"
        );
        assert_eq!(run(cli, ""), "found\n");
        assert_eq!(run("fortling-no-such-command", "version"), "missing\n");
    }
}
