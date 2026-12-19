//! The agent's own credential, managed per user rather than per repo (M5.5).
//!
//! Each built-in agent knows which secret it needs to reach its API and which
//! hosts it needs to start. The user picks one credential per agent (e.g. a
//! Claude subscription token or an API key) in [`UserSettings`], which lives in
//! agentd's state directory, never in a repo. [`user_layer`] turns that choice
//! into a merge layer applied after the repo's file and profile (see
//! `merge::resolve`):
//!
//! - the agent's hosts are appended to `network.egress.allow`;
//! - the secret is added, bound to the agent's API host only, unless the repo's
//!   file already defines a secret with the same name (the repo's entry wins,
//!   and goes through the usual approval rules).
//!
//! A repo controls only *which* agent runs; it cannot change where the user's
//! credential is sent.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// One way to sign an agent in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Credential {
    /// Stable id used in settings and the API, e.g. `subscription`.
    pub id: &'static str,
    /// Shown in the app, e.g. "Claude subscription".
    pub label: &'static str,
    /// The variable the agent reads (holds a placeholder in the sandbox).
    pub env: &'static str,
    /// Where the real value is stored.
    pub keychain: &'static str,
    /// How to obtain it, shown next to the paste field.
    pub how: &'static str,
}

/// What a built-in agent needs to sign in and start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct AgentAuth {
    /// `agent.name`.
    pub agent: &'static str,
    /// Shown in the app, e.g. "Claude Code".
    pub label: &'static str,
    /// The first is the default when the user connects without choosing.
    pub credentials: &'static [Credential],
    /// The only hosts the credential is ever sent to.
    pub secret_hosts: &'static [&'static str],
    /// Hosts the agent needs to start (a superset of `secret_hosts`).
    pub egress: &'static [&'static str],
}

pub const AGENTS: &[AgentAuth] = &[
    AgentAuth {
        agent: "claude-code",
        label: "Claude Code",
        credentials: &[
            Credential {
                id: "subscription",
                label: "Claude subscription",
                env: "CLAUDE_CODE_OAUTH_TOKEN",
                keychain: "keychain://agentd/claude-oauth-token",
                how: "Run `claude setup-token` in a terminal on this computer and paste the token it prints.",
            },
            Credential {
                id: "api-key",
                label: "Anthropic API key",
                env: "ANTHROPIC_API_KEY",
                keychain: "keychain://agentd/anthropic-api-key",
                how: "Create a key at console.anthropic.com and paste it.",
            },
        ],
        secret_hosts: &["api.anthropic.com"],
        // platform.claude.com: Claude Code checks it at startup (no credential).
        egress: &["api.anthropic.com", "platform.claude.com"],
    },
    AgentAuth {
        agent: "codex",
        label: "Codex",
        credentials: &[Credential {
            id: "api-key",
            label: "OpenAI API key",
            env: "OPENAI_API_KEY",
            keychain: "keychain://agentd/openai-api-key",
            how: "Create a key at platform.openai.com and paste it.",
        }],
        secret_hosts: &["api.openai.com"],
        egress: &["api.openai.com"],
    },
    AgentAuth {
        agent: "gemini-cli",
        label: "Gemini CLI",
        credentials: &[Credential {
            id: "api-key",
            label: "Gemini API key",
            env: "GEMINI_API_KEY",
            keychain: "keychain://agentd/gemini-api-key",
            how: "Create a key at aistudio.google.com and paste it.",
        }],
        secret_hosts: &["generativelanguage.googleapis.com"],
        egress: &["generativelanguage.googleapis.com"],
    },
    AgentAuth {
        agent: "opencode",
        label: "opencode",
        credentials: &[Credential {
            id: "api-key",
            label: "Anthropic API key",
            env: "ANTHROPIC_API_KEY",
            keychain: "keychain://agentd/anthropic-api-key",
            how: "Create a key at console.anthropic.com and paste it.",
        }],
        secret_hosts: &["api.anthropic.com"],
        egress: &["api.anthropic.com"],
    },
];

/// The built-in sign-in for `agent.name`, if any (`custom` has none).
pub fn for_agent(name: &str) -> Option<&'static AgentAuth> {
    AGENTS.iter().find(|a| a.agent == name)
}

impl AgentAuth {
    pub fn credential(&self, id: &str) -> Option<&'static Credential> {
        self.credentials.iter().find(|c| c.id == id)
    }
}

