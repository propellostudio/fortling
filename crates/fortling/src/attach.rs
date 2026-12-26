//! Attachments (D74): a client's tar archive, checked and copied into a sandbox.
//!
//! The archive is never passed on: its entries are read, checked and written to
//! a new one, which `tar` unpacks inside the sandbox through an ordinary exec.
//! No host path is mounted or named. Where the files are is decided here, never
//! taken from the sandbox's output.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::Component;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use fortling_api::attach::{
    Attachment, MAX_ENTRIES, MAX_FILE, MAX_TOTAL, ROOT, safe_name, unique_name,
};
use fortling_driver::{ExecOutput, ExecRequest, ExecSession, SandboxDriver};
use futures_util::StreamExt;
use tokio::io::AsyncWriteExt;

/// Name the script runs under (`$0`).
pub const SCRIPT_NAME: &str = "fortling-attach";

/// `$1`: the new folder, `$2`: size of the archive in KiB, `$3`: limit in KiB.
/// The folder appears only once `tar` succeeded. A copy that failed stays in
/// `.partial-*` until the sandbox stops, and counts towards the limit.
const SCRIPT: &str = r#"root=/tmp/fortling-attachments
umask 077
mkdir -p "$root" || exit 1
used=$(du -sk "$root" | cut -f1)
[ "$((used + $2))" -le "$3" ] || exit 9
mkdir "$root/.partial-$1" &&
  tar -xof - -C "$root/.partial-$1" &&
  mv "$root/.partial-$1" "$root/$1""#;

/// Exit code of [`SCRIPT`] when the limit is reached.
const FULL: i64 = 9;
const TIMEOUT: Duration = Duration::from_secs(120);
/// Output of a failed copy kept for the error message.
const MAX_SAID: usize = 500;

/// A checked archive, ready to unpack.
#[derive(Debug)]
pub struct Checked {
    tar: Vec<u8>,
    /// Name and size of each top-level entry, in order.
    pub entries: Vec<(String, u64)>,
}

/// Read a client's archive: only regular files and folders, only below the
/// folder they are unpacked in, within the limits. Top-level names are made
/// safe to paste into a terminal.
pub fn check(body: &[u8]) -> Result<Checked> {
    let mut archive = tar::Archive::new(body);
    let mut out = tar::Builder::new(vec![]);
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut used = HashSet::new();
    let mut seen = HashSet::new();
    let mut entries: Vec<(String, u64)> = vec![];
    let mut total = 0;
    for (i, entry) in archive.entries()?.enumerate() {
        let mut entry = entry.context("not a complete tar archive")?;
        if i >= MAX_ENTRIES {
            bail!("more than {MAX_ENTRIES} files and folders");
        }
        let kind = entry.header().entry_type();
        let path = entry.path()?.into_owned();
        if !kind.is_file() && !kind.is_dir() {
            bail!("{path:?} is neither a file nor a folder");
        }
        let mut parts = vec![];
        for c in path.components() {
            let Component::Normal(p) = c else {
                bail!("{path:?} is not a plain relative path");
            };
            parts.push(
                p.to_str()
                    .with_context(|| format!("{path:?} is not UTF-8"))?,
            );
        }
        let Some((top, rest)) = parts.split_first() else {
            bail!("an entry has no name");
        };
        if !seen.insert(parts.join("/")) {
            bail!("{path:?} is there twice");
        }
        let at = *index.entry(top.to_string()).or_insert_with(|| {
            entries.push((unique_name(&mut used, &safe_name(top)), 0));
            entries.len() - 1
        });
        let target = std::iter::once(entries[at].0.as_str())
            .chain(rest.iter().copied())
            .collect::<Vec<_>>()
            .join("/");

        let mut h = tar::Header::new_gnu();
        h.set_entry_type(kind);
        h.set_mtime(crate::activity::now_ms() / 1000);
        if kind.is_dir() {
            h.set_mode(0o700);
            h.set_size(0);
            out.append_data(&mut h, &target, std::io::empty())?;
            continue;
        }
        let size = entry.size();
        if size > MAX_FILE {
            bail!("{path:?} is larger than {} MB", MAX_FILE >> 20);
        }
        total += size;
        if total > MAX_TOTAL {
            bail!("more than {} MB in total", MAX_TOTAL >> 20);
        }
        let mut data = vec![];
        entry.read_to_end(&mut data)?;
        if data.len() as u64 != size {
            bail!("not a complete tar archive");
        }
        entries[at].1 += size;
        h.set_mode(0o600);
        h.set_size(size);
        out.append_data(&mut h, &target, &data[..])?;
    }
    if entries.is_empty() {
        bail!("nothing to attach");
    }
    let mut tar = out.into_inner()?;
    // tar reads whole 10 KiB records; a short last one could leave it waiting.
    tar.resize(tar.len().next_multiple_of(10240), 0);
    Ok(Checked { tar, entries })
}

