//! Attachments: files a person copies into a sandbox for the agent to read
//! (`POST /v1/sessions/{id}/attachments`, D74).
//!
//! The request body is a tar archive of regular files and folders with
//! relative paths. The daemon checks it and copies the contents into a new
//! folder under [`ROOT`]; the reply lists where each top-level entry is.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

/// Where attachments are in the sandbox: its tmpfs `/tmp`, so they are never in
/// the repo and go away when the sandbox stops.
pub const ROOT: &str = "/tmp/fortling-attachments";
/// Largest single file.
pub const MAX_FILE: u64 = 25 << 20;
/// All attachments in a sandbox together (its `/tmp` holds 1 GiB).
pub const MAX_TOTAL: u64 = 200 << 20;
/// Files and folders in one request.
pub const MAX_ENTRIES: usize = 2000;
/// Largest request body: the contents plus tar's headers and padding.
pub const MAX_BODY: usize = MAX_TOTAL as usize + (MAX_ENTRIES + 16) * 4096;

/// One attached file or folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    pub name: String,
    /// Absolute path in the sandbox. Safe to paste into a terminal.
    pub path: String,
    /// Size of its contents.
    pub bytes: u64,
}

/// `name` with only characters that mean nothing to a terminal or a shell. The
/// result is typed into the agent's terminal, where a control character would
/// act as a key press. Letters of any script stay.
pub fn safe_name(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || "._-+=@,".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    match s.as_str() {
        "" | "." | ".." => "attachment".into(),
        _ => s,
    }
}

/// `name`, or `name-2.ext`, `name-3.ext`... if it is in `used` already.
pub fn unique_name(used: &mut HashSet<String>, name: &str) -> String {
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => name.split_at(i),
        _ => (name, ""),
    };
    let mut out = name.to_string();
    let mut n = 2;
    while !used.insert(out.clone()) {
        out = format!("{stem}-{n}{ext}");
        n += 1;
    }
    out
}

/// Whether a file or folder of this name usually holds credentials. A reminder for the
/// person attaching it, not a guarantee.
pub fn looks_secret(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    if let Some(rest) = n.strip_prefix(".env") {
        let template = [".example", ".sample", ".template"]
            .iter()
            .any(|t| rest.ends_with(t));
        return (rest.is_empty() || rest.starts_with('.')) && !template;
    }
    const NAMES: [&str; 16] = [
        ".ssh",
        ".aws",
        ".gnupg",
        ".kube",
        "id_rsa",
        "id_dsa",
        "id_ecdsa",
        "id_ed25519",
        ".netrc",
        ".npmrc",
        ".pypirc",
        ".pgpass",
        ".git-credentials",
        ".credentials.json",
        "credentials",
        "credentials.json",
    ];
    const EXTENSIONS: [&str; 7] = [".pem", ".key", ".p12", ".pfx", ".jks", ".keystore", ".kdbx"];
    NAMES.contains(&n.as_str()) || EXTENSIONS.iter().any(|e| n.ends_with(e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_names_cannot_type_into_a_terminal() {
        assert_eq!(safe_name("shot.png"), "shot.png");
        assert_eq!(
            safe_name("Screenshot 2026-12-25 at 1.23\u{202f}PM.png"),
            "Screenshot_2026-12-25_at_1.23_PM.png"
        );
        assert_eq!(safe_name("a\x1b[201~\r$(x);'\".md"), "a__201____x____.md");
        assert_eq!(safe_name("Entwürfe"), "Entwürfe");
        assert_eq!(safe_name(".."), "attachment");
        assert_eq!(safe_name(""), "attachment");
    }

    #[test]
    fn names_stay_unique_and_keep_their_extension() {
        let mut used = HashSet::new();
        let mut u = |n: &str| unique_name(&mut used, n);
        assert_eq!(u("a.png"), "a.png");
        assert_eq!(u("a.png"), "a-2.png");
        assert_eq!(u("a.png"), "a-3.png");
        assert_eq!(u(".env"), ".env");
        assert_eq!(u(".env"), ".env-2");
    }

    #[test]
    fn credential_files_are_recognized() {
        for n in [
            ".env",
            ".env.local",
            "id_ed25519",
            "server.PEM",
            ".npmrc",
            "credentials",
        ] {
            assert!(looks_secret(n), "{n}");
        }
        for n in [
            ".env.example",
            ".environment",
            "id_rsa.pub",
            "shot.png",
            "keys.md",
        ] {
            assert!(!looks_secret(n), "{n}");
        }
    }
}