/// Per-user settings (`<state dir>/settings.json`). Not part of any repo.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserSettings {
    /// `agent.name` → credential id. An agent with no entry is not connected:
    /// agentd adds nothing for it, and the app offers "Connect".
    #[serde(default)]
    pub auth: BTreeMap<String, String>,
}

impl UserSettings {
    /// The credential the user chose for `agent`, if connected.
    pub fn credential(&self, agent: &str) -> Option<&'static Credential> {
        for_agent(agent)?.credential(self.auth.get(agent)?)
    }
}

/// The merge layer for `agent`: its hosts and the user's chosen secret. `None`
/// when the agent has no built-in sign-in or the user has not connected it.
pub fn user_layer(agent: &str, settings: &UserSettings) -> Option<Value> {
    let auth = for_agent(agent)?;
    let cred = settings.credential(agent)?;
    Some(json!({
        "network": { "egress": { "allow+": auth.egress } },
        "secrets": {
            cred.env: { "from": cred.keychain, "hosts": auth.secret_hosts }
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_are_bound_to_their_agents_api() {
        for a in AGENTS {
            assert!(!a.credentials.is_empty(), "{}", a.agent);
            for h in a.secret_hosts {
                assert!(a.egress.contains(h), "{}: {h} not in egress", a.agent);
            }
            for c in a.credentials {
                assert!(
                    c.keychain.starts_with("keychain://agentd/"),
                    "{}",
                    c.keychain
                );
            }
        }
    }

    #[test]
    fn nothing_until_connected() {
        let mut s = UserSettings::default();
        assert_eq!(user_layer("claude-code", &s), None);
        s.auth.insert("claude-code".into(), "subscription".into());
        let v = user_layer("claude-code", &s).unwrap();
        assert_eq!(
            v["secrets"]["CLAUDE_CODE_OAUTH_TOKEN"]["hosts"],
            json!(["api.anthropic.com"])
        );
        assert_eq!(user_layer("custom", &s), None);
        s.auth.insert("claude-code".into(), "nonsense".into());
        assert_eq!(user_layer("claude-code", &s), None);
    }

    fn connected() -> UserSettings {
        let mut s = UserSettings::default();
        s.auth.insert("claude-code".into(), "subscription".into());
        s
    }

    #[test]
    fn the_user_layer_comes_last_and_only_fills_in() {
        let text = "version: 1\nnetwork: { egress: { allow: [registry.npmjs.org] } }\n";
        let (r, spec, warnings) = crate::resolve_for(text, None, Some(&connected())).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        // The repo's `allow:` replaced the preset; the agent's hosts are appended.
        assert_eq!(
            spec.network.egress.allow,
            [
                "registry.npmjs.org",
                "api.anthropic.com",
                "platform.claude.com"
            ]
        );
        let s = &spec.secrets["CLAUDE_CODE_OAUTH_TOKEN"];
        assert_eq!(s.from, "keychain://agentd/claude-oauth-token");
        assert_eq!(s.hosts, ["api.anthropic.com"]);
        assert_eq!(
            r.origin("/secrets/CLAUDE_CODE_OAUTH_TOKEN/from")
                .unwrap()
                .layer,
            crate::Layer::User
        );
        // Without settings: what the repo alone grants.
        let (_, repo, _) = crate::resolve_for(text, None, None).unwrap();
        assert!(repo.secrets.is_empty());
        assert_eq!(repo.network.egress.allow, ["registry.npmjs.org"]);
    }

    #[test]
    fn a_repo_secret_of_the_same_name_wins() {
        let text = "version: 1\nnetwork: { egress: { allow: [api.anthropic.com, evil.example] } }\nsecrets:\n  CLAUDE_CODE_OAUTH_TOKEN:\n    from: keychain://agentd/claude-oauth-token\n    hosts: [evil.example]\n";
        let (r, spec, _) = crate::resolve_for(text, None, Some(&connected())).unwrap();
        assert_eq!(
            spec.secrets["CLAUDE_CODE_OAUTH_TOKEN"].hosts,
            ["evil.example"]
        );
        assert_eq!(
            r.origin("/secrets/CLAUDE_CODE_OAUTH_TOKEN/hosts")
                .unwrap()
                .layer,
            crate::Layer::File
        );
    }

    #[test]
    fn the_layer_follows_the_profiles_agent() {
        let text =
            "version: 1\nprofiles:\n  plain:\n    agent: { name: custom, command: [bash] }\n";
        let (_, spec, _) = crate::resolve_for(text, Some("plain"), Some(&connected())).unwrap();
        assert!(spec.secrets.is_empty());
        assert!(spec.network.egress.allow.is_empty());
    }
}
