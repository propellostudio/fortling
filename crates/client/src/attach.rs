//! Copying files and folders into a session's sandbox for its agent to read (D74).

use std::collections::{BTreeSet, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use fortling_api::SessionStatus;
use fortling_api::attach::{
    Attachment, MAX_ENTRIES, MAX_FILE, MAX_TOTAL, looks_secret, unique_name,
};
use hyper::Method;

use crate::{Client, Reply, error_from};

/// A file or folder to create in the sandbox.
#[derive(Debug, PartialEq, Eq)]
pub struct Entry {
    /// Relative, with `/`: a name, or a place in a folder that comes before it.
    pub path: String,
    /// The contents; `None`: a folder.
    pub data: Option<Vec<u8>>,
}

/// Where a file a person picked comes from.
#[derive(Debug, PartialEq, Eq)]
pub enum Source {
    /// In the workspace: the agent has it at this path, nothing to copy.
    Workspace(String),
    /// Anywhere else, with symlinks resolved.
    Host(PathBuf),
}

/// Find out where `path` is. `workspace` is the host folder the sandbox sees as
/// `/workspace`.
pub fn locate(path: &Path, workspace: Option<&Path>) -> Result<Source> {
    let real = path
        .canonicalize()
        .with_context(|| path.display().to_string())?;
    if let Some(rel) = workspace.and_then(|w| real.strip_prefix(w).ok()) {
        let rel = rel
            .to_str()
            .with_context(|| format!("{}: the name is not UTF-8", path.display()))?;
        let at = format!("/workspace/{rel}");
        return Ok(Source::Workspace(at.trim_end_matches('/').into()));
    }
    Ok(Source::Host(real))
}

/// Left out of folders: large, and the agent can make its own.
const LEFT_OUT: [&str; 2] = [".git", "node_modules"];

/// What will be copied. Found first and read later, so that nothing is read or
/// sent when a limit is exceeded or the person has to be asked.
#[derive(Default)]
struct Plan {
    /// Path in the sandbox, and the file to read (`None`: a folder).
    entries: Vec<(String, Option<PathBuf>)>,
    used: HashSet<String>,
    bytes: u64,
    may_hold_credentials: Vec<String>,
    notes: Vec<String>,
}

impl Plan {
    /// Add `real`, which the person picked as `given`.
    fn add(&mut self, given: &Path, real: &Path, workspace: Option<&Path>) -> Result<()> {
        let name = given
            .file_name()
            .or(real.file_name())
            .with_context(|| format!("{} has no name", given.display()))?
            .to_string_lossy()
            .into_owned();
        let name = unique_name(&mut self.used, &name);
        // Either name: a link called notes.txt may lead to a key.
        let real_name = real.file_name().unwrap_or_default().to_string_lossy();
        if looks_secret(&name) || looks_secret(&real_name) {
            self.may_hold_credentials.push(name.clone());
        }
        // Not only the entry itself: `real` has its links resolved.
        let meta = std::fs::metadata(real).with_context(|| given.display().to_string())?;
        if !meta.is_dir() {
            return self.file(name, real, &meta);
        }
        let mut left_out = BTreeSet::new();
        let mut others = 0;
        self.folder(&name, real, workspace, &mut left_out, &mut others)?;
        let mut left_out: Vec<String> = left_out.into_iter().collect();
        match others {
            0 => {}
            1 => left_out.push("1 link or special file".into()),
            n => left_out.push(format!("{n} links or special files")),
        }
        if !left_out.is_empty() {
            self.notes
                .push(format!("{name}: left out {}", left_out.join(", ")));
        }
        Ok(())
    }

    fn push(&mut self, path: String, source: Option<PathBuf>) -> Result<()> {
        if self.entries.len() >= MAX_ENTRIES {
            bail!("more than {MAX_ENTRIES} files and folders");
        }
        self.entries.push((path, source));
        Ok(())
    }

    fn file(&mut self, path: String, real: &Path, meta: &std::fs::Metadata) -> Result<()> {
        // Opening a named pipe would wait for a writer.
        if !meta.is_file() {
            bail!("{path} is not a regular file");
        }
        if meta.len() > MAX_FILE {
            bail!("{path} is larger than {} MB", MAX_FILE >> 20);
        }
        self.bytes += meta.len();
        if self.bytes > MAX_TOTAL {
            bail!("more than {} MB in total", MAX_TOTAL >> 20);
        }
        self.push(path, Some(real.into()))
    }

    /// Add a folder and what is in it. Links are not followed: one could lead
    /// anywhere on this computer.
    fn folder(
        &mut self,
        path: &str,
        real: &Path,
        workspace: Option<&Path>,
        left_out: &mut BTreeSet<String>,
        others: &mut usize,
    ) -> Result<()> {
        self.push(path.into(), None)?;
        let mut inside = std::fs::read_dir(real)
            .and_then(|d| d.collect::<std::io::Result<Vec<_>>>())
            .with_context(|| path.to_string())?;
        inside.sort_by_key(|e| e.file_name());
        for e in inside {
            let name = e.file_name();
            let name = name
                .to_str()
                .with_context(|| format!("{path}/{}: the name is not UTF-8", name.display()))?;
            let at = format!("{path}/{name}");
            // Not following a link.
            let meta = e.metadata().with_context(|| at.clone())?;
            if LEFT_OUT.contains(&name) {
                left_out.insert(name.into());
                continue;
            }
            if workspace == Some(&e.path()) {
                // The agent has it, and could change it while it is read.
                left_out.insert(format!("{name} (it is /workspace)"));
                continue;
            }
            if !meta.is_dir() && !meta.is_file() {
                *others += 1;
                continue;
            }
            if looks_secret(name) {
                self.may_hold_credentials.push(at.clone());
            }
            if meta.is_dir() {
                self.folder(&at, &e.path(), workspace, left_out, others)?;
            } else {
                self.file(at, &e.path(), &meta)?;
            }
        }
        Ok(())
    }

    fn read(entries: Vec<(String, Option<PathBuf>)>) -> Result<Vec<Entry>> {
        let mut total = 0;
        entries
            .into_iter()
            .map(|(path, source)| {
                let Some(source) = source else {
                    return Ok(Entry { path, data: None });
                };
                let mut data = vec![];
                std::fs::File::open(source)
                    .and_then(|f| f.take(MAX_FILE + 1).read_to_end(&mut data))
                    .with_context(|| path.clone())?;
                // Again: it may have grown.
                total += data.len() as u64;
                if data.len() as u64 > MAX_FILE || total > MAX_TOTAL {
                    bail!("{path} grew past the size limit");
                }
                Ok(Entry {
                    path,
                    data: Some(data),
                })
            })
            .collect()
    }
}

/// What came of [`Client::send_paths`].
#[derive(Debug, PartialEq, Eq)]
pub enum Sent {
    Done {
        /// Where the agent finds each path, in order.
        paths: Vec<String>,
        /// What was left out of folders.
        notes: Vec<String>,
        /// A folder was copied: later changes on either side stay there.
        folder: bool,
    },
    /// Nothing was sent: these may hold credentials, so ask the person first.
    MayHoldCredentials(Vec<String>),
}

/// `path` as typed into a terminal: what a shell would act on is escaped. A
/// control character would be a key press, so it is refused.
pub fn typed(path: &str) -> Result<String> {
    if path.chars().any(char::is_control) {
        bail!("{path:?} has control characters in its name");
    }
    let mut out = String::with_capacity(path.len());
    for c in path.chars() {
        if !c.is_alphanumeric() && !"/._-+=@,:%".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    Ok(out)
}

fn archive(entries: &[Entry]) -> Result<Vec<u8>> {
    let mut tar = tar::Builder::new(vec![]);
    for e in entries {
        let mut h = tar::Header::new_gnu();
        let data = e.data.as_deref().unwrap_or_default();
        h.set_size(data.len() as u64);
        if e.data.is_none() {
            h.set_entry_type(tar::EntryType::Directory);
            h.set_mode(0o700);
        } else {
            h.set_mode(0o600);
        }
        tar.append_data(&mut h, &e.path, data)
            .with_context(|| format!("{:?}", e.path))?;
    }
    Ok(tar.into_inner()?)
}

impl Client {
    /// Give the session's agent the files and folders at `paths`: copies those
    /// outside the workspace. All or none.
    pub async fn send_paths(
        &self,
        session: &str,
        paths: &[PathBuf],
        allow_credentials: bool,
    ) -> Result<Sent> {
        let status: SessionStatus = self
            .expect::<(), _>(Method::GET, &format!("/v1/sessions/{session}"), None)
            .await?;
        let given = paths.to_vec();
        // Reading a folder takes a while: not on the async threads.
        let prepared = tokio::task::spawn_blocking(move || {
            let workspace = status.workspace.as_deref();
            let sources = given
                .iter()
                .map(|p| locate(p, workspace))
                .collect::<Result<Vec<_>>>()?;
            let mut plan = Plan::default();
            for (given, source) in given.iter().zip(&sources) {
                if let Source::Host(real) = source {
                    plan.add(given, real, workspace)?;
                }
            }
            if !plan.may_hold_credentials.is_empty() && !allow_credentials {
                return Ok(Err(plan.may_hold_credentials));
            }
            let entries = Plan::read(plan.entries)?;
            anyhow::Ok(Ok((sources, entries, plan.notes)))
        })
        .await??;
        let (sources, entries, notes) = match prepared {
            Ok(p) => p,
            Err(names) => return Ok(Sent::MayHoldCredentials(names)),
        };
        let folder = entries.iter().any(|e| e.data.is_none());
        let copied = if entries.is_empty() {
            vec![]
        } else {
            self.attach(session, &entries).await?
        };
        let mut copied = copied.into_iter();
        let paths = sources
            .into_iter()
            .map(|s| match s {
                Source::Workspace(path) => Ok(path),
                Source::Host(_) => Ok(copied.next().context("incomplete reply")?.path),
            })
            .collect::<Result<_>>()?;
        Ok(Sent::Done {
            paths,
            notes,
            folder,
        })
    }

    /// Create `entries` in the sandbox; returns where each top-level one is, in
    /// order.
    pub async fn attach(&self, session: &str, entries: &[Entry]) -> Result<Vec<Attachment>> {
        let reply = self
            .send(
                Method::POST,
                &format!("/v1/sessions/{session}/attachments"),
                "application/x-tar",
                archive(entries)?.into(),
            )
            .await?;
        match reply {
            Reply::Ok(v) => Ok(v),
            // A daemon from before an update has no such route.
            Reply::Status(s, b) if s.as_u16() == 404 && b.is_empty() => bail!(
                "the running daemon is an older version without attachments; `fortling daemon restart` switches (it ends running agents' terminals)"
            ),
            Reply::Status(s, b) => Err(error_from(s, &b)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_files_are_not_copied() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let repo = root.join("repo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/a.rs"), "").unwrap();
        std::fs::write(root.join("outside.txt"), "").unwrap();
        std::os::unix::fs::symlink(root.join("outside.txt"), repo.join("link")).unwrap();
        let at = |p: &str| locate(&root.join(p), Some(&repo)).unwrap();
        assert_eq!(
            at("repo/src/a.rs"),
            Source::Workspace("/workspace/src/a.rs".into())
        );
        assert_eq!(at("repo"), Source::Workspace("/workspace".into()));
        // The sandbox cannot follow a link that leads out of the workspace.
        assert_eq!(at("repo/link"), Source::Host(root.join("outside.txt")));
        assert!(locate(&root.join("missing"), Some(&repo)).is_err());
    }

    #[test]
    fn typed_paths_are_one_word_and_press_no_keys() {
        assert_eq!(typed("/workspace/a-b.png").unwrap(), "/workspace/a-b.png");
        assert_eq!(
            typed("/workspace/my $x.md").unwrap(),
            r"/workspace/my\ \$x.md"
        );
        assert!(typed("/workspace/a\rb").is_err());
        assert!(typed("/workspace/a\x1b[201~").is_err());
    }

    fn plan(paths: &[&Path], workspace: Option<&Path>) -> Result<Plan> {
        let mut plan = Plan::default();
        for p in paths {
            plan.add(p, &p.canonicalize().unwrap(), workspace)?;
        }
        Ok(plan)
    }
    fn names(p: &Plan) -> Vec<&str> {
        p.entries.iter().map(|(n, _)| n.as_str()).collect()
    }

    #[test]
    fn folders_are_copied_without_links_git_or_node_modules() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let d = root.join("designs");
        for sub in [".git", "a/node_modules/x", "empty", "repo"] {
            std::fs::create_dir_all(d.join(sub)).unwrap();
        }
        for f in ["a/1.txt", "a/node_modules/x/i.js", ".git/HEAD", "repo/r"] {
            std::fs::write(d.join(f), f).unwrap();
        }
        std::fs::write(root.join("outside"), "secret").unwrap();
        std::os::unix::fs::symlink(root.join("outside"), d.join("link")).unwrap();
        std::os::unix::fs::symlink(&root, d.join("up")).unwrap();
        let p = plan(&[&d], Some(&d.join("repo"))).unwrap();
        assert_eq!(
            names(&p),
            ["designs", "designs/a", "designs/a/1.txt", "designs/empty"]
        );
        assert_eq!(
            p.notes,
            [
                "designs: left out .git, node_modules, repo (it is /workspace), 2 links or special files"
            ]
        );
        assert!(p.may_hold_credentials.is_empty());
        let read = Plan::read(p.entries).unwrap();
        assert_eq!(read[2].data.as_deref(), Some(&b"a/1.txt"[..]));
        assert_eq!(read[3].data, None);
        // The one the person picked is copied, whatever its name.
        let p = plan(&[&d.join("a/node_modules")], None).unwrap();
        assert_eq!(names(&p)[0], "node_modules");
    }

    #[test]
    fn folders_name_the_credentials_in_them() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path().join("app");
        std::fs::create_dir_all(d.join("deploy/.ssh")).unwrap();
        std::fs::write(d.join(".env"), "k").unwrap();
        std::fs::write(d.join(".env.example"), "k").unwrap();
        let p = plan(&[&d], None).unwrap();
        assert_eq!(p.may_hold_credentials, ["app/.env", "app/deploy/.ssh"]);
    }

    #[test]
    fn limits_count_everything_before_anything_is_read() {
        let tmp = tempfile::tempdir().unwrap();
        let sized = |name: &str, len: u64| {
            let p = tmp.path().join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::File::create(&p).unwrap().set_len(len).unwrap();
            p
        };
        let why = |paths: &[&Path]| plan(paths, None).err().unwrap().to_string();
        sized("big/x/file", MAX_FILE + 1);
        let e = why(&[&tmp.path().join("big")]);
        assert!(e.contains("big/x/file is larger than 25 MB"), "{e}");
        for i in 0..5 {
            sized(&format!("one/{i}"), MAX_FILE);
            sized(&format!("two/{i}"), MAX_FILE);
        }
        let (one, two) = (tmp.path().join("one"), tmp.path().join("two"));
        assert!(plan(&[&one], None).is_ok());
        assert!(why(&[&one, &two]).contains("more than 200 MB"));
        for i in 0..MAX_ENTRIES {
            sized(&format!("many/{i}"), 0);
        }
        assert!(why(&[&tmp.path().join("many")]).contains("more than 2000"));
    }

    #[test]
    fn same_names_from_different_folders_stay_apart() {
        let tmp = tempfile::tempdir().unwrap();
        for f in ["a/x.png", "b/x.png"] {
            let p = tmp.path().join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, f).unwrap();
        }
        let p = plan(
            &[&tmp.path().join("a/x.png"), &tmp.path().join("b/x.png")],
            None,
        )
        .unwrap();
        assert_eq!(names(&p), ["x.png", "x-2.png"]);
    }
}
