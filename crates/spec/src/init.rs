//! Repo inspection and the starter `agent.yaml` written by `agentd init`.
//!
//! The starter is rendered from a template rather than serialized, so it carries
//! explanatory comments. It is validated before being written.

use std::fs;
use std::path::Path;

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stack {
    Node,
    Python,
    Go,
}

impl Stack {
    pub fn image(self) -> &'static str {
        match self {
            Stack::Node => "base/node-24",
            Stack::Python => "base/python-3.13",
            Stack::Go => "base/go-1.25",
        }
    }

    fn label(self) -> &'static str {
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
    /// Frameworks worth mentioning (e.g. "Next.js", "Vite").
    pub frameworks: Vec<String>,
    /// Package registries the detected tooling needs.
    pub registries: Vec<String>,
}

/// An agent we know how to configure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentProfile {
    pub name: &'static str,
    pub command: &'static str,
    pub api_host: &'static str,
    pub secret_env: &'static str,
    pub keychain: &'static str,
    /// Comment written above the secret: how to obtain and store it.
    pub secret_hint: &'static str,
    /// Plain env vars that keep the agent from phoning home beyond its API.
    pub env: &'static [(&'static str, &'static str)],
}

pub const AGENTS: &[AgentProfile] = &[
    AgentProfile {
        name: "claude-code",
        command: "claude",
        api_host: "api.anthropic.com",
        // Subscription login: a long-lived token from `claude setup-token`, run
        // on the host. The sandbox never logs in interactively.
        secret_env: "CLAUDE_CODE_OAUTH_TOKEN",
        keychain: "keychain://agentd/claude-oauth-token",
        secret_hint: "# Claude subscription: run `claude setup-token` on this machine (not in the\n  # sandbox), then `agentd secrets set keychain://agentd/claude-oauth-token`.\n  # For an API key instead, use ANTHROPIC_API_KEY from keychain://agentd/anthropic-api-key.",
        env: &[("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")],
    },
    AgentProfile {
        name: "codex",
        command: "codex",
        api_host: "api.openai.com",
        secret_env: "OPENAI_API_KEY",
        keychain: "keychain://agentd/openai-api-key",
        secret_hint: "# Store it with `agentd secrets set keychain://agentd/openai-api-key`.",
        env: &[],
    },
    AgentProfile {
        name: "gemini-cli",
        command: "gemini",
        api_host: "generativelanguage.googleapis.com",
        secret_env: "GEMINI_API_KEY",
        keychain: "keychain://agentd/gemini-api-key",
        secret_hint: "# Store it with `agentd secrets set keychain://agentd/gemini-api-key`.",
        env: &[],
    },
    AgentProfile {
        name: "opencode",
        command: "opencode",
        api_host: "api.anthropic.com",
        secret_env: "ANTHROPIC_API_KEY",
        keychain: "keychain://agentd/anthropic-api-key",
        secret_hint: "# Store it with `agentd secrets set keychain://agentd/anthropic-api-key`.",
        env: &[],
    },
];

pub fn agent(name: &str) -> Option<&'static AgentProfile> {
    AGENTS.iter().find(|a| a.name == name)
}

fn exists(dir: &Path, name: &str) -> bool {
    dir.join(name).exists()
}

fn push_unique(v: &mut Vec<String>, s: &str) {
    if !v.iter().any(|x| x == s) {
        v.push(s.to_string());
    }
}

