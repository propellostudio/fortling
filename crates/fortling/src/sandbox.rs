//! Turn a resolved `agent.yaml` into a runtime-neutral [`SandboxSpec`].
//!
//! This is where the "only the workspace is mounted" guarantee is enforced:
//! every host path is canonicalized (so symlinks cannot smuggle in other
//! locations), checked against a deny list, and given an explicit target.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use fortling_driver::{
    Isolation, LABEL_SESSION, LABEL_SPEC_DIGEST, Mount, NetworkSpec, ProxySpec, Resources,
    SandboxSpec, Tmpfs, VolumeMount,
};
use fortling_spec::ResolvedSpec;
use fortling_spec::model::Isolation as SpecIsolation;

use crate::egress::{BUNDLE_TARGET, CA_TARGET};
use crate::user_files;
use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};

pub const WORKSPACE: &str = "/workspace";
pub const HOME: &str = "/home/agent";
pub const READONLY_ROOT: &str = "/mnt/ro";
pub const LABEL_SPEC_PATH: &str = "dev.fortling.spec-path";
const PIDS_LIMIT: u32 = 4096;
const SCRATCH_BYTES: u64 = 1 << 30;

/// Per-repo package caches (one volume, kept across sessions of the repo).
pub const CACHE: &str = "/var/cache/fortling";

/// Where package managers keep their caches, all inside [`CACHE`].
const CACHE_ENV: [(&str, &str); 5] = [
    ("npm_config_cache", "/var/cache/fortling/npm"),
    ("PIP_CACHE_DIR", "/var/cache/fortling/pip"),
    ("GOMODCACHE", "/var/cache/fortling/go/mod"),
    ("GOCACHE", "/var/cache/fortling/go/build"),
    ("YARN_CACHE_FOLDER", "/var/cache/fortling/yarn"),
];

/// The per-repo volumes of session `id`: agent home and package caches.
pub fn volumes(id: &str) -> Vec<VolumeMount> {
    vec![
        VolumeMount {
            name: format!("{id}-home"),
            target: HOME.into(),
        },
        VolumeMount {
            name: format!("{id}-cache"),
            target: CACHE.into(),
        },
    ]
}

/// Host identity to run as. Never root: if the daemon runs as root, use 1000.
pub fn sandbox_user() -> String {
    // SAFETY: getuid/getgid cannot fail and have no preconditions.
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    if uid == 0 {
        "1000:1000".into()
    } else {
        format!("{uid}:{gid}")
    }
}

pub struct Desired {
    pub sandbox: SandboxSpec,
    /// Timeout enforced by the daemon.
    pub timeout_secs: u64,
    pub warnings: Vec<String>,
}

/// Inputs that come from the host rather than the spec.
pub struct HostContext {
    pub home: Option<PathBuf>,
    pub user: String,
    /// Isolation tiers the selected driver offers.
    pub available: Vec<Isolation>,
    /// Paths that must never be mounted (e.g. the daemon's own state dir).
    pub extra_denied: Vec<PathBuf>,
    /// fortling's local helper image (port relay), for sandboxes with previews.
    pub helper_image: String,
    /// The session's folder written by [`user_files`], if it has one.
    pub user_files: Option<PathBuf>,
}

/// Whether the spec asks for previews at all.
pub fn wants_previews(spec: &ResolvedSpec) -> bool {
    wants_previews_of(&spec.preview)
}

pub fn wants_previews_of(preview: &fortling_spec::model::Preview) -> bool {
    match &preview.ports {
        fortling_spec::model::PreviewPorts::Auto(_) => true,
        fortling_spec::model::PreviewPorts::List(ports) => !ports.is_empty(),
    }
}

/// How a sandbox with egress or secrets is wired (prepared by the daemon).
#[derive(Debug, Clone)]
pub struct NetPlan {
    pub proxy: ProxySpec,
    /// Secret name → the placeholder the sandbox sees.
    pub placeholders: BTreeMap<String, String>,
    /// Host paths of the trust bundle and the sandbox CA, when secrets exist.
    pub trust: Option<(PathBuf, PathBuf)>,
}

