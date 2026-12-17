//! Built-in security presets. A preset is the first merge layer and also carries the
//! built-in defaults for every field, so the resolved view always has an origin.

use serde_json::Value;

pub const DEFAULT: &str = "standard";
pub const NAMES: [&str; 3] = ["strict", "standard", "open"];

const STRICT: &str = include_str!("presets/strict.yaml");
const STANDARD: &str = include_str!("presets/standard.yaml");
const OPEN: &str = include_str!("presets/open.yaml");

/// The YAML source of a preset.
pub fn source(name: &str) -> Option<&'static str> {
    match name {
        "strict" => Some(STRICT),
        "standard" => Some(STANDARD),
        "open" => Some(OPEN),
        _ => None,
    }
}

/// A preset as JSON. Panics only if an embedded preset is malformed, which the
/// tests below rule out.
pub fn load(name: &str) -> Option<Value> {
    source(name).map(|s| crate::load::parse(s).expect("embedded preset parses"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_preset_is_schema_valid() {
        for name in NAMES {
            let mut v = load(name).unwrap();
            v.as_object_mut()
                .unwrap()
                .insert("version".into(), 1.into());
            crate::load::validate_value(&v).unwrap_or_else(|e| panic!("preset {name}: {e}"));
        }
    }

    #[test]
    fn presets_are_ordered_by_strictness() {
        let egress = |n| load(n).unwrap()["network"]["egress"]["default"].clone();
        assert_eq!(egress("strict"), "deny");
        assert_eq!(egress("standard"), "deny");
        assert_eq!(egress("open"), "allow");
        assert_eq!(load("strict").unwrap()["runtime"]["isolation"], "gvisor");
        for name in NAMES {
            let protected = &load(name).unwrap()["workspace"]["protected"];
            assert!(
                protected
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|p| p == ".git/hooks"),
                "{name}"
            );
        }
    }
}
