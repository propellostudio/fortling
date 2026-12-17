//! Parse `agent.yaml` text and validate it against the published JSON Schema.

use std::sync::OnceLock;

use serde_json::Value;

use crate::error::{Error, SchemaViolation};

/// A parsed, schema-valid `agent.yaml` (not yet merged).
#[derive(Debug, Clone)]
pub struct SpecFile {
    /// The whole document as JSON.
    pub raw: Value,
}

impl SpecFile {
    /// The preset named by the file, defaulting to `standard`.
    pub fn preset(&self) -> &str {
        self.raw
            .get("preset")
            .and_then(Value::as_str)
            .unwrap_or(crate::presets::DEFAULT)
    }

    /// Profile names defined in the file, in file order.
    pub fn profile_names(&self) -> Vec<String> {
        self.raw
            .get("profiles")
            .and_then(Value::as_object)
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default()
    }
}

fn validator() -> &'static jsonschema::Validator {
    static V: OnceLock<jsonschema::Validator> = OnceLock::new();
    V.get_or_init(|| {
        let schema: Value =
            serde_json::from_str(crate::SCHEMA_JSON).expect("embedded schema is valid JSON");
        jsonschema::validator_for(&schema).expect("embedded schema compiles")
    })
}

/// Validate a JSON value against the `agent.yaml` schema.
pub fn validate_value(doc: &Value) -> Result<(), Error> {
    let mut violations: Vec<SchemaViolation> = validator()
        .iter_errors(doc)
        .map(|e| SchemaViolation {
            path: e.instance_path().to_string(),
            message: e.to_string(),
        })
        .collect();
    if violations.is_empty() {
        return Ok(());
    }
    violations.sort_by(|a, b| a.path.cmp(&b.path).then(a.message.cmp(&b.message)));
    violations.dedup();
    Err(Error::Schema(violations))
}

/// Parse YAML text into JSON.
///
/// Goes through the YAML value type first: deserializing straight into JSON keeps
/// the last of duplicate keys silently, and a policy file must not have two
/// readings. Non-string keys and YAML tags are rejected on conversion.
pub fn parse(text: &str) -> Result<Value, Error> {
    let mut y: serde_yaml_ng::Value = serde_yaml_ng::from_str(text)?;
    y.apply_merge()?;
    to_json(y, "")
}

fn to_json(y: serde_yaml_ng::Value, path: &str) -> Result<Value, Error> {
    use serde_yaml_ng::Value as Y;
    let bad = |what: &str| {
        Error::Schema(vec![SchemaViolation {
            path: path.to_string(),
            message: what.to_string(),
        }])
    };
    Ok(match y {
        Y::Null => Value::Null,
        Y::Bool(b) => Value::Bool(b),
        Y::Number(n) => serde_json::to_value(&n).map_err(|e| bad(&e.to_string()))?,
        Y::String(s) => Value::String(s),
        Y::Sequence(items) => Value::Array(
            items
                .into_iter()
                .enumerate()
                .map(|(i, v)| to_json(v, &format!("{path}/{i}")))
                .collect::<Result<_, _>>()?,
        ),
        Y::Mapping(m) => {
            let mut out = serde_json::Map::new();
            for (k, v) in m {
                let Y::String(k) = k else {
                    return Err(bad(&format!("mapping keys must be strings, found {k:?}")));
                };
                let child = format!("{path}/{}", crate::merge::escape(&k));
                out.insert(k, to_json(v, &child)?);
            }
            Value::Object(out)
        }
        Y::Tagged(t) => return Err(bad(&format!("YAML tags are not supported ({})", t.tag))),
    })
}

