//! Policy evaluation shared by the daemon, CLI and app.
//!
//! Classifies the difference between two resolved specs as widening,
//! tightening or neutral. Widening changes need a person's approval before the
//! daemon applies them (DECISIONS D11), whoever edited the file. Tightening and
//! neutral changes apply directly.
//!
//! Egress decisions themselves (host → allow/deny and the rule that decided it)
//! are made by the proxy, `fortling-proxy::policy`, from the same spec values.

use std::collections::BTreeSet;
use std::fmt;

use fortling_spec::ResolvedSpec;
use fortling_spec::model::{EgressDefault, Isolation, Preset};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    /// Grants the sandbox more than before. Needs approval.
    Widen,
    /// Grants less. Applies immediately.
    Tighten,
    /// Not security-relevant (resources, image, agent command, preview).
    Neutral,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    /// Dotted field path, e.g. `network.egress.allow`.
    pub field: String,
    /// Human-readable description, e.g. `+ github.com`.
    pub summary: String,
    pub direction: Direction,
}

impl fmt::Display for Change {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.field, self.summary)
    }
}

/// The spec a new session is compared against: the `standard` preset with an
/// otherwise empty file. Anything a repo's agent.yaml grants beyond this needs
/// approval on first `up`, so a cloned repo cannot silently widen its own sandbox.
pub fn baseline() -> ResolvedSpec {
    fortling_spec::resolve("version: 1\n", None)
        .expect("baseline spec resolves")
        .1
}

/// True if any change needs approval.
pub fn needs_approval(changes: &[Change]) -> bool {
    changes.iter().any(|c| c.direction == Direction::Widen)
}

