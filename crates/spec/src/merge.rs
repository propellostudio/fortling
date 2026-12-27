//! Layered merge: preset, then the file, then the selected profile, then the
//! user's agent sign-in ([`crate::auth`]).
//!
//! Rules:
//! - Objects merge key by key.
//! - Scalars and lists **replace** what earlier layers set.
//! - A key with a trailing `+` (e.g. `allow+`) **appends** to the list from earlier
//!   layers (or to the same layer's plain key, which is applied first). Items already
//!   present are not duplicated.
//!
//! Every leaf, every list and every list element in the result has a recorded
//! [`FieldOrigin`], keyed by JSON Pointer, so a resolved view can show which layer
//! set each value and whether a list was replaced or appended to.

use std::collections::BTreeMap;
use std::fmt;

use serde::Serialize;
use serde_json::{Map, Value};

use crate::error::Error;
use crate::load::SpecFile;
use crate::presets;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "name", rename_all = "lowercase")]
pub enum Layer {
    /// A built-in preset (which also carries the built-in defaults).
    Preset(String),
    /// The base `agent.yaml`.
    File,
    /// A named profile from `agent.yaml`.
    Profile(String),
    /// The user's agent sign-in (per user, not per repo; see `auth`).
    User,
    /// A default filled in after merging (e.g. secret injection flags).
    Builtin,
}

impl fmt::Display for Layer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Layer::Preset(n) => write!(f, "preset:{n}"),
            Layer::File => write!(f, "file"),
            Layer::Profile(n) => write!(f, "profile:{n}"),
            Layer::User => write!(f, "user"),
            Layer::Builtin => write!(f, "builtin"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ListOp {
    Replace,
    Append,
}

/// Where a resolved value came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FieldOrigin {
    pub layer: Layer,
    /// For lists and list elements: whether the layer replaced the list or appended.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub op: Option<ListOp>,
    /// For lists: every layer that touched the list, in order (e.g. a preset replace
    /// followed by a file append).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<(Layer, ListOp)>,
}

impl FieldOrigin {
    fn set(layer: &Layer) -> Self {
        Self {
            layer: layer.clone(),
            op: None,
            history: vec![],
        }
    }
    fn list(layer: &Layer, op: ListOp) -> Self {
        Self {
            layer: layer.clone(),
            op: Some(op),
            history: vec![],
        }
    }
}

/// The merged document plus provenance for every field.
#[derive(Debug, Clone, Serialize)]
pub struct Resolved {
    /// Preset that was applied.
    pub preset: String,
    /// Profile that was applied, if any.
    pub profile: Option<String>,
    /// The merged document (no `profiles`, no `+` keys).
    pub value: Value,
    /// JSON Pointer → origin. Covers leaves, lists and list elements.
    pub origins: BTreeMap<String, FieldOrigin>,
}

impl Resolved {
    pub fn origin(&self, pointer: &str) -> Option<&FieldOrigin> {
        self.origins.get(pointer)
    }

    /// Leaf view for display: (pointer, value, origin), in pointer order. Lists are
    /// shown as one row each, with the per-element origins available via [`origin`].
    pub fn rows(&self) -> Vec<(String, Value, FieldOrigin)> {
        let mut out = vec![];
        collect_rows(&self.value, "", &self.origins, &mut out);
        out
    }
}

fn collect_rows(
    v: &Value,
    path: &str,
    origins: &BTreeMap<String, FieldOrigin>,
    out: &mut Vec<(String, Value, FieldOrigin)>,
) {
    match v {
        Value::Object(m) if !m.is_empty() => {
            for (k, child) in m {
                collect_rows(child, &format!("{path}/{}", escape(k)), origins, out);
            }
        }
        _ => {
            if let Some(o) = origins.get(path) {
                out.push((path.to_string(), v.clone(), o.clone()));
            }
        }
    }
}