/// Parse and validate `agent.yaml` text.
pub fn parse_and_validate(text: &str) -> Result<SpecFile, Error> {
    let raw = parse(text)?;
    validate_value(&raw)?;
    Ok(SpecFile { raw })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_is_valid_draft_2020_12() {
        let schema: Value = serde_json::from_str(crate::SCHEMA_JSON).unwrap();
        jsonschema::meta::validate(&schema).expect("schema passes its meta-schema");
    }

    #[test]
    fn spec_example_from_mvp_doc_is_valid() {
        // The example in docs/MVP.md, adapted only where our decisions differ
        // (none affect validity).
        let text = r#"
version: 1
agent:
  name: claude-code
  command: ["claude"]
runtime:
  driver: docker
  isolation: container
  image: base/node-20
  resources: { cpus: 2, memory: 4Gi, timeout: 4h }
workspace:
  mount: .
  readonly: []
network:
  egress:
    default: deny
    allow:
      - registry.npmjs.org
      - api.anthropic.com
secrets:
  ANTHROPIC_API_KEY:
    from: keychain://agent-platform/anthropic
    hosts: [api.anthropic.com]
preview:
  ports: auto
profiles:
  local-dev: {}
  ci:
    network: { egress: { allow: [registry.npmjs.org] } }
preset: standard
"#;
        parse_and_validate(text).unwrap();
    }

    #[test]
    fn minimal_file_is_valid() {
        parse_and_validate("version: 1\n").unwrap();
    }

    fn violations(text: &str) -> Vec<SchemaViolation> {
        match parse_and_validate(text) {
            Err(Error::Schema(v)) => v,
            other => panic!("expected schema error, got {other:?}"),
        }
    }

    #[test]
    fn rejects_unknown_keys_and_bad_values() {
        let v = violations("version: 1\nnetwork: { egress: { default: maybe } }\nbogus: 1\n");
        assert!(
            v.iter().any(|e| e.path == "/network/egress/default"),
            "{v:?}"
        );
        assert!(
            v.iter()
                .any(|e| e.path.is_empty() && e.message.contains("bogus")),
            "{v:?}"
        );
    }

    #[test]
    fn rejects_wrong_version_and_microvm() {
        assert!(!violations("version: 2\n").is_empty());
        let v = violations("version: 1\nruntime: { isolation: microvm }\n");
        assert_eq!(v[0].path, "/runtime/isolation");
    }

    #[test]
    fn secret_must_be_a_reference_not_a_value() {
        let v = violations(
            "version: 1\nsecrets:\n  ANTHROPIC_API_KEY:\n    from: sk-ant-api03-realvalue\n    hosts: [api.anthropic.com]\n",
        );
        assert_eq!(v[0].path, "/secrets/ANTHROPIC_API_KEY/from");
    }

    #[test]
    fn host_patterns() {
        parse_and_validate(
            "version: 1\nnetwork: { egress: { allow: ['*.github.com', a.b-c.io] } }\n",
        )
        .unwrap();
        for bad in [
            "'*'",
            "'http://x.com'",
            "'x.com/path'",
            "'*.*.x.com'",
            "'-x.com'",
        ] {
            let text = format!("version: 1\nnetwork: {{ egress: {{ allow: [{bad}] }} }}\n");
            assert!(
                parse_and_validate(&text).is_err(),
                "{bad} should be rejected"
            );
        }
    }

    #[test]
    fn profiles_cannot_change_preset_or_nest() {
        assert!(!violations("version: 1\nprofiles: { ci: { preset: open } }\n").is_empty());
        assert!(!violations("version: 1\nprofiles: { ci: { profiles: {} } }\n").is_empty());
    }

    #[test]
    fn duplicate_keys_rejected() {
        assert!(matches!(
            parse_and_validate("version: 1\nversion: 1\n"),
            Err(Error::Yaml(_))
        ));
        let nested = "version: 1\nnetwork:\n  egress:\n    allow: [a.com]\n    allow: [b.com]\n";
        assert!(matches!(parse_and_validate(nested), Err(Error::Yaml(_))));
    }

    #[test]
    fn non_string_keys_and_tags_rejected() {
        assert!(parse_and_validate("version: 1\nagent: { env: { 1: x } }\n").is_err());
        assert!(parse_and_validate("version: !custom 1\n").is_err());
    }
}