/// A folder name no earlier attachment used: the time in milliseconds, moved on
/// if two come at once.
fn new_folder() -> String {
    static LAST: Mutex<u64> = Mutex::new(0);
    let mut last = LAST.lock().unwrap();
    *last = crate::activity::now_ms().max(*last + 1);
    format!("{:x}", *last)
}

/// Unpack `files` in a new folder in sandbox `name`.
pub async fn copy(
    driver: &dyn SandboxDriver,
    name: &str,
    files: Checked,
) -> Result<Vec<Attachment>> {
    let folder = new_folder();
    // The archive's size stands for its contents', so leave room for headers.
    let kib = files.tar.len().div_ceil(1024);
    let limit = (MAX_TOTAL >> 10) as usize + MAX_ENTRIES * 4;
    let mut cmd: Vec<String> = ["sh", "-c", SCRIPT, SCRIPT_NAME, &folder]
        .map(String::from)
        .into();
    cmd.extend([kib.to_string(), limit.to_string()]);
    let req = ExecRequest {
        cmd,
        tty: false,
        size: None,
        env: Default::default(),
        workdir: Some("/".into()),
        stdin: true,
    };
    let (code, said) = tokio::time::timeout(TIMEOUT, run(driver, name, req, &files.tar))
        .await
        .map_err(|_| anyhow!("copying into the sandbox took too long"))??;
    match code {
        Some(0) => {}
        Some(FULL) => bail!(
            "the sandbox's attachments would exceed {} MB; they are cleared when it stops",
            MAX_TOTAL >> 20
        ),
        _ => {
            // From the sandbox, so untrusted: no control characters.
            let said: String = String::from_utf8_lossy(&said)
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            bail!("copying into the sandbox failed: {}", said.trim());
        }
    }
    Ok(files
        .entries
        .into_iter()
        .map(|(name, bytes)| Attachment {
            path: format!("{ROOT}/{folder}/{name}"),
            name,
            bytes,
        })
        .collect())
}