/// Escape a key for use as a JSON Pointer segment (RFC 6901).
pub fn escape(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

/// Merge preset, file and (optionally) a profile.
pub fn resolve(file: &SpecFile, profile: Option<&str>) -> Result<Resolved, Error> {
    resolve_for(file, profile, None)
}

/// As [`resolve`], plus the user's sign-in for the resolved agent.
pub fn resolve_for(
    file: &SpecFile,
    profile: Option<&str>,
    user: Option<crate::auth::User<'_>>,
) -> Result<Resolved, Error> {
    let preset_name = file.preset().to_string();
    let preset = presets::load(&preset_name)
        .ok_or_else(|| Error::Invalid(format!("unknown preset '{preset_name}'")))?;

    let mut value = Value::Object(Map::new());
    let mut origins = BTreeMap::new();

    let preset_layer = Layer::Preset(preset_name.clone());
    merge_into(&mut value, &preset, &preset_layer, "", &mut origins)?;

    // The base file, minus the profile table.
    let mut base = file.raw.clone();
    let profiles = base
        .as_object_mut()
        .and_then(|m| m.shift_remove("profiles"));
    // Record the effective preset even when it came from the default.
    if base.get("preset").is_none() {
        origins.insert("/preset".into(), FieldOrigin::set(&preset_layer));
        value["preset"] = Value::String(preset_name.clone());
    }
    merge_into(&mut value, &base, &Layer::File, "", &mut origins)?;

    if let Some(name) = profile {
        let p =
            profiles
                .as_ref()
                .and_then(|p| p.get(name))
                .ok_or_else(|| Error::UnknownProfile {
                    name: name.to_string(),
                    defined: file.profile_names(),
                })?;
        merge_into(
            &mut value,
            p,
            &Layer::Profile(name.to_string()),
            "",
            &mut origins,
        )?;
    }

    if let Some(user) = user {
        let agent = value["agent"]["name"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let repository = value["github"]["repository"].as_str().map(str::to_string);
        let layers = [
            crate::auth::user_layer(&agent, user),
            repository.and_then(|r| crate::auth::github_layer(&r, user)),
        ];
        for mut layer in layers.into_iter().flatten() {
            // A secret or variable the repo defines itself wins; the user layer
            // only fills in.
            if let Some(mine) = layer.get_mut("secrets").and_then(Value::as_object_mut) {
                mine.retain(|name, _| {
                    value["secrets"].get(name).is_none()
                        && value["agent"]["env"].get(name).is_none()
                });
            }
            merge_into(&mut value, &layer, &Layer::User, "", &mut origins)?;
        }
    }

    fill_builtin_defaults(&mut value, &mut origins);

    Ok(Resolved {
        preset: preset_name,
        profile: profile.map(str::to_string),
        value,
        origins,
    })
}

fn merge_into(
    dst: &mut Value,
    src: &Value,
    layer: &Layer,
    path: &str,
    origins: &mut BTreeMap<String, FieldOrigin>,
) -> Result<(), Error> {
    let Value::Object(src) = src else {
        return Err(Error::Internal(format!(
            "merge source at '{path}' is not an object"
        )));
    };
    if !dst.is_object() {
        *dst = Value::Object(Map::new());
    }
    // Plain keys before `+` keys, so `allow` then `allow+` in the same layer composes.
    let mut keys: Vec<&String> = src.keys().collect();
    keys.sort_by_key(|k| k.ends_with('+'));

    for key in keys {
        let sv = &src[key];
        let dmap = dst.as_object_mut().expect("dst is an object");

        if let Some(base) = key.strip_suffix('+') {
            let child_path = format!("{path}/{}", escape(base));
            let Value::Array(items) = sv else {
                return Err(Error::Invalid(format!("'{path}/{key}' must be a list")));
            };
            let target = dmap
                .entry(base.to_string())
                .or_insert_with(|| Value::Array(vec![]));
            if !target.is_array() {
                return Err(Error::Invalid(format!(
                    "cannot append to non-list '{child_path}'"
                )));
            }
            let arr = target.as_array_mut().expect("checked");
            for item in items {
                if !arr.contains(item) {
                    origins.insert(
                        format!("{child_path}/{}", arr.len()),
                        FieldOrigin::list(layer, ListOp::Append),
                    );
                    arr.push(item.clone());
                }
            }
            let entry = origins
                .entry(child_path)
                .or_insert_with(|| FieldOrigin::list(layer, ListOp::Append));
            entry.layer = layer.clone();
            entry.op = Some(ListOp::Append);
            entry.history.push((layer.clone(), ListOp::Append));
            continue;
        }

        let child_path = format!("{path}/{}", escape(key));
        match (dmap.get_mut(key), sv) {
            (Some(dv @ Value::Object(_)), Value::Object(_)) => {
                merge_into(dv, sv, layer, &child_path, origins)?;
            }
            _ => {
                clear_under(origins, &child_path);
                record(sv, layer, &child_path, origins);
                dmap.insert(key.clone(), sv.clone());
            }
        }
    }
    Ok(())
}

/// Record origins for a value newly set (replaced) by `layer`.
fn record(v: &Value, layer: &Layer, path: &str, origins: &mut BTreeMap<String, FieldOrigin>) {
    match v {
        Value::Object(m) if !m.is_empty() => {
            for (k, child) in m {
                record(child, layer, &format!("{path}/{}", escape(k)), origins);
            }
        }
        Value::Array(items) => {
            let mut o = FieldOrigin::list(layer, ListOp::Replace);
            o.history.push((layer.clone(), ListOp::Replace));
            origins.insert(path.to_string(), o);
            for (i, item) in items.iter().enumerate() {
                let p = format!("{path}/{i}");
                origins.insert(p.clone(), FieldOrigin::list(layer, ListOp::Replace));
                if let Value::Object(_) = item {
                    // Objects inside lists (e.g. preview ports) are attributed as a whole.
                    record_object_leaves(item, layer, &p, origins);
                }
            }
        }
        _ => {
            origins.insert(path.to_string(), FieldOrigin::set(layer));
        }
    }
}

fn record_object_leaves(
    v: &Value,
    layer: &Layer,
    path: &str,
    origins: &mut BTreeMap<String, FieldOrigin>,
) {
    if let Value::Object(m) = v {
        for (k, child) in m {
            let p = format!("{path}/{}", escape(k));
            origins.insert(p.clone(), FieldOrigin::set(layer));
            record_object_leaves(child, layer, &p, origins);
        }
    }
}

/// Remove origins for `path` and everything beneath it.
fn clear_under(origins: &mut BTreeMap<String, FieldOrigin>, path: &str) {
    let prefix = format!("{path}/");
    origins.retain(|k, _| k != path && !k.starts_with(&prefix));
}

/// Defaults that cannot live in presets because they apply per map entry.
fn fill_builtin_defaults(value: &mut Value, origins: &mut BTreeMap<String, FieldOrigin>) {
    let Some(secrets) = value.get_mut("secrets").and_then(Value::as_object_mut) else {
        return;
    };
    for (name, secret) in secrets.iter_mut() {
        let Some(secret) = secret.as_object_mut() else {
            continue;
        };
        let base = format!("/secrets/{}", escape(name));
        let inject = secret
            .entry("inject")
            .or_insert_with(|| Value::Object(Map::new()));
        let Some(inject) = inject.as_object_mut() else {
            continue;
        };
        for (flag, default) in [("headers", true), ("query", false), ("body", false)] {
            if !inject.contains_key(flag) {
                inject.insert(flag.into(), Value::Bool(default));
                origins.insert(
                    format!("{base}/inject/{flag}"),
                    FieldOrigin::set(&Layer::Builtin),
                );
            }
        }
        if !secret.contains_key("hosts") {
            secret.insert("hosts".into(), Value::Array(vec![]));
            let mut o = FieldOrigin::list(&Layer::Builtin, ListOp::Replace);
            o.history.push((Layer::Builtin, ListOp::Replace));
            origins.insert(format!("{base}/hosts"), o);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::load::parse_and_validate;

    fn resolve_text(text: &str, profile: Option<&str>) -> Resolved {
        resolve(&parse_and_validate(text).unwrap(), profile).unwrap()
    }

    const BASE: &str = r#"
version: 1
preset: standard
runtime:
  resources: { cpus: 4 }
network:
  egress:
    allow: [registry.npmjs.org, api.anthropic.com]
profiles:
  local-dev: {}
  ci:
    network: { egress: { allow: [registry.npmjs.org] } }
  extra:
    network: { egress: { allow+: [github.com, api.anthropic.com] } }
"#;

    #[test]
    fn preset_then_file() {
        let r = resolve_text(BASE, None);
        assert_eq!(r.value["runtime"]["resources"]["cpus"], 4);
        assert_eq!(
            r.origin("/runtime/resources/cpus").unwrap().layer,
            Layer::File
        );
        // Untouched sibling keeps the preset value and origin.
        assert_eq!(r.value["runtime"]["resources"]["memory"], "4Gi");
        assert_eq!(
            r.origin("/runtime/resources/memory").unwrap().layer,
            Layer::Preset("standard".into())
        );
        assert!(r.value.get("profiles").is_none());
    }

    #[test]
    fn profile_list_replaces() {
        let r = resolve_text(BASE, Some("ci"));
        assert_eq!(
            r.value["network"]["egress"]["allow"],
            serde_json::json!(["registry.npmjs.org"])
        );
        let o = r.origin("/network/egress/allow").unwrap();
        assert_eq!(o.layer, Layer::Profile("ci".into()));
        assert_eq!(o.op, Some(ListOp::Replace));
        // No stale origin for the dropped second element.
        assert!(r.origin("/network/egress/allow/1").is_none());
    }

    #[test]
    fn profile_list_appends_without_duplicates() {
        let r = resolve_text(BASE, Some("extra"));
        assert_eq!(
            r.value["network"]["egress"]["allow"],
            serde_json::json!(["registry.npmjs.org", "api.anthropic.com", "github.com"])
        );
        let list = r.origin("/network/egress/allow").unwrap();
        assert_eq!(list.op, Some(ListOp::Append));
        assert_eq!(
            list.history,
            vec![
                (Layer::File, ListOp::Replace),
                (Layer::Profile("extra".into()), ListOp::Append)
            ]
        );
        assert_eq!(
            r.origin("/network/egress/allow/0").unwrap().layer,
            Layer::File
        );
        assert_eq!(
            r.origin("/network/egress/allow/2").unwrap(),
            &FieldOrigin::list(&Layer::Profile("extra".into()), ListOp::Append)
        );
    }

    #[test]
    fn file_can_append_to_preset_list() {
        let r = resolve_text("version: 1\nworkspace: { protected+: [.envrc] }\n", None);
        assert_eq!(
            r.value["workspace"]["protected"],
            serde_json::json!([".git/hooks", ".git/config", ".envrc"])
        );
        assert_eq!(
            r.origin("/workspace/protected/0").unwrap().layer,
            Layer::Preset("standard".into())
        );
        assert_eq!(
            r.origin("/workspace/protected/2").unwrap().layer,
            Layer::File
        );
    }

    #[test]
    fn same_layer_plain_then_append() {
        let r = resolve_text(
            "version: 1\nnetwork: { egress: { allow+: [b.com], allow: [a.com] } }\n",
            None,
        );
        assert_eq!(
            r.value["network"]["egress"]["allow"],
            serde_json::json!(["a.com", "b.com"])
        );
    }

    #[test]
    fn explicit_empty_list_opts_out() {
        let r = resolve_text("version: 1\nworkspace: { protected: [] }\n", None);
        assert_eq!(r.value["workspace"]["protected"], serde_json::json!([]));
        assert_eq!(r.origin("/workspace/protected").unwrap().layer, Layer::File);
    }

    #[test]
    fn unknown_profile_lists_defined() {
        let f = parse_and_validate(BASE).unwrap();
        let err = resolve(&f, Some("nope")).unwrap_err().to_string();
        assert!(err.contains("local-dev, ci, extra"), "{err}");
    }

    #[test]
    fn preset_choice_and_default() {
        let r = resolve_text("version: 1\n", None);
        assert_eq!(r.value["preset"], "standard");
        assert_eq!(
            r.origin("/preset").unwrap().layer,
            Layer::Preset("standard".into())
        );
        let r = resolve_text("version: 1\npreset: open\n", None);
        assert_eq!(r.value["network"]["egress"]["default"], "allow");
        assert_eq!(r.origin("/preset").unwrap().layer, Layer::File);
    }

    #[test]
    fn secret_defaults_are_builtin() {
        let r = resolve_text(
            "version: 1\nsecrets: { K: { from: 'env://K', hosts: [a.com], inject: { body: true } } }\n",
            None,
        );
        assert_eq!(
            r.value["secrets"]["K"]["inject"],
            serde_json::json!({"body": true, "headers": true, "query": false})
        );
        assert_eq!(
            r.origin("/secrets/K/inject/body").unwrap().layer,
            Layer::File
        );
        assert_eq!(
            r.origin("/secrets/K/inject/headers").unwrap().layer,
            Layer::Builtin
        );
    }

    #[test]
    fn scalar_replacing_list_clears_old_origins() {
        let r = resolve_text(
            "version: 1\npreview: { ports: [3000] }\nprofiles: { p: { preview: { ports: auto } } }\n",
            Some("p"),
        );
        assert_eq!(r.value["preview"]["ports"], "auto");
        assert!(r.origin("/preview/ports/0").is_none());
    }
}
