//! fortling's helper image: the egress proxy (run beside each sandbox) and the
//! preview relay (copied into sandboxes). Never pulled from a registry, where
//! a name could be squatted (D34); fortling makes it on first Start (D66):
//!
//! - **release builds** carry static Linux binaries of both (compiled in by
//!   `build.rs`) and assemble a `FROM scratch` image from them, offline, in
//!   about a second. The tag includes a hash of the binaries, so an image made
//!   by another build is never reused.
//! - **development builds** run from a checkout and build
//!   `images/proxy/Dockerfile` from the Rust sources (a few minutes, once).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use fortling_driver::{BuildFile, BuildRequest};
use sha2::{Digest, Sha256};

/// Static Linux binaries for one CPU architecture (Go's name for it).
pub struct Arch {
    pub arch: &'static str,
    pub proxy: &'static [u8],
    pub relay: &'static [u8],
}

/// The binaries compiled into this fortling (empty in development builds).
pub static EMBEDDED: &[Arch] = include!(concat!(env!("OUT_DIR"), "/helper_binaries.rs"));

/// Label marking images fortling made this way.
pub const LABEL_HELPER: &str = "dev.fortling.helper";

/// Path of the source build's Dockerfile, relative to the checkout.
pub const DOCKERFILE: &str = "images/proxy/Dockerfile";