/// Run `req` with `input` as its stdin; its exit code and (some) output.
async fn run(
    driver: &dyn SandboxDriver,
    name: &str,
    req: ExecRequest,
    input: &[u8],
) -> Result<(Option<i64>, Vec<u8>)> {
    let ExecSession {
        mut stdin,
        mut output,
        control,
    } = driver.exec(name, req).await?;
    let write = async {
        // Fails if the script gives up early; the exit code says why.
        let _ = stdin.write_all(input).await;
        let _ = stdin.shutdown().await;
        // Only the end of the output ends the run.
        std::future::pending::<()>().await
    };
    let read = async {
        let mut said = vec![];
        while let Some(chunk) = output.next().await {
            let (ExecOutput::Stdout(b) | ExecOutput::Stderr(b)) = chunk?;
            said.extend_from_slice(&b[..b.len().min(MAX_SAID - said.len())]);
        }
        anyhow::Ok(said)
    };
    let said = tokio::select! {
        said = read => said?,
        () = write => unreachable!("write never ends"),
    };
    Ok((control.exit_code().await?, said))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: tar::EntryType = tar::EntryType::Regular;
    const DIR: tar::EntryType = tar::EntryType::Directory;

    fn tar_of(entries: &[(&str, tar::EntryType, &[u8])]) -> Vec<u8> {
        let mut b = tar::Builder::new(vec![]);
        for (path, kind, data) in entries {
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(*kind);
            h.set_mode(0o4777);
            h.set_size(data.len() as u64);
            // Written raw: set_path refuses the paths these tests are about.
            h.as_old_mut().name[..path.len()].copy_from_slice(path.as_bytes());
            h.set_cksum();
            b.append(&h, *data).unwrap();
        }
        b.into_inner().unwrap()
    }

    fn refused(entries: &[(&str, tar::EntryType, &[u8])]) -> String {
        format!("{:#}", check(&tar_of(entries)).unwrap_err())
    }

    #[test]
    fn refuses_what_could_land_elsewhere() {
        for path in ["../a", "a/../../b", "/etc/passwd"] {
            assert!(refused(&[(path, FILE, b"")]).contains("plain relative path"));
        }
        use tar::EntryType as T;
        for kind in [T::Symlink, T::Link, T::Fifo, T::Char, T::Block] {
            assert!(refused(&[("a", kind, b"")]).contains("neither a file"));
        }
        assert!(refused(&[("a", FILE, b"1"), ("a", FILE, b"2")]).contains("twice"));
        assert!(refused(&[]).contains("nothing to attach"));
        assert!(check(b"not a tar").is_err());
    }

    #[test]
    fn enforces_the_limits() {
        let mut h = tar::Header::new_gnu();
        h.set_path("big").unwrap();
        h.set_size(MAX_FILE + 1);
        h.set_cksum();
        let e = check(h.as_bytes()).unwrap_err();
        assert!(e.to_string().contains("larger than 25 MB"), "{e}");
        // Says 10 bytes, holds none.
        h.set_size(10);
        h.set_cksum();
        assert!(check(h.as_bytes()).is_err());

        let names: Vec<String> = (0..=MAX_ENTRIES).map(|i| i.to_string()).collect();
        let many: Vec<_> = names.iter().map(|n| (n.as_str(), FILE, &b""[..])).collect();
        assert!(refused(&many).contains("more than 2000"));
    }

    #[test]
    fn top_level_names_are_safe_and_unique_and_modes_are_reset() {
        let c = check(&tar_of(&[
            ("a b.txt", FILE, b"1"),
            ("a\x1bb.txt", FILE, b"22"),
            ("my dir", DIR, b""),
            ("my dir/in side.txt", FILE, b"333"),
        ]))
        .unwrap();
        let entries: Vec<_> = c.entries.iter().map(|(n, b)| (n.as_str(), *b)).collect();
        assert_eq!(entries, [("a_b.txt", 1), ("a_b-2.txt", 2), ("my_dir", 3)]);
        assert_eq!(c.tar.len() % 10240, 0);
        let got: Vec<String> = tar::Archive::new(&c.tar[..])
            .entries()
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                let path = e.path().unwrap().display().to_string();
                format!("{:o} {path}", e.header().mode().unwrap())
            })
            .collect();
        assert_eq!(
            got,
            [
                "600 a_b.txt",
                "600 a_b-2.txt",
                "700 my_dir",
                "600 my_dir/in side.txt"
            ]
        );
    }

    /// The script itself, run by this machine's `sh` and `tar` in a scratch folder.
    #[test]
    fn script_hides_failed_copies() {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("at");
        let script = SCRIPT.replace(ROOT, root.to_str().unwrap());
        assert_ne!(script, SCRIPT, "the script and ROOT name the same folder");
        let run = |folder: &str, limit: &str, input: &[u8]| {
            let mut c = Command::new("sh")
                .args(["-c", &script, SCRIPT_NAME, folder, "20", limit])
                .stdin(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let _ = c.stdin.take().unwrap().write_all(input);
            c.wait().unwrap().code()
        };
        let long = format!("d/{}", "n".repeat(90));
        let c = check(&tar_of(&[
            ("d", DIR, b""),
            (&long, FILE, b"deep"),
            ("a.txt", FILE, b"hello"),
        ]))
        .unwrap();
        assert_eq!(run("1", "100000", &c.tar), Some(0));
        assert_eq!(std::fs::read(root.join("1/a.txt")).unwrap(), b"hello");
        assert_eq!(std::fs::read(root.join("1").join(&long)).unwrap(), b"deep");
        // Over the limit, and cut short inside a file.
        assert_eq!(run("2", "10", &c.tar), Some(FULL as i32));
        assert_ne!(run("3", "100000", &c.tar[..1026]), Some(0));
        assert!(!root.join("2").exists() && !root.join("3").exists());
        assert!(!root.join(".partial-1").exists());
    }

    #[test]
    fn folders_differ() {
        let f: HashSet<String> = (0..100).map(|_| new_folder()).collect();
        assert_eq!(f.len(), 100);
    }
}