pub fn build(
    session: &str,
    spec_path: &Path,
    spec: &ResolvedSpec,
    host: &HostContext,
    net: Option<&NetPlan>,
    image: &crate::images::Resolved,
) -> Result<Desired> {
    let mut warnings = vec![];
    let spec_path = spec_path
        .canonicalize()
        .with_context(|| format!("resolving {}", spec_path.display()))?;
    let spec_dir = spec_path
        .parent()
        .context("agent.yaml has no parent directory")?;

    // Workspace.
    let workspace = spec_dir
        .join(&spec.workspace.mount)
        .canonicalize()
        .with_context(|| format!("workspace.mount '{}'", spec.workspace.mount))?;
    if !workspace.is_dir() {
        bail!(
            "workspace.mount '{}' is not a directory",
            workspace.display()
        );
    }
    check_allowed(&workspace, host.home.as_deref(), &host.extra_denied)
        .context("workspace.mount")?;
    let mut mounts = vec![Mount {
        host: workspace.clone(),
        target: WORKSPACE.into(),
        readonly: false,
    }];

    // Protected paths inside the workspace: read-only over the rw mount.
    for rel in &spec.workspace.protected {
        match protected_mount(&workspace, rel)? {
            Some(m) => mounts.push(m),
            None => warnings.push(format!(
                "workspace.protected: '{rel}' does not exist, so the agent could create it"
            )),
        }
    }

    // The policy file itself is read-only inside the sandbox (D11).
    if let Ok(rel) = spec_path.strip_prefix(&workspace) {
        mounts.push(Mount {
            host: spec_path.clone(),
            target: format!("{WORKSPACE}/{}", rel.display()),
            readonly: true,
        });
    }

    // Extra read-only host paths.
    let mut used = std::collections::BTreeSet::new();
    if host.user_files.is_some() {
        // Taken by the user's reference files.
        used.insert("user".to_string());
    }
    for p in &spec.workspace.readonly {
        let host_path = expand(p, spec_dir, host.home.as_deref())
            .canonicalize()
            .with_context(|| format!("workspace.readonly '{p}'"))?;
        check_allowed(&host_path, host.home.as_deref(), &host.extra_denied)
            .with_context(|| format!("workspace.readonly '{p}'"))?;
        let base = host_path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or("root".into());
        let mut name = base.clone();
        let mut n = 2;
        while !used.insert(name.clone()) {
            name = format!("{base}-{n}");
            n += 1;
        }
        mounts.push(Mount {
            host: host_path,
            target: format!("{READONLY_ROOT}/{name}"),
            readonly: true,
        });
    }

    // fortling's docs and the user's own files (D80). The reference folder is
    // mounted even when empty, so adding a file does not recreate the sandbox.
    if let Some(dir) = &host.user_files {
        let mut add = |from: &str, target: &str| {
            mounts.push(Mount {
                host: dir.join(from),
                target: target.into(),
                readonly: true,
            });
        };
        add(user_files::DOCS_DIR, user_files::DOCS);
        add(user_files::FILES_DIR, user_files::REFERENCE);
        if let Some(target) = user_files::target(&spec.agent.name) {
            add(user_files::NOTE, &target);
        }
    }

    // Isolation, degrading only where gVisor cannot exist (macOS hosts).
    let mut isolation = match spec.runtime.isolation {
        SpecIsolation::Container => Isolation::Container,
        SpecIsolation::Gvisor => Isolation::Gvisor,
    };
    if !host.available.contains(&isolation) {
        if isolation == Isolation::Gvisor && cfg!(target_os = "macos") {
            warnings.push(
                "gVisor is not available on macOS: running with container isolation instead. \
                 Use a Linux host with runsc for the stronger tier."
                    .into(),
            );
            isolation = Isolation::Container;
        } else {
            bail!(
                "isolation '{isolation}' is not available from driver '{}'{}",
                spec.runtime.driver,
                if isolation == Isolation::Gvisor {
                    " (install gVisor and register the 'runsc' runtime with Docker)"
                } else {
                    ""
                }
            );
        }
    }

    // Network: none at all unless something is allowed; otherwise only the proxy.
    let network = match net {
        None if crate::egress::needs_proxy(spec) => {
            bail!("internal error: this spec needs an egress proxy plan")
        }
        None => NetworkSpec::None,
        Some(plan) => {
            if let Some((bundle, ca)) = &plan.trust {
                mounts.push(Mount {
                    host: bundle.clone(),
                    target: BUNDLE_TARGET.into(),
                    readonly: true,
                });
                mounts.push(Mount {
                    host: ca.clone(),
                    target: CA_TARGET.into(),
                    readonly: true,
                });
            }
            NetworkSpec::Proxied(plan.proxy.clone())
        }
    };

    let mut env: BTreeMap<String, String> = spec.agent.env.clone().into_iter().collect();
    env.insert("HOME".into(), HOME.into());
    for (k, v) in CACHE_ENV {
        env.insert(k.into(), v.into());
    }
    env.insert("FORTLING_SESSION".into(), session.into());
    if let Some(plan) = net {
        // Placeholders only: the real values never enter the sandbox.
        for name in spec.secrets.keys() {
            let p = plan
                .placeholders
                .get(name)
                .with_context(|| format!("no placeholder for secret {name}"))?;
            env.insert(name.clone(), p.clone());
        }
        if plan.trust.is_some() {
            env.insert("NODE_EXTRA_CA_CERTS".into(), CA_TARGET.into());
            for var in [
                "SSL_CERT_FILE",
                "REQUESTS_CA_BUNDLE",
                "CURL_CA_BUNDLE",
                "GIT_SSL_CAINFO",
                "PIP_CERT",
            ] {
                env.insert(var.into(), BUNDLE_TARGET.into());
            }
        }
    }

    if fortling_spec::auth::github_active(spec) {
        github_env(&mut env)?;
    }

    let mut sandbox = SandboxSpec {
        helper_image: wants_previews(spec).then(|| host.helper_image.clone()),
        name: session.into(),
        image: image.image.clone(),
        local_image: image.local,
        isolation,
        resources: Resources {
            cpus: spec.runtime.resources.cpus,
            memory_bytes: spec.runtime.resources.memory_bytes()?,
            pids: PIDS_LIMIT,
        },
        mounts,
        volumes: volumes(session),
        tmpfs: vec![Tmpfs {
            target: "/tmp".into(),
            size_bytes: SCRATCH_BYTES,
        }],
        network,
        env,
        user: host.user.clone(),
        workdir: WORKSPACE.into(),
        hostname: session
            .trim_start_matches("fortling-")
            .chars()
            .take(63)
            .collect(),
        labels: BTreeMap::from([
            (LABEL_SESSION.into(), session.into()),
            (
                LABEL_SPEC_PATH.into(),
                spec_path.to_string_lossy().into_owned(),
            ),
        ]),
    };
    sandbox
        .labels
        .insert(LABEL_SPEC_DIGEST.into(), create_digest(&sandbox));

    Ok(Desired {
        sandbox,
        timeout_secs: spec.runtime.resources.timeout_duration()?.as_secs(),
        warnings,
    })
}