/// The image assembled from release binaries.
const BINARIES_DOCKERFILE: &str = "FROM scratch
COPY fortling-proxy fortling-relay /
USER 65532:65532
ENTRYPOINT [\"/fortling-proxy\"]
";

enum Source {
    Binaries(&'static [Arch]),
    Checkout(PathBuf),
}

pub struct HelperImage {
    pub tag: String,
    source: Source,
}

impl HelperImage {
    /// What this build of fortling can make: from its compiled-in binaries,
    /// else from the checkout it was built in, if that is still there.
    pub fn for_this_build() -> Option<HelperImage> {
        if !EMBEDDED.is_empty() {
            return Some(Self::from_binaries(EMBEDDED));
        }
        let checkout = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        checkout
            .join(DOCKERFILE)
            .is_file()
            .then(|| Self::from_checkout(checkout))
    }

    /// `embedded` in releases, `built from <checkout>` in development builds.
    /// scripts/check-package.sh looks for it in the daemon's log.
    pub fn origin(&self) -> String {
        match &self.source {
            Source::Binaries(_) => "embedded".into(),
            Source::Checkout(dir) => format!("built from {}", dir.display()),
        }
    }

    pub fn from_binaries(set: &'static [Arch]) -> HelperImage {
        let mut h = Sha256::new();
        for a in set {
            for part in [a.arch.as_bytes(), a.proxy, a.relay] {
                h.update((part.len() as u64).to_le_bytes());
                h.update(part);
            }
        }
        let hash: String = h
            .finalize()
            .iter()
            .take(6)
            .map(|b| format!("{b:02x}"))
            .collect();
        HelperImage {
            tag: format!("fortling-proxy:{}-{hash}", env!("CARGO_PKG_VERSION")),
            source: Source::Binaries(set),
        }
    }

    /// Built from source under the version's tag, the one
    /// scripts/build-images.sh also makes.
    pub fn from_checkout(dir: PathBuf) -> HelperImage {
        HelperImage {
            tag: format!("fortling-proxy:{}", env!("CARGO_PKG_VERSION")),
            source: Source::Checkout(dir),
        }
    }

    /// What a missing image means: seconds or minutes of work.
    pub fn compiles(&self) -> bool {
        matches!(self.source, Source::Checkout(_))
    }

    /// The build for an engine running `arch` images (`None`: unknown).
    pub fn request(&self, arch: Option<&str>) -> Result<BuildRequest> {
        let labels = BTreeMap::from([(LABEL_HELPER.into(), env!("CARGO_PKG_VERSION").into())]);
        match &self.source {
            Source::Binaries(set) => {
                let arch = arch.ok_or_else(|| {
                    anyhow!("the container runtime did not say its CPU architecture, so fortling cannot pick its helper binaries")
                })?;
                let a = set.iter().find(|a| a.arch == arch).ok_or_else(|| {
                    anyhow!(
                        "this fortling has helper binaries for {} only; the container runtime runs {arch}",
                        set.iter().map(|a| a.arch).collect::<Vec<_>>().join(", ")
                    )
                })?;
                Ok(BuildRequest {
                    tag: self.tag.clone(),
                    dockerfile: BINARIES_DOCKERFILE.into(),
                    labels,
                    files: vec![
                        BuildFile {
                            path: "fortling-proxy".into(),
                            mode: 0o755,
                            data: a.proxy.to_vec(),
                        },
                        BuildFile {
                            path: "fortling-relay".into(),
                            mode: 0o755,
                            data: a.relay.to_vec(),
                        },
                    ],
                })
            }
            Source::Checkout(dir) => {
                let text = std::fs::read_to_string(dir.join(DOCKERFILE))
                    .with_context(|| format!("reading {}", dir.join(DOCKERFILE).display()))?;
                Ok(BuildRequest {
                    tag: self.tag.clone(),
                    dockerfile: classic_dockerfile(&text),
                    labels,
                    files: rust_sources(dir)?,
                })
            }
        }
    }
}

/// The Dockerfile for Docker's classic builder (what the engine API runs):
/// without `--mount=type=cache` options, which only speed up BuildKit builds.
fn classic_dockerfile(text: &str) -> String {
    fn strip(mut s: &str) -> &str {
        while let Some(r) = s.strip_prefix("--mount=type=cache") {
            s = r
                .split_once(char::is_whitespace)
                .map(|(_, a)| a.trim_start())
                .unwrap_or("");
        }
        s
    }
    let mut out = String::new();
    for line in text.lines() {
        let t = line.trim_start();
        if let Some(args) = t.strip_prefix("RUN ") {
            match strip(args.trim_start()) {
                rest if rest.len() == args.trim_start().len() => out += line,
                rest => out += &format!("RUN {rest}"),
            }
        } else if t.starts_with("--mount=type=cache") {
            // A continuation line holding only mounts goes; else keep the rest.
            match strip(t) {
                "\\" | "" => continue,
                rest => out += &format!("    {rest}"),
            }
        } else {
            out += line;
        }
        out.push('\n');
    }
    out
}

/// The files a `cargo build` of the workspace needs: the root manifest and
/// lock file, and every member (crates/*, app/src-tauri) without build output.
fn rust_sources(root: &Path) -> Result<Vec<BuildFile>> {
    let mut files = vec![];
    for f in ["Cargo.toml", "Cargo.lock"] {
        files.push(read_file(root, Path::new(f))?);
    }
    for d in ["crates", "app/src-tauri"] {
        walk(root, Path::new(d), &mut files)?;
    }
    if files.len() < 3 {
        bail!("no Rust sources under {}", root.display());
    }
    Ok(files)
}

fn skipped(name: &str) -> bool {
    name.starts_with("target") || name == "node_modules" || name == ".DS_Store" || name == ".git"
}

fn walk(root: &Path, rel: &Path, out: &mut Vec<BuildFile>) -> Result<()> {
    let dir = root.join(rel);
    let mut entries = std::fs::read_dir(&dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let name = e.file_name();
        let Some(name) = name.to_str() else { continue };
        if skipped(name) {
            continue;
        }
        let ty = e.file_type()?;
        let path = rel.join(name);
        if ty.is_dir() {
            walk(root, &path, out)?;
        } else if ty.is_file() {
            out.push(read_file(root, &path)?);
        }
    }
    Ok(())
}

fn read_file(root: &Path, rel: &Path) -> Result<BuildFile> {
    let full = root.join(rel);
    let data = std::fs::read(&full).with_context(|| format!("reading {}", full.display()))?;
    let path = rel
        .to_str()
        .ok_or_else(|| anyhow!("{} is not UTF-8", rel.display()))?
        .to_string();
    Ok(BuildFile {
        path,
        mode: 0o644,
        data,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    static SET: &[Arch] = &[
        Arch {
            arch: "amd64",
            proxy: b"proxy-x86",
            relay: b"relay-x86",
        },
        Arch {
            arch: "arm64",
            proxy: b"proxy-arm",
            relay: b"relay-arm",
        },
    ];

    #[test]
    fn binaries_make_a_scratch_image_for_the_engine_arch() {
        let h = HelperImage::from_binaries(SET);
        assert!(!h.compiles());
        let version = env!("CARGO_PKG_VERSION");
        assert!(h.tag.starts_with(&format!("fortling-proxy:{version}-")));
        assert_eq!(h.tag.len(), format!("fortling-proxy:{version}-").len() + 12);
        let r = h.request(Some("arm64")).unwrap();
        assert_eq!(r.tag, h.tag);
        assert!(r.dockerfile.starts_with("FROM scratch\n"));
        assert!(r.dockerfile.contains("USER 65532:65532"));
        let names: Vec<_> = r.files.iter().map(|f| (f.path.as_str(), f.mode)).collect();
        assert_eq!(
            names,
            [("fortling-proxy", 0o755), ("fortling-relay", 0o755)]
        );
        assert_eq!(r.files[0].data, b"proxy-arm");
        assert_eq!(
            r.labels.get(LABEL_HELPER).map(String::as_str),
            Some(version)
        );
    }

    #[test]
    fn binaries_refuse_an_unknown_or_missing_arch() {
        static ONE: &[Arch] = &[Arch {
            arch: "amd64",
            proxy: b"p",
            relay: b"r",
        }];
        let h = HelperImage::from_binaries(ONE);
        let e = h.request(Some("arm64")).unwrap_err().to_string();
        assert!(e.contains("amd64 only") && e.contains("arm64"), "{e}");
        assert!(h.request(None).is_err());
    }

    #[test]
    fn the_tag_changes_with_the_binaries() {
        static OTHER: &[Arch] = &[Arch {
            arch: "amd64",
            proxy: b"proxy-x86 v2",
            relay: b"relay-x86",
        }];
        assert_ne!(
            HelperImage::from_binaries(SET).tag,
            HelperImage::from_binaries(OTHER).tag
        );
    }

    #[test]
    fn classic_dockerfile_drops_cache_mounts_only() {
        let text = "FROM x AS build\nRUN --mount=type=cache,target=/a \\\n    --mount=type=cache,target=/b \\\n    cargo build \\\n && cp a b\nRUN --mount=type=cache,target=/c make\nRUN echo hi\n";
        assert_eq!(
            classic_dockerfile(text),
            "FROM x AS build\nRUN \\\n    cargo build \\\n && cp a b\nRUN make\nRUN echo hi\n"
        );
    }

    #[test]
    fn the_checkout_build_sends_the_repo_dockerfile_and_rust_sources() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let h = HelperImage::from_checkout(root.clone());
        assert!(h.compiles());
        assert_eq!(
            h.tag,
            format!("fortling-proxy:{}", env!("CARGO_PKG_VERSION"))
        );
        let r = h.request(None).unwrap();
        assert!(
            !r.dockerfile.contains("--mount=type=cache,"),
            "{}",
            r.dockerfile
        );
        assert!(r.dockerfile.contains("FROM scratch"));
        let paths: Vec<&str> = r.files.iter().map(|f| f.path.as_str()).collect();
        for want in [
            "Cargo.toml",
            "Cargo.lock",
            "crates/proxy/Cargo.toml",
            "crates/proxy/src/main.rs",
            "crates/relay/Cargo.toml",
            "app/src-tauri/Cargo.toml",
        ] {
            assert!(paths.contains(&want), "missing {want}");
        }
        assert!(
            paths.iter().all(|p| !p
                .split('/')
                .any(|c| c.starts_with("target") || c == "node_modules")),
            "build output sent"
        );
    }
}
