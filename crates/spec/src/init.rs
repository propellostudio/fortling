//! Repo inspection and the starter `agent.yaml` written by `fortling init`.
//!
//! The starter is rendered from a template rather than serialized, so it carries
//! explanatory comments. It is validated before being written.

use std::fs;
use std::path::Path;

use serde_json::{Value, json};

use crate::Error;
use crate::catalog::Agent;
use crate::settings::scalar_text;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stack {
    Node,
    Python,
    Go,
}

impl Stack {
    pub const ALL: [Stack; 3] = [Stack::Node, Stack::Python, Stack::Go];

    pub fn image(self) -> &'static str {
        match self {
            Stack::Node => "base/node-24",
            Stack::Python => "base/python-3.13",
            Stack::Go => "base/go-1.25",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Stack::Node => "Node.js",
            Stack::Python => "Python",
            Stack::Go => "Go",
        }
    }
}

/// What `init` learned about the repo.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Detection {
    /// Detected stacks, primary first.
    pub stacks: Vec<Stack>,
    /// The file each stack was recognised by, in the order of `stacks`.
    pub markers: Vec<&'static str>,
    /// Frameworks worth mentioning (e.g. "Next.js", "Vite").
    pub frameworks: Vec<String>,
    /// Package registries the detected tooling needs.
    pub registries: Vec<String>,
    /// `owner/name`, when the `origin` remote is on github.com.
    pub github: Option<String>,
}

impl Detection {
    /// The file `stack` was recognised by, if it was.
    pub fn marker(&self, stack: Stack) -> Option<&'static str> {
        let i = self.stacks.iter().position(|s| *s == stack)?;
        self.markers.get(i).copied()
    }

    /// The detected stacks and frameworks by name, primary first.
    pub fn labels(&self) -> Vec<String> {
        let stacks = self.stacks.iter().map(|s| s.label().to_string());
        stacks.chain(self.frameworks.iter().cloned()).collect()
    }
}

/// What the person decides about the starter besides the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choices {
    /// Preset name ([`crate::presets::NAMES`]).
    pub preset: String,
    /// `runtime.image`: a catalog image or any image reference.
    pub image: String,
    /// `network.egress.allow`.
    pub allow: Vec<String>,
    /// Name the detected repository under `github:`.
    pub github: bool,
}

impl Choices {
    /// What detection suggests: the standard preset, the primary stack's image
    /// and the registries its tooling needs.
    pub fn detected(d: &Detection) -> Self {
        Self {
            preset: crate::presets::DEFAULT.into(),
            image: d.stacks.first().unwrap_or(&Stack::Node).image().into(),
            allow: d.registries.clone(),
            github: false,
        }
    }

    /// Normalized (hosts lowercase, no duplicates), or what is wrong with them.
    pub fn checked(&self) -> Result<Self, Error> {
        if !crate::presets::NAMES.contains(&self.preset.as_str()) {
            return Err(Error::Choice(format!(
                "unknown preset '{}' (use {})",
                self.preset,
                crate::presets::NAMES.join(", ")
            )));
        }
        let image = self.image.trim();
        if !image.starts_with(|c: char| c.is_ascii_alphanumeric())
            || !image
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-/:@".contains(c))
        {
            return Err(Error::Choice(format!(
                "'{image}' is not an image name (e.g. base/node-24 or ghcr.io/me/dev:1)"
            )));
        }
        let mut allow = vec![];
        for h in &self.allow {
            let h = h.trim();
            let host = h.strip_suffix('.').unwrap_or(h).to_ascii_lowercase();
            // The schema's own rule for hosts.
            let probe = json!({"version": 1, "network": {"egress": {"allow": [host]}}});
            if crate::load::validate_value(&probe).is_err() {
                return Err(Error::Choice(format!(
                    "'{h}' is not a host name (use example.com, or *.example.com for its subdomains)"
                )));
            }
            push_unique(&mut allow, &host);
        }
        Ok(Self {
            preset: self.preset.clone(),
            image: image.into(),
            allow,
            github: self.github,
        })
    }
}

fn exists(dir: &Path, name: &str) -> bool {
    dir.join(name).exists()
}

fn push_unique(v: &mut Vec<String>, s: &str) {
    if !v.iter().any(|x| x == s) {
        v.push(s.to_string());
    }
}