/// Digest of everything that can only change by recreating the sandbox, i.e.
/// the spec minus resources (updated in place) and minus the digest label.
pub fn create_digest(s: &SandboxSpec) -> String {
    let mut s = s.clone();
    s.resources = Resources {
        cpus: 0.0,
        memory_bytes: 0,
        pids: 0,
    };
    s.labels.remove(LABEL_SPEC_DIGEST);
    let json = serde_json::to_vec(&s).expect("spec serializes");
    Sha256::digest(&json)
        .iter()
        .take(16)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Make `git` in the sandbox use the GitHub token through `gh`, and reach
/// GitHub over HTTPS for SSH remotes. Set through the environment because
/// `.git/config` is read-only there. Comes after any `GIT_CONFIG_*` pairs in
/// `agent.env`.
fn github_env(env: &mut BTreeMap<String, String>) -> Result<()> {
    const HELPER: &str = "credential.https://github.com.helper";
    const INSTEAD_OF: &str = "url.https://github.com/.insteadOf";
    let mut n: usize = match env.get("GIT_CONFIG_COUNT") {
        Some(v) => v
            .parse()
            .with_context(|| format!("agent.env GIT_CONFIG_COUNT '{v}' is not a number"))?,
        None => 0,
    };
    for (key, value) in [
        // An empty helper drops any configured before it.
        (HELPER, ""),
        (HELPER, "!gh auth git-credential"),
        (INSTEAD_OF, "git@github.com:"),
        (INSTEAD_OF, "ssh://git@github.com/"),
    ] {
        env.insert(format!("GIT_CONFIG_KEY_{n}"), key.into());
        env.insert(format!("GIT_CONFIG_VALUE_{n}"), value.into());
        n += 1;
    }
    env.insert("GIT_CONFIG_COUNT".into(), n.to_string());
    env.insert("GH_NO_UPDATE_NOTIFIER".into(), "1".into());
    Ok(())
}

fn expand(p: &str, base: &Path, home: Option<&Path>) -> PathBuf {
    if let (Some(rest), Some(home)) = (p.strip_prefix("~/"), home) {
        home.join(rest)
    } else if p == "~" {
        home.map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from(p))
    } else {
        base.join(p)
    }
}

