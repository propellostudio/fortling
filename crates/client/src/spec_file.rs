//! Writing an edited `agent.yaml` (M6 "allow this host"), shared by the CLI
//! and the desktop app.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use anyhow::{Context, Result, bail};

/// Replace `path`'s text with `after`, but only if it still reads `before`
/// (what the person saw the change against). Written to a temporary file next
/// to it with the same permissions, then renamed over it.
pub fn write_if_unchanged(path: &Path, before: &str, after: &str) -> Result<()> {
    let now =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    if now != before {
        bail!(
            "{} changed since the edit was shown; nothing written (try again)",
            path.display()
        );
    }
    let mode = std::fs::metadata(path)?.permissions().mode();
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "agent.yaml".into());
    let tmp = path.with_file_name(format!(".{name}.fortling-tmp"));
    std::fs::write(&tmp, after).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode & 0o777))?;
    std::fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_only_over_what_was_shown() {
        let dir = std::env::temp_dir().join(format!("fortling-spec-file-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("agent.yaml");
        std::fs::write(&p, "a\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o640)).unwrap();
        assert!(write_if_unchanged(&p, "other\n", "b\n").is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "a\n");
        write_if_unchanged(&p, "a\n", "b\n").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "b\n");
        assert_eq!(
            std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o640
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