/// `owner/name` if `url` is a github.com remote.
fn github_repository(url: &str) -> Option<String> {
    let path = if let Some(p) = url.strip_prefix("git@github.com:") {
        p
    } else {
        let rest = url
            .strip_prefix("https://")
            .or_else(|| url.strip_prefix("ssh://"))?;
        let (authority, path) = rest.split_once('/')?;
        // Anything before '@' is a user name (or a token, which is dropped).
        let host = authority.rsplit('@').next()?;
        if !host.eq_ignore_ascii_case("github.com") {
            return None;
        }
        path
    };
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    crate::model::valid_repository(path).then(|| path.to_string())
}

/// The github.com repository of the `origin` remote in `.git/config`.
fn github_origin(dir: &Path) -> Option<String> {
    let config = fs::read_to_string(dir.join(".git/config")).ok()?;
    let mut origin = false;
    for line in config.lines().map(str::trim) {
        if line.starts_with('[') {
            origin = line == r#"[remote "origin"]"#;
        } else if origin
            && let Some((key, value)) = line.split_once('=')
            && key.trim() == "url"
        {
            return github_repository(value.trim());
        }
    }
    None
}

/// Inspect a repo directory (top level only; monorepo sub-packages are not walked).
pub fn detect(dir: &Path) -> Detection {
    let mut d = Detection::default();

    if exists(dir, "package.json") {
        d.stacks.push(Stack::Node);
        d.markers.push("package.json");
        push_unique(&mut d.registries, "registry.npmjs.org");
        if exists(dir, "yarn.lock") || exists(dir, ".yarnrc.yml") {
            push_unique(&mut d.registries, "registry.yarnpkg.com");
            push_unique(&mut d.registries, "repo.yarnpkg.com");
        }
        let pkg: Value = fs::read_to_string(dir.join("package.json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(Value::Null);
        let has_dep = |name: &str| {
            ["dependencies", "devDependencies"]
                .iter()
                .any(|k| pkg[k].get(name).is_some())
        };
        for (dep, label) in [
            ("next", "Next.js"),
            ("vite", "Vite"),
            ("@remix-run/dev", "Remix"),
            ("astro", "Astro"),
            ("@sveltejs/kit", "SvelteKit"),
            ("nuxt", "Nuxt"),
        ] {
            if has_dep(dep) {
                d.frameworks.push(label.to_string());
            }
        }
    }

    if let Some(marker) = [
        "pyproject.toml",
        "requirements.txt",
        "setup.py",
        "Pipfile",
        "uv.lock",
    ]
    .into_iter()
    .find(|f| exists(dir, f))
    {
        d.stacks.push(Stack::Python);
        d.markers.push(marker);
        push_unique(&mut d.registries, "pypi.org");
        push_unique(&mut d.registries, "files.pythonhosted.org");
    }

    if exists(dir, "go.mod") {
        d.stacks.push(Stack::Go);
        d.markers.push("go.mod");
        push_unique(&mut d.registries, "proxy.golang.org");
        push_unique(&mut d.registries, "sum.golang.org");
    }

    d.github = github_origin(dir);
    d
}

/// Render the starter `agent.yaml` for agent `name`, as the catalog describes
/// it, with `choices`. Fails only if a choice is not usable.
pub fn render(
    d: &Detection,
    name: &str,
    agent: &Agent,
    choices: &Choices,
) -> Result<String, Error> {
    let choices = choices.checked()?;
    let image = &choices.image;
    let scalar = |s: &str| scalar_text(&Value::String(s.into())).expect("a string is a scalar");

    let labels = d.labels();
    let detected = if !labels.is_empty() {
        labels.join(", ")
    } else if image == Stack::Node.image() {
        "nothing specific (defaulting to the Node image, which every agent CLI runs on)".into()
    } else {
        "nothing specific".into()
    };
    // Stacks a catalog image leaves out. What another image has is not known.
    let others: Vec<&str> = d
        .stacks
        .iter()
        .filter(|s| s.image() != image)
        .map(|s| s.label())
        .collect();
    let other_stacks = if !others.is_empty() && Stack::ALL.iter().any(|s| s.image() == image) {
        format!(
            "\n  # Also detected: {}. The image covers one stack only;\n  # add toolchains in a custom image if you need them.",
            others.join(", ")
        )
    } else {
        String::new()
    };

    let allow = if choices.allow.is_empty() {
        " []\n".to_string()
    } else {
        let items: String = choices
            .allow
            .iter()
            .map(|h| format!("      - {}\n", scalar(h)))
            .collect();
        format!("\n{items}")
    };

    // The commented-out lines show the chosen preset's own values.
    let preset = crate::presets::load(&choices.preset).expect("checked");
    let runtime = &preset["runtime"];
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let isolation = text(&runtime["isolation"]);
    let resources = format!(
        "{{ cpus: {}, memory: {}, timeout: {} }}",
        runtime["resources"]["cpus"],
        text(&runtime["resources"]["memory"]),
        text(&runtime["resources"]["timeout"]),
    );
    let egress = if preset["network"]["egress"]["default"] == "allow" {
        "# default: allow    # the preset allows every host; the list below matters only with deny"
    } else {
        "# default: deny     # the preset blocks everything not allowed below"
    };

    let mut env: Vec<(&str, &str)> = agent
        .env
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    if d.frameworks.iter().any(|f| f == "Next.js") {
        env.push(("NEXT_TELEMETRY_DISABLED", "1"));
    }
    let env = if env.is_empty() {
        String::new()
    } else {
        let lines: String = env
            .iter()
            .map(|(k, v)| format!("    {k}: \"{v}\"\n"))
            .collect();
        format!("  env:\n{lines}")
    };

    let github = match &d.github {
        Some(r) if choices.github => format!(
            "\n# Lets the agent push and open pull requests, with the token each person\n# connects for it (kept in their keychain, never in this file).\ngithub:\n  repository: {}\n",
            scalar(r)
        ),
        _ => String::new(),
    };

    Ok(format!(
        r#"# agent.yaml: how to run an AI coding agent on this repo, in a sandbox.
# Generated by `fortling init`. Detected: {detected}.
# Schema: schema/agent.schema.json. Merge order: preset, then this file, then --profile.
# Lists replace earlier layers; use a trailing '+' (e.g. allow+) to append instead.
version: 1
preset: {preset_name:<8}        # strict | standard | open

agent:
  name: {name}
  command: {command}
{env}
# Lines commented out below show what the preset sets. Uncomment one to pin
# it here; anything you leave commented follows the preset.
runtime:
  # driver: docker
  # isolation: {isolation}  # standard: container; strict: gvisor (Linux only)
  image: {image}{other_stacks}
  # resources: {resources}  # what is not set here follows the preset

workspace:
  # mount: "."          # this repo, read-write at /workspace; nothing else is mounted
  readonly: []          # extra host paths, mounted read-only
  # protected: [.git/hooks, .git/config]  # read-only because the host may run them

network:
  egress:
    {egress}
    # The agent's own API hosts are added by fortling once you sign in
    # (`fortling auth connect {name}`, or Connect in the app). Your credential is
    # per user, not part of this file.
    allow:{allow}
# Secrets this project needs beyond the agent's own sign-in, e.g.
# secrets:
#   NPM_TOKEN:
#     from: keychain://fortling/npm-token   # a reference; the value never enters the sandbox
#     hosts: [registry.npmjs.org]         # the only hosts it is ever sent to

preview:
  ports: auto           # forward ports the agent's dev servers listen on
{github}
profiles:
  local-dev: {{}}
  # ci:
  #   network: {{ egress: {{ allow: [registry.npmjs.org] }} }}
"#,
        command = serde_json::to_string(&agent.command).expect("strings serialize"),
        preset_name = choices.preset,
        image = scalar(image),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (name, body) in files {
            fs::write(dir.path().join(name), body).unwrap();
        }
        dir
    }

    fn agent(name: &str) -> Option<&'static Agent> {
        crate::catalog::builtin().agent(name)
    }

    fn render(d: &Detection, name: &str) -> String {
        render_with(d, name, &Choices::detected(d)).unwrap()
    }

    fn render_with(d: &Detection, name: &str, c: &Choices) -> Result<String, Error> {
        super::render(d, name, agent(name).unwrap(), c)
    }

    fn assert_valid(text: &str) -> crate::ResolvedSpec {
        crate::resolve(text, None)
            .unwrap_or_else(|e| panic!("{e}\n---\n{text}"))
            .1
    }

    #[test]
    fn nextjs_repo() {
        let dir = repo(&[(
            "package.json",
            r#"{"dependencies":{"next":"15.0.0","react":"19.0.0"}}"#,
        )]);
        let d = detect(dir.path());
        assert_eq!(d.stacks, vec![Stack::Node]);
        assert_eq!(d.frameworks, vec!["Next.js"]);
        let text = render(&d, "claude-code");
        let spec = assert_valid(&text);
        assert_eq!(spec.runtime.image, "base/node-24");
        // The agent's own host and credential come from the user's sign-in.
        assert_eq!(spec.network.egress.allow, ["registry.npmjs.org"]);
        assert!(spec.secrets.is_empty());
        assert_eq!(spec.agent.env["NEXT_TELEMETRY_DISABLED"], "1");
        let mut user = crate::auth::UserSettings::default();
        user.auth
            .insert("claude-code".into(), "subscription".into());
        let u = crate::auth::User {
            settings: &user,
            catalog: crate::catalog::builtin(),
        };
        let (_, signed_in, _) = crate::resolve_for(&text, None, Some(u)).unwrap();
        assert_eq!(
            signed_in.network.egress.allow,
            [
                "registry.npmjs.org",
                "api.anthropic.com",
                "platform.claude.com"
            ]
        );
        assert_eq!(
            signed_in.secrets["CLAUDE_CODE_OAUTH_TOKEN"].hosts,
            ["api.anthropic.com"]
        );
        assert!(text.contains("Detected: Node.js, Next.js."));
    }

    #[test]
    fn python_and_go_repos() {
        let py = detect(repo(&[("pyproject.toml", "[project]\nname='x'\n")]).path());
        let spec = assert_valid(&render(&py, "codex"));
        assert_eq!(spec.runtime.image, "base/python-3.13");
        assert!(
            spec.network
                .egress
                .allow
                .contains(&"files.pythonhosted.org".to_string())
        );
        assert_eq!(spec.agent.command, ["codex"]);

        let go = detect(repo(&[("go.mod", "module x\n\ngo 1.25\n")]).path());
        let spec = assert_valid(&render(&go, "gemini-cli"));
        assert_eq!(spec.runtime.image, "base/go-1.25");
        assert!(spec.agent.env.is_empty());
    }

    #[test]
    fn an_empty_repo_renders_an_empty_allow_list() {
        let spec = assert_valid(&render(&Detection::default(), "codex"));
        assert!(spec.network.egress.allow.is_empty());
    }

    #[test]
    fn polyglot_and_empty() {
        let both = detect(
            repo(&[
                ("package.json", "{}"),
                ("go.mod", "module x\n"),
                ("yarn.lock", ""),
            ])
            .path(),
        );
        assert_eq!(both.stacks, vec![Stack::Node, Stack::Go]);
        let text = render(&both, "opencode");
        assert!(text.contains("Also detected: Go"));
        let spec = assert_valid(&text);
        assert!(
            spec.network
                .egress
                .allow
                .contains(&"proxy.golang.org".to_string())
        );
        assert!(
            spec.network
                .egress
                .allow
                .contains(&"registry.yarnpkg.com".to_string())
        );

        let empty = detect(repo(&[]).path());
        assert!(empty.stacks.is_empty());
        assert_eq!(
            assert_valid(&render(&empty, "claude-code")).runtime.image,
            "base/node-24"
        );
    }

    #[test]
    fn malformed_package_json_still_detects_node() {
        let d = detect(repo(&[("package.json", "{ not json")]).path());
        assert_eq!(d.stacks, vec![Stack::Node]);
        assert!(d.frameworks.is_empty());
    }

    #[test]
    fn switching_preset_takes_effect() {
        let text = render(&Detection::default(), "claude-code");
        let strict = text.replace("preset: standard", "preset: strict");
        let (r, spec, warnings) = crate::resolve(&strict, None).unwrap();
        assert_eq!(spec.runtime.isolation, crate::model::Isolation::Gvisor);
        assert_eq!(spec.runtime.resources.timeout, "2h");
        assert_eq!(
            r.origin("/runtime/isolation").unwrap().layer,
            crate::Layer::Preset("strict".into())
        );
        assert!(warnings.is_empty(), "{warnings:?}");
        let open = text.replace("preset: standard", "preset: open");
        let (_, spec, _) = crate::resolve(&open, None).unwrap();
        assert_eq!(
            spec.network.egress.default,
            crate::model::EgressDefault::Allow
        );
    }

    #[test]
    fn every_agent_renders_valid() {
        for (name, a) in &crate::catalog::builtin().agents {
            let d = Detection::default();
            let text = super::render(&d, name, a, &Choices::detected(&d)).unwrap();
            let spec = assert_valid(&text);
            assert_eq!(&spec.agent.name, name);
            assert_eq!(spec.agent.command, a.command);
        }
    }

    #[test]
    fn choices_are_what_the_file_says() {
        let d = detect(repo(&[("package.json", "{}"), ("go.mod", "module x\n")]).path());
        assert_eq!(d.marker(Stack::Go), Some("go.mod"));
        assert_eq!(d.marker(Stack::Python), None);
        let c = Choices {
            preset: "strict".into(),
            image: "base/go-1.25".into(),
            allow: ["GitHub.com.", " *.example.com", "github.com", "123"]
                .map(String::from)
                .to_vec(),
            github: false,
        };
        let text = render_with(&d, "codex", &c).unwrap();
        let (r, spec, warnings) = crate::resolve(&text, None).unwrap();
        assert_eq!(r.preset, "strict");
        assert_eq!(spec.runtime.image, "base/go-1.25");
        assert_eq!(
            spec.network.egress.allow,
            ["github.com", "*.example.com", "123"]
        );
        assert!(text.contains("# Also detected: Node.js."), "{text}");
        assert!(warnings.is_empty(), "{warnings:?}");

        // Another image: no claim about what it covers.
        let c = Choices {
            image: "ghcr.io/me/dev:1".into(),
            ..Choices::detected(&d)
        };
        let text = render_with(&d, "codex", &c).unwrap();
        assert_eq!(assert_valid(&text).runtime.image, "ghcr.io/me/dev:1");
        assert!(!text.contains("Also detected"), "{text}");
    }

    #[test]
    fn github_is_named_only_when_chosen() {
        for url in [
            "https://github.com/octo/demo.git",
            "https://user@github.com/octo/demo",
            "git@github.com:octo/demo.git",
            "ssh://git@github.com/octo/demo",
        ] {
            assert_eq!(
                github_repository(url).as_deref(),
                Some("octo/demo"),
                "{url}"
            );
        }
        for url in [
            "https://gitlab.com/octo/demo",
            "https://github.com.evil.example/octo/demo",
            "https://github.com/octo/demo/extra",
            "../demo",
        ] {
            assert_eq!(github_repository(url), None, "{url}");
        }
        let dir = repo(&[]);
        fs::create_dir(dir.path().join(".git")).unwrap();
        fs::write(
            dir.path().join(".git/config"),
            "[remote \"origin\"]\n\turl = git@github.com:octo/demo.git\n",
        )
        .unwrap();
        let d = detect(dir.path());
        assert!(assert_valid(&render(&d, "claude-code")).github.is_unset());
        let c = Choices {
            github: true,
            ..Choices::detected(&d)
        };
        let spec = assert_valid(&render_with(&d, "claude-code", &c).unwrap());
        assert_eq!(spec.github.repository.as_deref(), Some("octo/demo"));
    }

    #[test]
    fn unusable_choices_are_refused() {
        let d = Detection::default();
        let with = |f: &dyn Fn(&mut Choices)| {
            let mut c = Choices::detected(&d);
            f(&mut c);
            render_with(&d, "codex", &c).unwrap_err().to_string()
        };
        assert!(with(&|c| c.preset = "lax".into()).contains("unknown preset 'lax'"));
        for bad in ["", "a b", "x\npreset: open", "-x", "x # y"] {
            let e = with(&|c| c.image = bad.into());
            assert!(e.contains("not an image name"), "{e}");
        }
        for bad in [
            "",
            "*",
            "https://a.com/",
            "a.com\n      - b.com",
            "a.com:443",
        ] {
            let e = with(&|c| c.allow = vec![bad.into()]);
            assert!(e.contains("not a host name"), "{e}");
        }
    }

    /// Commented-out lines say what the preset sets: uncommenting them all
    /// changes nothing.
    #[test]
    fn commented_lines_match_the_preset() {
        for preset in crate::presets::NAMES {
            let d = Detection::default();
            let c = Choices {
                preset: preset.into(),
                ..Choices::detected(&d)
            };
            let text = render_with(&d, "codex", &c).unwrap();
            let mut pinned = text.clone();
            for key in [
                "driver",
                "isolation",
                "resources",
                "mount",
                "protected",
                "default",
            ] {
                let line = format!("# {key}: ");
                assert_eq!(pinned.matches(&line).count(), 1, "{key}\n{text}");
                pinned = pinned.replace(&line, &format!("{key}: "));
            }
            let value = |t: &str| crate::resolve(t, None).unwrap().0.value;
            assert_eq!(value(&pinned), value(&text), "{preset}");
        }
    }
}
