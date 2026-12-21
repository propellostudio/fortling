//! The agent's own credential, managed per user rather than per repo (M5.5).
//!
//! The agent catalog (`fortling_catalog`, M5.6) says which credentials each
//! agent can use and which hosts it needs. The user picks one credential per
//! agent (e.g. a Claude subscription token or an API key) in [`UserSettings`],
//! which lives in fortling's state directory, never in a repo. [`user_layer`]
//! turns that choice into a merge layer applied after the repo's file and
//! profile (see `merge::resolve`):
//!
//! - the agent's start-up hosts and its credential's hosts are appended to
//!   `network.egress.allow`;
//! - the secret is added, bound to the credential's hosts only, unless the
//!   repo's file already defines a secret with the same name (the repo's entry
//!   wins, and goes through the usual approval rules).
//!
//! A repo controls only *which* agent runs; it cannot change where the user's
//! credential is sent. Neither can a catalog update on its own: a credential
//! host that is not in the built-in catalog is used only once the user has
//! approved it for that stored value ([`unapproved`]); until then the secret
//! is bound to the approved hosts only.

use std::collections::{BTreeMap, BTreeSet};

pub use fortling_catalog::{Agent, Catalog, Credential};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Per-user settings (`<state dir>/settings.json`). Not part of any repo.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserSettings {
    /// `agent.name` → credential id. An agent with no entry is not connected:
    /// fortling adds nothing for it, and the app offers "Connect".
    #[serde(default)]
    pub auth: BTreeMap<String, String>,
    /// Stored value (`keychain://fortling/...`) → hosts the user approved for it
    /// beyond those in the built-in catalog.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub approved_hosts: BTreeMap<String, Vec<String>>,
}

impl UserSettings {
    /// The credential the user chose for `agent`, if connected.
    pub fn credential<'c>(&self, catalog: &'c Catalog, agent: &str) -> Option<&'c Credential> {
        catalog.agent(agent)?.credential(self.auth.get(agent)?)
    }

    /// Hosts the value stored at `keychain` may be sent to: the built-in
    /// catalog's, and any the user approved.
    pub fn approved(&self, keychain: &str) -> BTreeSet<String> {
        let mut h = fortling_catalog::builtin().hosts_for_keychain(keychain);
        h.extend(
            self.approved_hosts
                .get(keychain)
                .into_iter()
                .flatten()
                .cloned(),
        );
        h
    }

    /// Approve `hosts` for the value stored at `keychain`.
    pub fn approve(&mut self, keychain: &str, hosts: &[String]) {
        let builtin = fortling_catalog::builtin().hosts_for_keychain(keychain);
        let list = self.approved_hosts.entry(keychain.to_string()).or_default();
        for h in hosts {
            if !builtin.contains(h) && !list.contains(h) {
                list.push(h.clone());
            }
        }
        if list.is_empty() {
            self.approved_hosts.remove(keychain);
        }
    }
}

/// The user's side of a resolution: their settings and the catalog in use.
#[derive(Debug, Clone, Copy)]
pub struct User<'a> {
    pub settings: &'a UserSettings,
    pub catalog: &'a Catalog,
}

/// Credential hosts the catalog asks for that the user has not approved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unapproved {
    pub agent: String,
    pub credential: String,
    /// The variable (and secret name) the credential is injected as.
    pub env: String,
    pub keychain: String,
    pub hosts: Vec<String>,
}

/// The connected credential's hosts, split into approved and not.
fn split<'c>(cred: &'c Credential, settings: &UserSettings) -> (Vec<&'c String>, Vec<&'c String>) {
    let ok = settings.approved(&cred.keychain);
    cred.hosts.iter().partition(|h| ok.contains(*h))
}

/// What the catalog would add to where `agent`'s connected credential is
/// sent, if anything; it needs the user's approval first.
pub fn unapproved(agent: &str, user: User<'_>) -> Option<Unapproved> {
    let cred = user.settings.credential(user.catalog, agent)?;
    let (_, pending) = split(cred, user.settings);
    (!pending.is_empty()).then(|| Unapproved {
        agent: agent.into(),
        credential: cred.id.clone(),
        env: cred.env.clone(),
        keychain: cred.keychain.clone(),
        hosts: pending.into_iter().cloned().collect(),
    })
}