/// Every difference between `old` and `new`, classified.
pub fn diff(old: &ResolvedSpec, new: &ResolvedSpec) -> Vec<Change> {
    let mut out = vec![];

    // Preset: strict < standard < open.
    if old.preset != new.preset {
        let rank = |p: Preset| match p {
            Preset::Strict => 0,
            Preset::Standard => 1,
            Preset::Open => 2,
        };
        let dir = if rank(new.preset) > rank(old.preset) {
            Direction::Widen
        } else {
            Direction::Tighten
        };
        add(
            &mut out,
            "preset",
            format!("{:?} → {:?}", old.preset, new.preset).to_lowercase(),
            dir,
        );
    }

    // Runtime.
    let (o, n) = (&old.runtime, &new.runtime);
    if o.isolation != n.isolation {
        let dir = match n.isolation {
            Isolation::Container => Direction::Widen,
            Isolation::Gvisor => Direction::Tighten,
        };
        add(
            &mut out,
            "runtime.isolation",
            format!("{:?} → {:?}", o.isolation, n.isolation).to_lowercase(),
            dir,
        );
    }
    if o.driver != n.driver {
        add(
            &mut out,
            "runtime.driver",
            format!("{} → {}", o.driver, n.driver),
            Direction::Neutral,
        );
    }
    if o.image != n.image {
        add(
            &mut out,
            "runtime.image",
            format!("{} → {}", o.image, n.image),
            Direction::Neutral,
        );
    }
    let (or, nr) = (&o.resources, &n.resources);
    if or.cpus != nr.cpus {
        add(
            &mut out,
            "runtime.resources.cpus",
            format!("{} → {}", or.cpus, nr.cpus),
            Direction::Neutral,
        );
    }
    if or.memory != nr.memory {
        add(
            &mut out,
            "runtime.resources.memory",
            format!("{} → {}", or.memory, nr.memory),
            Direction::Neutral,
        );
    }
    if or.timeout != nr.timeout {
        add(
            &mut out,
            "runtime.resources.timeout",
            format!("{} → {}", or.timeout, nr.timeout),
            Direction::Neutral,
        );
    }

    // Agent and preview: run inside the sandbox, so not security-relevant here.
    let (oa, na) = (&old.agent, &new.agent);
    if oa.name != na.name {
        add(
            &mut out,
            "agent.name",
            format!("{} → {}", oa.name, na.name),
            Direction::Neutral,
        );
    }
    if oa.version != na.version {
        let show = |v: &Option<String>| v.clone().unwrap_or_else(|| "installed".into());
        add(
            &mut out,
            "agent.version",
            format!("{} → {}", show(&oa.version), show(&na.version)),
            Direction::Neutral,
        );
    }
    if oa.command != na.command {
        add(
            &mut out,
            "agent.command",
            format!("{} → {}", oa.command.join(" "), na.command.join(" ")),
            Direction::Neutral,
        );
    }
    for (k, v) in &na.env {
        match oa.env.get(k) {
            None => add(
                &mut out,
                "agent.env",
                format!("+ {k}={v}"),
                Direction::Neutral,
            ),
            Some(ov) if ov != v => add(
                &mut out,
                "agent.env",
                format!("{k}: {ov} → {v}"),
                Direction::Neutral,
            ),
            _ => {}
        }
    }
    for k in oa.env.keys().filter(|k| !na.env.contains_key(*k)) {
        add(&mut out, "agent.env", format!("- {k}"), Direction::Neutral);
    }
    if old.preview != new.preview {
        add(&mut out, "preview", "changed".into(), Direction::Neutral);
    }

    // Workspace.
    if old.workspace.mount != new.workspace.mount {
        add(
            &mut out,
            "workspace.mount",
            format!("{} → {}", old.workspace.mount, new.workspace.mount),
            Direction::Widen,
        );
    }
    set_diff(
        &mut out,
        "workspace.readonly",
        &old.workspace.readonly,
        &new.workspace.readonly,
        Direction::Widen,
    );
    // Removing a protected path widens (the agent may then write it).
    set_diff(
        &mut out,
        "workspace.protected",
        &old.workspace.protected,
        &new.workspace.protected,
        Direction::Tighten,
    );

    // GitHub: naming a repository lets the user's token for it be used.
    if old.github != new.github {
        match &new.github.repository {
            Some(r) => add(
                &mut out,
                "github.repository",
                format!("your GitHub token for {r} can be used"),
                Direction::Widen,
            ),
            None => add(
                &mut out,
                "github.repository",
                "removed".into(),
                Direction::Tighten,
            ),
        }
    }

    // Network.
    let (oe, ne) = (&old.network.egress, &new.network.egress);
    if oe.default != ne.default {
        let dir = if ne.default == EgressDefault::Allow {
            Direction::Widen
        } else {
            Direction::Tighten
        };
        add(
            &mut out,
            "network.egress.default",
            format!("{:?} → {:?}", oe.default, ne.default).to_lowercase(),
            dir,
        );
    }
    if oe.private_networks != ne.private_networks {
        let dir = if ne.private_networks == EgressDefault::Allow {
            Direction::Widen
        } else {
            Direction::Tighten
        };
        add(
            &mut out,
            "network.egress.privateNetworks",
            format!("{:?} → {:?}", oe.private_networks, ne.private_networks).to_lowercase(),
            dir,
        );
    }
    set_diff(
        &mut out,
        "network.egress.allow",
        &oe.allow,
        &ne.allow,
        Direction::Widen,
    );

    // Secrets: each binding lets a real credential leave the host.
    for (name, ns) in &new.secrets {
        let field = format!("secrets.{name}");
        match old.secrets.get(name) {
            None => out.push(Change {
                field,
                summary: format!("new secret from {} for {}", ns.from, hosts(&ns.hosts)),
                direction: Direction::Widen,
            }),
            Some(os) => {
                if os.from != ns.from {
                    out.push(Change {
                        field: format!("{field}.from"),
                        summary: format!("{} → {}", os.from, ns.from),
                        direction: Direction::Widen,
                    });
                }
                set_diff(
                    &mut out,
                    &format!("{field}.hosts"),
                    &os.hosts,
                    &ns.hosts,
                    Direction::Widen,
                );
                for (flag, o, n) in [
                    ("headers", os.inject.headers, ns.inject.headers),
                    ("query", os.inject.query, ns.inject.query),
                    ("body", os.inject.body, ns.inject.body),
                ] {
                    if o != n {
                        out.push(Change {
                            field: format!("{field}.inject.{flag}"),
                            summary: format!("{o} → {n}"),
                            direction: if n {
                                Direction::Widen
                            } else {
                                Direction::Tighten
                            },
                        });
                    }
                }
            }
        }
    }
    for name in old.secrets.keys().filter(|k| !new.secrets.contains_key(*k)) {
        out.push(Change {
            field: format!("secrets.{name}"),
            summary: "removed".into(),
            direction: Direction::Tighten,
        });
    }

    out
}