/// Resolve a protected path. `None` if it does not exist (and was not created).
fn protected_mount(workspace: &Path, rel: &str) -> Result<Option<Mount>> {
    let relp = Path::new(rel);
    if relp.is_absolute()
        || relp
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        bail!("workspace.protected: '{rel}' must be a relative path inside the workspace");
    }
    let mut path = workspace.join(relp);
    // Git creates .git/hooks lazily. Create it now, so the agent cannot.
    if !path.exists() && rel == ".git/hooks" && workspace.join(".git").is_dir() {
        std::fs::create_dir(&path).with_context(|| format!("creating {}", path.display()))?;
    }
    if !path.exists() {
        return Ok(None);
    }
    path = path.canonicalize()?;
    let inside = path.strip_prefix(workspace).with_context(|| {
        format!("workspace.protected: '{rel}' resolves outside the workspace (symlink?)")
    })?;
    Ok(Some(Mount {
        host: path.clone(),
        target: format!("{WORKSPACE}/{}", inside.display()),
        readonly: true,
    }))
}

/// Places under the home directory that hold credentials.
pub(crate) const SENSITIVE: &[&str] = &[
    ".ssh",
    ".aws",
    ".gnupg",
    ".kube",
    ".docker",
    ".netrc",
    ".git-credentials",
    ".npmrc",
    ".pypirc",
    ".config/gcloud",
    ".config/gh",
    ".azure",
    "Library/Keychains",
    ".local/share/keyrings",
    ".password-store",
    ".claude",
    ".codex",
    ".gemini",
];