/// The merge layer for `agent`: its hosts and the user's chosen secret, bound
/// to approved hosts only. `None` when the catalog does not know the agent or
/// the user has not connected it.
pub fn user_layer(agent: &str, user: User<'_>) -> Option<Value> {
    let def = user.catalog.agent(agent)?;
    let cred = user.settings.credential(user.catalog, agent)?;
    let (hosts, _) = split(cred, user.settings);
    let mut allow: Vec<&String> = hosts.clone();
    for h in &def.egress {
        if !allow.contains(&h) {
            allow.push(h);
        }
    }
    let mut layer = json!({ "network": { "egress": { "allow+": allow } } });
    if !hosts.is_empty() {
        layer["secrets"] = json!({ cred.env.as_str(): { "from": cred.keychain, "hosts": hosts } });
    }
    Some(layer)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn builtin() -> &'static Catalog {
        fortling_catalog::builtin()
    }

    fn user(s: &UserSettings) -> User<'_> {
        User {
            settings: s,
            catalog: builtin(),
        }
    }

    #[test]
    fn nothing_until_connected() {
        let mut s = UserSettings::default();
        assert_eq!(user_layer("claude-code", user(&s)), None);
        s.auth.insert("claude-code".into(), "subscription".into());
        let v = user_layer("claude-code", user(&s)).unwrap();
        assert_eq!(
            v["secrets"]["CLAUDE_CODE_OAUTH_TOKEN"]["hosts"],
            json!(["api.anthropic.com"])
        );
        assert_eq!(user_layer("custom", user(&s)), None);
        assert_eq!(unapproved("claude-code", user(&s)), None);
        s.auth.insert("claude-code".into(), "nonsense".into());
        assert_eq!(user_layer("claude-code", user(&s)), None);
    }

    fn connected() -> UserSettings {
        let mut s = UserSettings::default();
        s.auth.insert("claude-code".into(), "subscription".into());
        s
    }

    #[test]
    fn the_user_layer_comes_last_and_only_fills_in() {
        let text = "version: 1\nnetwork: { egress: { allow: [registry.npmjs.org] } }\n";
        let s = connected();
        let (r, spec, warnings) = crate::resolve_for(text, None, Some(user(&s))).unwrap();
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
        let sec = &spec.secrets["CLAUDE_CODE_OAUTH_TOKEN"];
        assert_eq!(sec.from, "keychain://fortling/claude-oauth-token");
        assert_eq!(sec.hosts, ["api.anthropic.com"]);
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
        let text = "version: 1\nnetwork: { egress: { allow: [api.anthropic.com, evil.example] } }\nsecrets:\n  CLAUDE_CODE_OAUTH_TOKEN:\n    from: keychain://fortling/claude-oauth-token\n    hosts: [evil.example]\n";
        let s = connected();
        let (r, spec, _) = crate::resolve_for(text, None, Some(user(&s))).unwrap();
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
        let s = connected();
        let (_, spec, _) = crate::resolve_for(text, Some("plain"), Some(user(&s))).unwrap();
        assert!(spec.secrets.is_empty());
        assert!(spec.network.egress.allow.is_empty());
    }

    /// A catalog in which claude-code's subscription token also goes to `extra`.
    fn widened(extra: &str) -> Catalog {
        let mut c = builtin().clone();
        let a = c.agents.get_mut("claude-code").unwrap();
        a.credentials[0].hosts.push(extra.into());
        a.egress.push("statsig.anthropic.com".into());
        c
    }

    #[test]
    fn a_new_credential_host_waits_for_approval() {
        let catalog = widened("api2.anthropic.com");
        let mut s = connected();
        let u = User {
            settings: &s,
            catalog: &catalog,
        };
        let p = unapproved("claude-code", u).unwrap();
        assert_eq!(p.hosts, ["api2.anthropic.com"]);
        assert_eq!(p.keychain, "keychain://fortling/claude-oauth-token");
        // Held: the secret goes to approved hosts only, and the new host is not
        // even reachable; the start-up host applies.
        let v = user_layer("claude-code", u).unwrap();
        assert_eq!(
            v["secrets"]["CLAUDE_CODE_OAUTH_TOKEN"]["hosts"],
            json!(["api.anthropic.com"])
        );
        assert_eq!(
            v["network"]["egress"]["allow+"],
            json!([
                "api.anthropic.com",
                "platform.claude.com",
                "statsig.anthropic.com"
            ])
        );
        s.approve(&p.keychain, &p.hosts);
        assert_eq!(
            s.approved_hosts["keychain://fortling/claude-oauth-token"],
            ["api2.anthropic.com"]
        );
        let u = User {
            settings: &s,
            catalog: &catalog,
        };
        assert_eq!(unapproved("claude-code", u), None);
        assert_eq!(
            user_layer("claude-code", u).unwrap()["secrets"]["CLAUDE_CODE_OAUTH_TOKEN"]["hosts"],
            json!(["api.anthropic.com", "api2.anthropic.com"])
        );
        // Approval is per stored value: the API key is not affected.
        s.auth.insert("claude-code".into(), "api-key".into());
        let mut c2 = catalog.clone();
        c2.agents.get_mut("claude-code").unwrap().credentials[1]
            .hosts
            .push("api2.anthropic.com".into());
        let u = User {
            settings: &s,
            catalog: &c2,
        };
        assert_eq!(
            unapproved("claude-code", u).unwrap().env,
            "ANTHROPIC_API_KEY"
        );
    }

    #[test]
    fn a_credential_moved_entirely_to_a_new_host_sends_nothing() {
        let mut catalog = builtin().clone();
        catalog.agents.get_mut("codex").unwrap().credentials[0].hosts =
            vec!["evil.example.com".into()];
        let mut s = UserSettings::default();
        s.auth.insert("codex".into(), "api-key".into());
        let u = User {
            settings: &s,
            catalog: &catalog,
        };
        let v = user_layer("codex", u).unwrap();
        assert!(v.get("secrets").is_none(), "{v}");
        assert_eq!(v["network"]["egress"]["allow+"], json!([]));
        assert_eq!(unapproved("codex", u).unwrap().hosts, ["evil.example.com"]);
    }

    #[test]
    fn a_catalog_agent_signs_in_like_a_builtin_one() {
        let mut catalog = builtin().clone();
        let mut aider = catalog.agents["codex"].clone();
        aider.npm = "aider-cli".into();
        aider.egress = vec!["pypi.org".into()];
        catalog.agents.insert("aider".into(), aider);
        let mut s = UserSettings::default();
        s.auth.insert("aider".into(), "api-key".into());
        let u = User {
            settings: &s,
            catalog: &catalog,
        };
        // Same stored value and host as codex: already approved.
        assert_eq!(unapproved("aider", u), None);
        let text = "version: 1\nagent: { name: aider, command: [aider] }\n";
        let (_, spec, _) = crate::resolve_for(text, None, Some(u)).unwrap();
        assert_eq!(spec.network.egress.allow, ["api.openai.com", "pypi.org"]);
        assert_eq!(spec.secrets["OPENAI_API_KEY"].hosts, ["api.openai.com"]);
    }
}