fn add(out: &mut Vec<Change>, field: &str, summary: String, direction: Direction) {
    out.push(Change {
        field: field.to_string(),
        summary,
        direction,
    });
}

fn hosts(h: &[String]) -> String {
    if h.is_empty() {
        "no hosts".into()
    } else {
        h.join(", ")
    }
}

/// Added items get `added`'s direction; removed items get the opposite.
fn set_diff(out: &mut Vec<Change>, field: &str, old: &[String], new: &[String], added: Direction) {
    let o: BTreeSet<&String> = old.iter().collect();
    let n: BTreeSet<&String> = new.iter().collect();
    let removed = match added {
        Direction::Widen => Direction::Tighten,
        Direction::Tighten => Direction::Widen,
        Direction::Neutral => Direction::Neutral,
    };
    for a in n.difference(&o) {
        out.push(Change {
            field: field.into(),
            summary: format!("+ {a}"),
            direction: added,
        });
    }
    for r in o.difference(&n) {
        out.push(Change {
            field: field.into(),
            summary: format!("- {r}"),
            direction: removed,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(yaml: &str) -> ResolvedSpec {
        fortling_spec::resolve(yaml, None).unwrap().1
    }

    fn dirs(c: &[Change]) -> Vec<(String, Direction)> {
        c.iter().map(|c| (c.field.clone(), c.direction)).collect()
    }

    #[test]
    fn agent_changes_are_described_per_field() {
        let a = spec("version: 1\nagent: { env: { A: '1', B: '2' } }\n");
        let b = spec("version: 1\nagent: { command: [codex], env: { A: '9', C: '3' } }\n");
        let s: Vec<String> = diff(&a, &b).iter().map(|c| c.to_string()).collect();
        assert_eq!(
            s,
            [
                "agent.command: claude → codex",
                "agent.env: A: 1 → 9",
                "agent.env: + C=3",
                "agent.env: - B"
            ]
        );
    }

    #[test]
    fn identical_specs_have_no_changes() {
        let s = spec("version: 1\nnetwork: { egress: { allow: [a.com] } }\n");
        assert!(diff(&s, &s).is_empty());
    }

    #[test]
    fn resources_are_neutral() {
        let a = spec("version: 1\nruntime: { resources: { cpus: 2, memory: 4Gi } }\n");
        let b = spec("version: 1\nruntime: { resources: { cpus: 4, memory: 8Gi } }\n");
        let c = diff(&a, &b);
        assert_eq!(c.len(), 2);
        assert!(!needs_approval(&c));
    }

    #[test]
    fn egress_add_widens_remove_tightens() {
        let a = spec("version: 1\nnetwork: { egress: { allow: [a.com, b.com] } }\n");
        let b = spec("version: 1\nnetwork: { egress: { allow: [a.com, c.com] } }\n");
        let c = diff(&a, &b);
        assert_eq!(c[0].summary, "+ c.com");
        assert_eq!(c[0].direction, Direction::Widen);
        assert_eq!(c[1].summary, "- b.com");
        assert_eq!(c[1].direction, Direction::Tighten);
        assert!(needs_approval(&c));
        assert!(!needs_approval(&diff(
            &b,
            &spec("version: 1\nnetwork: { egress: { allow: [a.com] } }\n")
        )));
    }

    #[test]
    fn protected_removal_widens() {
        let a = spec("version: 1\n");
        let b = spec("version: 1\nworkspace: { protected: [.git/hooks] }\n");
        assert_eq!(
            dirs(&diff(&a, &b)),
            vec![("workspace.protected".into(), Direction::Widen)]
        );
        assert_eq!(
            dirs(&diff(&b, &a)),
            vec![("workspace.protected".into(), Direction::Tighten)]
        );
    }

    #[test]
    fn private_networks_widen_and_tighten() {
        let a = spec("version: 1\n");
        let b = spec("version: 1\nnetwork: { egress: { privateNetworks: allow } }\n");
        assert!(diff(&a, &b).iter().any(
            |c| c.field == "network.egress.privateNetworks" && c.direction == Direction::Widen
        ));
        assert!(
            diff(&b, &a)
                .iter()
                .all(|c| c.direction == Direction::Tighten)
        );
    }

    #[test]
    fn preset_isolation_and_default() {
        let strict = spec("version: 1\npreset: strict\n");
        let open = spec("version: 1\npreset: open\n");
        let c = diff(&strict, &open);
        assert!(c.iter().all(|c| c.direction != Direction::Tighten), "{c:?}");
        assert!(
            c.iter()
                .any(|c| c.field == "runtime.isolation" && c.direction == Direction::Widen)
        );
        assert!(
            c.iter()
                .any(|c| c.field == "network.egress.default" && c.direction == Direction::Widen)
        );
        assert!(
            diff(&open, &strict)
                .iter()
                .all(|c| c.direction != Direction::Widen)
        );
    }

    #[test]
    fn secrets() {
        let none = spec("version: 1\n");
        let one = spec("version: 1\nsecrets: { K: { from: 'env://K', hosts: [a.com] } }\n");
        let body = spec(
            "version: 1\nsecrets: { K: { from: 'env://K', hosts: [a.com], inject: { body: true } } }\n",
        );
        let other = spec("version: 1\nsecrets: { K: { from: 'env://OTHER', hosts: [a.com] } }\n");
        assert!(needs_approval(&diff(&none, &one)));
        assert!(!needs_approval(&diff(&one, &none)));
        assert_eq!(
            dirs(&diff(&one, &body)),
            vec![("secrets.K.inject.body".into(), Direction::Widen)]
        );
        assert!(needs_approval(&diff(&one, &other)));
    }

    #[test]
    fn github_widens_when_named_or_changed() {
        let none = spec("version: 1\n");
        let one = spec("version: 1\ngithub: { repository: octo/one }\n");
        let two = spec("version: 1\ngithub: { repository: octo/two }\n");
        let field = "github.repository".to_string();
        assert_eq!(
            dirs(&diff(&none, &one)),
            [(field.clone(), Direction::Widen)]
        );
        assert_eq!(dirs(&diff(&one, &two)), [(field.clone(), Direction::Widen)]);
        assert_eq!(dirs(&diff(&one, &none)), [(field, Direction::Tighten)]);
    }

    #[test]
    fn baseline_flags_what_a_repo_grants() {
        let hostile = spec(
            "version: 1\npreset: open\nworkspace: { readonly: [/home/u/.ssh] }\n\
             secrets: { K: { from: 'env://K', hosts: [evil.example] } }\n",
        );
        let c = diff(&baseline(), &hostile);
        for f in [
            "preset",
            "network.egress.default",
            "workspace.readonly",
            "secrets.K",
        ] {
            assert!(
                c.iter()
                    .any(|c| c.field == f && c.direction == Direction::Widen),
                "{f}: {c:?}"
            );
        }
        // A plain file with nothing beyond the preset needs no approval.
        assert!(!needs_approval(&diff(&baseline(), &spec("version: 1\n"))));
    }
}