/// Refuse host paths that would expose credentials or the whole machine.
pub(crate) fn check_allowed(path: &Path, home: Option<&Path>, denied: &[PathBuf]) -> Result<()> {
    if path == Path::new("/") {
        bail!("refusing to mount the host root");
    }
    for d in denied {
        if path.starts_with(d) || d.starts_with(path) {
            bail!(
                "refusing to mount {}: it contains fortling's own state",
                path.display()
            );
        }
    }
    let Some(home) = home else {
        return Ok(());
    };
    if home.starts_with(path) {
        bail!(
            "refusing to mount {}: it is your home directory or contains it",
            path.display()
        );
    }
    for s in SENSITIVE {
        let sensitive = home.join(s);
        if path.starts_with(&sensitive) || sensitive.starts_with(path) && path != home {
            bail!(
                "refusing to mount {}: it is or contains ~/{s}, which holds credentials",
                path.display()
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::fs;

    struct Repo {
        _tmp: tempfile::TempDir,
        root: PathBuf,
        home: PathBuf,
    }

    fn repo(yaml: &str) -> Repo {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let home = base.join("home");
        let root = home.join("src/app");
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::write(root.join(".git/config"), "[core]\n").unwrap();
        fs::write(root.join("agent.yaml"), yaml).unwrap();
        Repo {
            _tmp: tmp,
            root,
            home,
        }
    }

    fn host(r: &Repo) -> HostContext {
        HostContext {
            helper_image: "fortling-proxy:test".into(),
            home: Some(r.home.clone()),
            user: "1000:1000".into(),
            available: vec![Isolation::Container],
            extra_denied: vec![],
            user_files: None,
        }
    }

    fn build_yaml(r: &Repo, h: &HostContext) -> Result<Desired> {
        build_net(r, h, None)
    }

    fn build_net(r: &Repo, h: &HostContext, net: Option<&NetPlan>) -> Result<Desired> {
        let text = fs::read_to_string(r.root.join("agent.yaml")).unwrap();
        let (_, spec, _) = fortling_spec::resolve(&text, None).unwrap();
        build(
            "fortling-app-1234",
            &r.root.join("agent.yaml"),
            &spec,
            h,
            net,
            &crate::images::Resolved {
                image: "fortling-test-image:1".into(),
                local: true,
                key: crate::images::key(&spec, fortling_spec::catalog::builtin()),
                agent_version: None,
            },
        )
    }

    fn targets(d: &Desired) -> Vec<(String, bool)> {
        d.sandbox
            .mounts
            .iter()
            .map(|m| (m.target.clone(), m.readonly))
            .collect()
    }

    #[test]
    fn only_workspace_plus_readonly_overlays() {
        let r = repo("version: 1\n");
        let d = build_yaml(&r, &host(&r)).unwrap();
        assert_eq!(
            targets(&d),
            vec![
                ("/workspace".into(), false),
                ("/workspace/.git/hooks".into(), true),
                ("/workspace/.git/config".into(), true),
                ("/workspace/agent.yaml".into(), true),
            ]
        );
        assert!(
            r.root.join(".git/hooks").is_dir(),
            "hooks dir created so the agent cannot"
        );
        assert_eq!(d.sandbox.network, NetworkSpec::None);
        assert_eq!(d.sandbox.env["HOME"], "/home/agent");
        assert_eq!(d.timeout_secs, 4 * 3600);
        assert!(d.sandbox.mounts.iter().all(|m| m.host.starts_with(&r.root)));
    }

    #[test]
    fn protected_symlink_escape_is_refused() {
        let r = repo("version: 1\nworkspace: { protected: [.envrc] }\n");
        std::os::unix::fs::symlink(r.home.join("secret"), r.root.join(".envrc")).unwrap();
        fs::write(r.home.join("secret"), "x").unwrap();
        let err = build_yaml(&r, &host(&r)).err().unwrap();
        assert!(
            format!("{err:#}").contains("outside the workspace"),
            "{err:#}"
        );
    }

    #[test]
    fn protected_path_must_be_relative() {
        for bad in ["/etc", "../x", "a/../../x"] {
            let r = repo(&format!(
                "version: 1\nworkspace: {{ protected: ['{bad}'] }}\n"
            ));
            assert!(build_yaml(&r, &host(&r)).is_err(), "{bad}");
        }
    }

    #[test]
    fn readonly_mounts_are_refused_for_credentials_and_home() {
        for p in ["~", "~/.ssh", "~/.aws/credentials", "/", "../.."] {
            let r = repo(&format!("version: 1\nworkspace: {{ readonly: ['{p}'] }}\n"));
            fs::create_dir_all(r.home.join(".ssh")).unwrap();
            fs::create_dir_all(r.home.join(".aws")).unwrap();
            fs::write(r.home.join(".aws/credentials"), "x").unwrap();
            let err = build_yaml(&r, &host(&r));
            assert!(err.is_err(), "{p} should be refused");
        }
    }

    #[test]
    fn readonly_mounts_go_under_mnt_ro_and_dedupe() {
        let r = repo("version: 1\nworkspace: { readonly: [~/data/a/lib, ~/data/b/lib] }\n");
        fs::create_dir_all(r.home.join("data/a/lib")).unwrap();
        fs::create_dir_all(r.home.join("data/b/lib")).unwrap();
        let d = build_yaml(&r, &host(&r)).unwrap();
        let t = targets(&d);
        assert!(t.contains(&("/mnt/ro/lib".into(), true)));
        assert!(t.contains(&("/mnt/ro/lib-2".into(), true)));
    }

    #[test]
    fn user_files_are_mounted_read_only() {
        let r = repo("version: 1\nagent: { name: claude-code }\n");
        let mut h = host(&r);
        h.user_files = Some(r.home.join("state/user"));
        let t = targets(&build_yaml(&r, &h).unwrap());
        for target in [
            "/usr/share/fortling",
            "/mnt/ro/user",
            "/etc/claude-code/CLAUDE.md",
        ] {
            assert!(t.contains(&(target.into(), true)), "{target}: {t:?}");
        }
    }

    #[test]
    fn a_custom_agent_gets_no_instructions_mount() {
        let r = repo("version: 1\nagent: { name: custom, command: [sh] }\n");
        let mut h = host(&r);
        h.user_files = Some(r.home.join("state/user"));
        let d = build_yaml(&r, &h).unwrap();
        assert!(
            d.sandbox
                .mounts
                .iter()
                .all(|m| !m.host.ends_with("instructions.md"))
        );
        assert!(targets(&d).contains(&("/mnt/ro/user".into(), true)));
    }

    #[test]
    fn a_readonly_folder_named_user_is_renamed() {
        let r = repo("version: 1\nworkspace: { readonly: [~/data/user] }\n");
        fs::create_dir_all(r.home.join("data/user")).unwrap();
        let mut h = host(&r);
        h.user_files = Some(r.home.join("state/user"));
        let t = targets(&build_yaml(&r, &h).unwrap());
        assert!(t.contains(&("/mnt/ro/user-2".into(), true)), "{t:?}");
    }

    #[test]
    fn workspace_cannot_be_home_or_contain_state() {
        let r = repo("version: 1\nworkspace: { mount: ../.. }\n");
        assert!(build_yaml(&r, &host(&r)).is_err());
        let r = repo("version: 1\n");
        let mut h = host(&r);
        h.extra_denied = vec![r.root.join("state")];
        fs::create_dir_all(r.root.join("state")).unwrap();
        assert!(build_yaml(&r, &h).is_err());
    }

    #[test]
    fn gvisor_unavailable_errors_on_linux() {
        let r = repo("version: 1\npreset: strict\n");
        let res = build_yaml(&r, &host(&r));
        if cfg!(target_os = "macos") {
            let d = res.unwrap();
            assert_eq!(d.sandbox.isolation, Isolation::Container);
            assert!(d.warnings.iter().any(|w| w.contains("gVisor")));
        } else {
            assert!(format!("{:#}", res.err().unwrap()).contains("runsc"));
        }
        let mut h = host(&r);
        h.available.push(Isolation::Gvisor);
        assert_eq!(
            build_yaml(&r, &h).unwrap().sandbox.isolation,
            Isolation::Gvisor
        );
    }

    #[test]
    fn digest_ignores_resources_but_not_mounts() {
        let r = repo("version: 1\n");
        let a = build_yaml(&r, &host(&r)).unwrap().sandbox;
        let mut b = a.clone();
        b.resources.cpus = 8.0;
        assert_eq!(create_digest(&a), create_digest(&b));
        b.mounts.pop();
        assert_ne!(create_digest(&a), create_digest(&b));
    }

    #[test]
    fn git_is_set_up_after_the_repos_own_config() {
        let mut env = BTreeMap::from([
            ("GIT_CONFIG_COUNT".to_string(), "1".to_string()),
            ("GIT_CONFIG_KEY_0".to_string(), "user.name".to_string()),
            ("GIT_CONFIG_VALUE_0".to_string(), "x".to_string()),
        ]);
        github_env(&mut env).unwrap();
        assert_eq!(env["GIT_CONFIG_COUNT"], "5");
        assert_eq!(env["GIT_CONFIG_KEY_0"], "user.name");
        assert_eq!(env["GIT_CONFIG_VALUE_2"], "!gh auth git-credential");
        env.insert("GIT_CONFIG_COUNT".into(), "many".into());
        assert!(github_env(&mut env).is_err());
    }

    #[test]
    fn nothing_allowed_means_no_network_at_all() {
        let r = repo("version: 1\n");
        let d = build_yaml(&r, &host(&r)).unwrap();
        assert_eq!(d.sandbox.network, NetworkSpec::None);
    }

    #[test]
    fn egress_or_secrets_need_the_proxy_and_get_only_placeholders() {
        let r = repo(
            "version: 1\nnetwork: { egress: { allow: [a.com] } }\nsecrets: { K: { from: 'env://K', hosts: [a.com] } }\n",
        );
        assert!(
            build_yaml(&r, &host(&r)).is_err(),
            "no plan → refuse, never an open network"
        );
        let plan = NetPlan {
            proxy: ProxySpec {
                image: "fortling-proxy:test".into(),
                scratch_dir: "/state/net".into(),
            },
            placeholders: BTreeMap::from([("K".into(), "agp_placeholder_abc".into())]),
            trust: Some(("/state/ca-bundle.pem".into(), "/state/ca.pem".into())),
        };
        let d = build_net(&r, &host(&r), Some(&plan)).unwrap();
        assert!(matches!(d.sandbox.network, NetworkSpec::Proxied(_)));
        assert_eq!(d.sandbox.env["K"], "agp_placeholder_abc");
        assert_eq!(d.sandbox.env["NODE_EXTRA_CA_CERTS"], CA_TARGET);
        let t = targets(&d);
        assert!(t.contains(&(BUNDLE_TARGET.to_string(), true)), "{t:?}");
        assert!(t.contains(&(CA_TARGET.to_string(), true)), "{t:?}");
        // A different placeholder (or a new secret) recreates; an allow-list edit does not.
        let mut p2 = plan.clone();
        p2.placeholders
            .insert("K".into(), "agp_placeholder_other".into());
        let d2 = build_net(&r, &host(&r), Some(&p2)).unwrap();
        assert_ne!(create_digest(&d.sandbox), create_digest(&d2.sandbox));
    }
}