/// Inspect a repo directory (top level only; monorepo sub-packages are not walked).
pub fn detect(dir: &Path) -> Detection {
    let mut d = Detection::default();

    if exists(dir, "package.json") {
        d.stacks.push(Stack::Node);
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

    if [
        "pyproject.toml",
        "requirements.txt",
        "setup.py",
        "Pipfile",
        "uv.lock",
    ]
    .iter()
    .any(|f| exists(dir, f))
    {
        d.stacks.push(Stack::Python);
        push_unique(&mut d.registries, "pypi.org");
        push_unique(&mut d.registries, "files.pythonhosted.org");
    }

    if exists(dir, "go.mod") {
        d.stacks.push(Stack::Go);
        push_unique(&mut d.registries, "proxy.golang.org");
        push_unique(&mut d.registries, "sum.golang.org");
    }

    d
}

/// Render the starter `agent.yaml`.
pub fn render(d: &Detection, agent: &AgentProfile) -> String {
    let primary = d.stacks.first().copied().unwrap_or(Stack::Node);
    let mut detected: Vec<String> = d.stacks.iter().map(|s| s.label().to_string()).collect();
    detected.extend(d.frameworks.iter().cloned());
    let detected = if detected.is_empty() {
        "nothing specific (defaulting to the Node image, which every agent CLI runs on)".to_string()
    } else {
        detected.join(", ")
    };
    let other_stacks = if d.stacks.len() > 1 {
        format!(
            "\n  # Also detected: {}. The image covers the primary stack only;\n  # add toolchains in a custom image if you need them.",
            d.stacks[1..]
                .iter()
                .map(|s| s.label())
                .collect::<Vec<_>>()
                .join(", ")
        )
    } else {
        String::new()
    };

    let mut allow = vec![agent.api_host.to_string()];
    for r in &d.registries {
        push_unique(&mut allow, r);
    }
    let allow = allow
        .iter()
        .map(|h| format!("      - {h}\n"))
        .collect::<String>();

    let mut env: Vec<(&str, &str)> = agent.env.to_vec();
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

    format!(
        r#"# agent.yaml: how to run an AI coding agent on this repo, in a sandbox.
# Generated by `agentd init`. Detected: {detected}.
# Schema: schema/agent.schema.json. Merge order: preset, then this file, then --profile.
# Lists replace earlier layers; use a trailing '+' (e.g. allow+) to append instead.
version: 1
preset: standard        # strict | standard | open

agent:
  name: {name}
  command: ["{command}"]
{env}
# Lines commented out below show what the preset sets. Uncomment one to pin
# it here; anything you leave commented follows the preset.
runtime:
  # driver: docker
  # isolation: container  # standard: container; strict: gvisor (Linux only)
  image: {image}{other_stacks}
  resources: {{ cpus: 2, memory: 4Gi }}  # timeout comes from the preset (standard: 4h)

workspace:
  # mount: "."          # this repo, read-write at /workspace; nothing else is mounted
  readonly: []          # extra host paths, mounted read-only
  # protected: [.git/hooks, .git/config]  # read-only because the host may run them

network:
  egress:
    # default: deny     # the preset blocks everything not allowed below
    allow:
{allow}
secrets:
  {hint}
  {secret}:
    from: {keychain}   # a reference; the value never enters the sandbox
    hosts: [{api_host}]

preview:
  ports: auto           # forward ports the agent's dev servers listen on

profiles:
  local-dev: {{}}
  # ci:
  #   network: {{ egress: {{ allow: [registry.npmjs.org] }} }}
"#,
        name = agent.name,
        command = agent.command,
        image = primary.image(),
        secret = agent.secret_env,
        hint = agent.secret_hint,
        keychain = agent.keychain,
        api_host = agent.api_host,
    )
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
        let text = render(&d, agent("claude-code").unwrap());
        let spec = assert_valid(&text);
        assert_eq!(spec.runtime.image, "base/node-24");
        assert_eq!(
            spec.network.egress.allow,
            ["api.anthropic.com", "registry.npmjs.org"]
        );
        assert_eq!(spec.agent.env["NEXT_TELEMETRY_DISABLED"], "1");
        assert_eq!(
            spec.secrets["CLAUDE_CODE_OAUTH_TOKEN"].hosts,
            ["api.anthropic.com"]
        );
        assert!(text.contains("Detected: Node.js, Next.js."));
    }

    #[test]
    fn python_and_go_repos() {
        let py = detect(repo(&[("pyproject.toml", "[project]\nname='x'\n")]).path());
        let spec = assert_valid(&render(&py, agent("codex").unwrap()));
        assert_eq!(spec.runtime.image, "base/python-3.13");
        assert!(
            spec.network
                .egress
                .allow
                .contains(&"files.pythonhosted.org".to_string())
        );
        assert_eq!(spec.agent.command, ["codex"]);

        let go = detect(repo(&[("go.mod", "module x\n\ngo 1.25\n")]).path());
        let spec = assert_valid(&render(&go, agent("gemini-cli").unwrap()));
        assert_eq!(spec.runtime.image, "base/go-1.25");
        assert!(spec.agent.env.is_empty());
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
        let text = render(&both, agent("opencode").unwrap());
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
            assert_valid(&render(&empty, agent("claude-code").unwrap()))
                .runtime
                .image,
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
        let text = render(&Detection::default(), agent("claude-code").unwrap());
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
        for a in AGENTS {
            assert_valid(&render(&Detection::default(), a));
        }
    }
}
