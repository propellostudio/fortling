//! Setting fields of an `agent.yaml` without losing its comments (M7).
//!
//! The settings form sends [`Change`]s: a path into the file (`["runtime",
//! "isolation"]`) and a new value, or none to remove the field so the preset
//! decides again. [`apply`] edits the text line by line:
//!
//! - a scalar replaces the value on its line, keeping the line's comment;
//! - a block list keeps the lines (and comments) of the items that stay,
//!   drops removed ones and adds new ones after the last item;
//! - a missing field is added under its parent, or replaces a commented-out
//!   template line for it (`# isolation: container  # ...` in `fortling init`'s
//!   file), keeping that line's trailing comment. For a field inside a
//!   commented-out `# section: { ... }`, only that field becomes set;
//! - a removed field takes its lines with it; a section left empty becomes
//!   `{}` so the comments under it stay;
//! - anything in flow style (`{ ... }`) on the way is rewritten as a block.
//!
//! Every result is checked: it must validate against the schema, and parsed it
//! must equal the old file with exactly these changes applied. Otherwise the
//! edit is refused rather than written.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::Error;

/// One field to set (`value`) or remove (`value: None`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Change {
    pub path: Vec<String>,
    #[serde(default)]
    pub value: Option<Value>,
}

/// Apply `changes` to `text`. See the module docs.
pub fn apply(text: &str, changes: &[Change]) -> Result<String, Error> {
    let original = crate::load::parse_and_validate(text)
        .map_err(|e| {
            Error::Invalid(format!(
                "agent.yaml does not validate now ({e}); fix it by hand first"
            ))
        })?
        .raw;
    let mut expected = original.clone();
    let mut doc = Doc::new(text);
    for c in changes {
        if c.path.is_empty() || c.path.iter().any(|p| p.is_empty()) {
            return Err(Error::Invalid("empty field path".into()));
        }
        if c.path[0] == "version" {
            return Err(Error::Invalid("version cannot be changed".into()));
        }
        set_json(&mut expected, &c.path, c.value.clone());
        doc.set(&c.path, c.value.as_ref())?;
    }
    let after = doc.text();
    let parsed = crate::load::parse(&after).map_err(|e| by_hand(&e.to_string()))?;
    crate::load::validate_value(&parsed)?;
    if parsed != expected {
        return Err(by_hand("the edit did not come out as intended"));
    }
    Ok(after)
}

fn by_hand(why: &str) -> Error {
    Error::Invalid(format!(
        "could not make this change while keeping the file's layout ({why}); edit agent.yaml by hand"
    ))
}

/// `doc` with `value` at `path` (or the field removed); an emptied object stays `{}`.
fn set_json(doc: &mut Value, path: &[String], value: Option<Value>) {
    if value.is_none() {
        // Removing: never create the parents on the way.
        let mut cur = &mut *doc;
        for k in &path[..path.len() - 1] {
            match cur.get_mut(k) {
                Some(next) => cur = next,
                None => return,
            }
        }
        if let Some(m) = cur.as_object_mut() {
            m.shift_remove(&path[path.len() - 1]);
        }
        return;
    }
    let mut cur = doc;
    for k in &path[..path.len() - 1] {
        if !cur.is_object() {
            *cur = Value::Object(Map::new());
        }
        cur = cur
            .as_object_mut()
            .expect("object")
            .entry(k.clone())
            .or_insert_with(|| Value::Object(Map::new()));
    }
    if !cur.is_object() {
        *cur = Value::Object(Map::new());
    }
    let last = &path[path.len() - 1];
    let m = cur.as_object_mut().expect("object");
    match value {
        Some(v) => {
            m.insert(last.clone(), v);
        }
        None => {
            m.shift_remove(last);
        }
    }
}

// ---- the line editor --------------------------------------------------------

struct Doc {
    lines: Vec<String>,
    trailing_newline: bool,
}

fn indent_of(l: &str) -> usize {
    l.len() - l.trim_start_matches(' ').len()
}

/// Where a line's comment starts (outside quotes), if it has one.
fn comment_at(l: &str) -> Option<usize> {
    let (mut sq, mut dq) = (false, false);
    let b = l.as_bytes();
    for (i, &c) in b.iter().enumerate() {
        match c {
            b'\'' if !dq => sq = !sq,
            b'"' if !sq => dq = !dq,
            b'#' if !sq && !dq && (i == 0 || b[i - 1] == b' ' || b[i - 1] == b'\t') => {
                return Some(i);
            }
            _ => {}
        }
    }
    None
}

fn code(l: &str) -> &str {
    match comment_at(l) {
        Some(i) => &l[..i],
        None => l,
    }
}

/// The comment of a line with the spaces before it, e.g. `  # npm`.
fn tail_comment(l: &str) -> &str {
    match comment_at(l) {
        Some(i) => {
            let start = l[..i].trim_end().len();
            &l[start..]
        }
        None => "",
    }
}

fn meaningful(l: &str) -> bool {
    !code(l).trim().is_empty()
}

fn is_item(l: &str) -> bool {
    let t = code(l).trim_start();
    t == "-" || t.starts_with("- ")
}

/// If `line` is the key `key` at indent `ind`, the text after its colon.
fn key_rest<'a>(line: &'a str, ind: usize, key: &str) -> Option<&'a str> {
    if indent_of(line) != ind {
        return None;
    }
    let t = &line[ind..];
    for k in [key.to_string(), format!("\"{key}\""), format!("'{key}'")] {
        if let Some(r) = t.strip_prefix(k.as_str())
            && let Some(r) = r.strip_prefix(':')
            && (r.is_empty() || r.starts_with(' ') || r.starts_with('\t'))
        {
            return Some(r);
        }
    }
    None
}

fn key_text(k: &str) -> String {
    if !k.is_empty()
        && k.chars()
            .all(|c| c.is_ascii_alphanumeric() || "_.+-".contains(c))
        && !k.starts_with('-')
    {
        k.to_string()
    } else {
        serde_json::to_string(k).expect("string")
    }
}

/// A scalar as YAML on one line, or `None` if it needs more.
pub(crate) fn scalar_text(v: &Value) -> Option<String> {
    match v {
        Value::Null => Some("null".into()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) => {
            let y = serde_yaml_ng::to_string(s).ok()?;
            let y = y.trim_end();
            if y.contains('\n') {
                Some(serde_json::to_string(s).expect("string"))
            } else {
                Some(y.to_string())
            }
        }
        _ => None,
    }
}

/// A scalar safe inside `[...]`.
fn flow_item(v: &Value) -> Option<String> {
    let t = scalar_text(v)?;
    if t.chars().any(|c| ",[]{}#&*!|>%@`".contains(c))
        && !t.starts_with('"')
        && !t.starts_with('\'')
    {
        Some(serde_json::to_string(v).expect("json"))
    } else {
        Some(t)
    }
}

/// `[a, b]` for a short list of scalars.
fn flow_list(items: &[Value]) -> Option<String> {
    let parts: Option<Vec<String>> = items.iter().map(flow_item).collect();
    let s = format!("[{}]", parts?.join(", "));
    (s.len() <= 72).then_some(s)
}

/// What goes after `key:` on one line, if the value fits there.
fn inline_text(v: &Value) -> Option<String> {
    match v {
        Value::Array(a) if a.is_empty() => Some("[]".into()),
        Value::Object(o) if o.is_empty() => Some("{}".into()),
        Value::Array(a) => flow_list(a),
        Value::Object(_) => None,
        v => scalar_text(v),
    }
}

/// `value` as block YAML lines, each indented by `ind`: objects key by key
/// (short lists in flow style), anything else as serde_yaml writes it.
fn block_lines(v: &Value, ind: usize) -> Vec<String> {
    if let Value::Object(o) = v {
        return o
            .iter()
            .flat_map(|(k, v)| key_lines(k, v, ind, ""))
            .collect();
    }
    let y = serde_yaml_ng::to_string(v).unwrap_or_default();
    let pad = " ".repeat(ind);
    y.lines().map(|l| format!("{pad}{l}")).collect()
}

/// `key: value` (one line) or `key:` plus block lines.
fn key_lines(key: &str, v: &Value, ind: usize, comment: &str) -> Vec<String> {
    let pad = " ".repeat(ind);
    match inline_text(v) {
        Some(t) => vec![format!("{pad}{}: {t}{comment}", key_text(key))],
        None => {
            let mut out = vec![format!("{pad}{}:{comment}", key_text(key))];
            out.extend(block_lines(v, ind + 2));
            out
        }
    }
}

impl Doc {
    fn new(text: &str) -> Self {
        Self {
            lines: text.lines().map(str::to_string).collect(),
            trailing_newline: text.ends_with('\n') || text.is_empty(),
        }
    }

    fn text(&self) -> String {
        let mut t = self.lines.join("\n");
        if self.trailing_newline {
            t.push('\n');
        }
        t
    }

    /// Exclusive end of the block under key line `k` (trailing blank and
    /// comment lines excluded: they belong to what follows).
    fn block_end(&self, k: usize) -> usize {
        let ind = indent_of(&self.lines[k]);
        let mut end = k + 1;
        while end < self.lines.len() {
            let l = &self.lines[end];
            if !meaningful(l) || indent_of(l) > ind || (indent_of(l) == ind && is_item(l)) {
                end += 1;
            } else {
                break;
            }
        }
        while end > k + 1 && !meaningful(&self.lines[end - 1]) {
            end -= 1;
        }
        end
    }

    /// The child range of a container: the whole document, or key line `k`'s block.
    fn range(&self, parent: Option<usize>) -> (usize, usize) {
        match parent {
            None => (0, self.lines.len()),
            Some(k) => (k + 1, self.block_end(k)),
        }
    }

    fn child_indent(&self, parent: Option<usize>) -> usize {
        let (s, e) = self.range(parent);
        (s..e)
            .filter(|&i| meaningful(&self.lines[i]))
            .map(|i| indent_of(&self.lines[i]))
            .min()
            .unwrap_or_else(|| parent.map(|k| indent_of(&self.lines[k]) + 2).unwrap_or(0))
    }

    fn inline(&self, k: usize, key: &str) -> String {
        let l = &self.lines[k];
        let rest = key_rest(l, indent_of(l), key).unwrap_or("");
        code(rest).trim().to_string()
    }

    fn set(&mut self, path: &[String], value: Option<&Value>) -> Result<(), Error> {
        let mut parent: Option<usize> = None;
        for (i, key) in path.iter().enumerate() {
            if let Some(k) = parent {
                let pkey = &path[i - 1];
                let inline = self.inline(k, pkey);
                if inline == "{}" {
                    // `section: {}` → `section:` with a block under it.
                    let l = self.lines[k].clone();
                    self.lines[k] = format!(
                        "{}{}:{}",
                        " ".repeat(indent_of(&l)),
                        key_text(pkey),
                        tail_comment(&l)
                    );
                } else if !inline.is_empty() {
                    return self.rewrite(k, &path[..i], &path[i..], value);
                }
            }
            let ci = self.child_indent(parent);
            let (s, e) = self.range(parent);
            match (s..e).find(|&j| key_rest(&self.lines[j], ci, key).is_some()) {
                Some(j) => parent = Some(j),
                None => {
                    if let Some(v) = value {
                        self.insert(parent, ci, &path[i..], v);
                    }
                    return Ok(());
                }
            }
        }
        let k = parent.expect("non-empty path");
        self.set_at(k, &path[path.len() - 1], value)
    }

    /// Replace a flow-style (or otherwise inline) section at `k` with a block
    /// rendering of its new value.
    fn rewrite(
        &mut self,
        k: usize,
        at: &[String],
        rest: &[String],
        value: Option<&Value>,
    ) -> Result<(), Error> {
        let mut current = crate::load::parse(&self.text()).map_err(|e| by_hand(&e.to_string()))?;
        for p in at {
            current = current.get(p).cloned().unwrap_or(Value::Object(Map::new()));
        }
        set_json(&mut current, rest, value.cloned());
        let l = self.lines[k].clone();
        let end = self.block_end(k);
        let new = key_lines(&at[at.len() - 1], &current, indent_of(&l), tail_comment(&l));
        self.lines.splice(k..end, new);
        Ok(())
    }

    fn set_at(&mut self, k: usize, key: &str, value: Option<&Value>) -> Result<(), Error> {
        let l = self.lines[k].clone();
        let ind = indent_of(&l);
        let comment = tail_comment(&l).to_string();
        let end = self.block_end(k);
        let Some(v) = value else {
            self.lines.drain(k..end);
            self.close_empty_parent(k, ind);
            return Ok(());
        };
        let inline = self.inline(k, key);
        if let Value::Array(new) = v
            && inline.is_empty()
            && (k + 1..end).any(|i| is_item(&self.lines[i]))
            && new.iter().all(|x| scalar_text(x).is_some())
            && self.merge_items(k, end, new)
        {
            return Ok(());
        }
        let lines = key_lines(key, v, ind, &comment);
        self.lines.splice(k..end, lines);
        Ok(())
    }

    /// Keep the item lines of a block list that stay, drop the others, add
    /// new items after the last one. False if the order changed (the caller
    /// rewrites the list).
    fn merge_items(&mut self, k: usize, end: usize, new: &[Value]) -> bool {
        let items: Vec<(usize, Option<Value>)> = (k + 1..end)
            .filter(|&i| is_item(&self.lines[i]))
            .map(|i| {
                let t = code(&self.lines[i]).trim_start();
                let t = t.strip_prefix('-').unwrap_or("").trim();
                (i, serde_yaml_ng::from_str::<Value>(t).ok())
            })
            .collect();
        if items.iter().any(|(_, v)| v.is_none()) {
            return false;
        }
        let kept: Vec<&(usize, Option<Value>)> = items
            .iter()
            .filter(|(_, v)| new.contains(v.as_ref().expect("checked")))
            .collect();
        let kept_vals: Vec<&Value> = kept
            .iter()
            .map(|(_, v)| v.as_ref().expect("checked"))
            .collect();
        if new.len() < kept_vals.len()
            || new[..kept_vals.len()].iter().collect::<Vec<_>>() != kept_vals
        {
            return false;
        }
        if new.is_empty() {
            return false; // `key: []` is clearer than an empty block
        }
        let prefix_line = &self.lines[items[0].0];
        let prefix = &prefix_line[..indent_of(prefix_line)];
        let added: Vec<String> = new[kept_vals.len()..]
            .iter()
            .map(|v| format!("{prefix}- {}", scalar_text(v).expect("scalar")))
            .collect();
        let insert_at = kept.last().map(|(i, _)| i + 1).unwrap_or(items[0].0);
        let removed: Vec<usize> = items
            .iter()
            .filter(|(_, v)| !new.contains(v.as_ref().expect("checked")))
            .map(|(i, _)| *i)
            .collect();
        // Insert first (indices after insert_at shift), then remove from the end.
        let n_added = added.len();
        self.lines.splice(insert_at..insert_at, added);
        for &i in removed.iter().rev() {
            let i = if i >= insert_at { i + n_added } else { i };
            self.lines.remove(i);
        }
        true
    }

    /// After removing the key that was at line `k` (indent `ind`): if its
    /// parent section has nothing left, make it `{}` so it stays an object.
    fn close_empty_parent(&mut self, k: usize, ind: usize) {
        if ind == 0 {
            return;
        }
        let Some(p) = (0..k)
            .rev()
            .find(|&i| meaningful(&self.lines[i]) && indent_of(&self.lines[i]) < ind)
        else {
            return;
        };
        let l = self.lines[p].clone();
        let c = code(&l).trim_end();
        if !c.ends_with(':') || is_item(&l) {
            return;
        }
        let end = self.block_end(p);
        if (p + 1..end).any(|i| meaningful(&self.lines[i])) {
            return;
        }
        self.lines[p] = format!("{c} {{}}{}", tail_comment(&l));
    }

    /// Add `rest` (the missing part of the path) under `parent`, at indent `ci`.
    fn insert(&mut self, parent: Option<usize>, ci: usize, rest: &[String], v: &Value) {
        let (s, e) = self.range(parent);
        // A commented-out template line for this key: uncomment it in place.
        // Without a value on it (`# secrets:`), it heads a commented block: a
        // field inside that is added below instead.
        let (first, deeper) = rest.split_first().expect("non-empty path");
        let nested = deeper.iter().rev().fold(v.clone(), |v, k| {
            Value::Object(Map::from_iter([(k.clone(), v)]))
        });
        if (!deeper.is_empty() || inline_text(v).is_some())
            && let Some(j) = (s..self.lines.len().min(e.max(s) + 64))
                .take_while(|&j| j < self.lines.len())
                .find(|&j| {
                    let l = &self.lines[j];
                    indent_of(l) == ci
                        && l[ci..]
                            .strip_prefix("# ")
                            .and_then(|r| r.strip_prefix(&format!("{first}:")))
                            .is_some_and(|r| {
                                (r.is_empty() || r.starts_with(' '))
                                    && (deeper.is_empty() || !code(r).trim().is_empty())
                            })
                        && (j < e || parent.is_none() || self.within_parent(parent, j))
                })
        {
            let old = self.lines[j][ci + 2..].to_string();
            let tail = tail_comment(&old).to_string();
            let new = key_lines(first, &nested, ci, &tail);
            self.lines.splice(j..=j, new);
            return;
        }
        let mut lines = vec![];
        for (d, key) in rest[..rest.len() - 1].iter().enumerate() {
            lines.push(format!("{}{}:", " ".repeat(ci + 2 * d), key_text(key)));
        }
        lines.extend(key_lines(
            &rest[rest.len() - 1],
            v,
            ci + 2 * (rest.len() - 1),
            "",
        ));
        let at = match parent {
            Some(k) if e == k + 1 => k + 1,
            _ => {
                // After the last meaningful line of the container, and after
                // the comment lines indented under it (they belong to it).
                let mut at = (s..e)
                    .rev()
                    .find(|&i| meaningful(&self.lines[i]))
                    .map(|i| i + 1)
                    .unwrap_or(e);
                while at < self.lines.len()
                    && !meaningful(&self.lines[at])
                    && indent_of(&self.lines[at]) > ci
                    && !self.lines[at].trim().is_empty()
                {
                    at += 1;
                }
                at
            }
        };
        self.lines.splice(at..at, lines);
    }

    /// Whether line `j` (a comment) sits inside `parent`'s section: before
    /// the next line at the parent's indent or less.
    fn within_parent(&self, parent: Option<usize>, j: usize) -> bool {
        let Some(k) = parent else { return true };
        let ind = indent_of(&self.lines[k]);
        (k + 1..j).all(|i| !meaningful(&self.lines[i]) || indent_of(&self.lines[i]) > ind) && j > k
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn set(path: &str, v: Value) -> Change {
        Change {
            path: path.split('.').map(str::to_string).collect(),
            value: Some(v),
        }
    }
    fn unset(path: &str) -> Change {
        Change {
            path: path.split('.').map(str::to_string).collect(),
            value: None,
        }
    }
    fn changed(a: &str, b: &str) -> Vec<String> {
        crate::edit::diff(a, b, 0)
            .into_iter()
            .filter(|d| d.op != '…')
            .map(|d| format!("{}{}", d.op, d.text))
            .collect()
    }
    fn template() -> String {
        let d = crate::init::Detection {
            stacks: vec![crate::init::Stack::Node],
            frameworks: vec![],
            registries: vec!["registry.npmjs.org".into()],
            ..Default::default()
        };
        crate::init::render(
            &d,
            "claude-code",
            crate::catalog::builtin().agent("claude-code").unwrap(),
            &crate::init::Choices::detected(&d),
        )
        .unwrap()
    }

    #[test]
    fn a_github_repository_can_be_added_and_removed() {
        let change = |value: Option<&str>| Change {
            path: vec!["github".into(), "repository".into()],
            value: value.map(Value::from),
        };
        let repository = |text: &str| {
            let spec = crate::resolve(text, None).unwrap().1;
            spec.github.repository
        };
        let added = apply("version: 1\n", &[change(Some("octo/demo"))]).unwrap();
        assert_eq!(repository(&added).as_deref(), Some("octo/demo"));
        let removed = apply(&added, &[change(None)]).unwrap();
        assert_eq!(repository(&removed), None);
    }

    #[test]
    fn scalars_keep_their_comments() {
        let t = template();
        let after = apply(&t, &[set("preset", json!("strict"))]).unwrap();
        assert_eq!(
            changed(&t, &after),
            [
                "-preset: standard        # strict | standard | open",
                "+preset: strict        # strict | standard | open"
            ]
        );
        let after = apply(&t, &[set("runtime.image", json!("base/go-1.25"))]).unwrap();
        assert_eq!(
            changed(&t, &after),
            ["-  image: base/node-24", "+  image: base/go-1.25"]
        );
    }

    #[test]
    fn commented_template_lines_are_uncommented() {
        let t = template();
        let after = apply(&t, &[set("runtime.isolation", json!("gvisor"))]).unwrap();
        assert_eq!(
            changed(&t, &after),
            [
                "-  # isolation: container  # standard: container; strict: gvisor (Linux only)",
                "+  isolation: gvisor  # standard: container; strict: gvisor (Linux only)"
            ]
        );
        let after = apply(&t, &[set("network.egress.default", json!("allow"))]).unwrap();
        assert_eq!(
            changed(&t, &after),
            [
                "-    # default: deny     # the preset blocks everything not allowed below",
                "+    default: allow     # the preset blocks everything not allowed below"
            ]
        );
    }

    #[test]
    fn block_lists_keep_unchanged_items() {
        let t = "version: 1\nnetwork:\n  egress:\n    allow:\n      - a.com   # first\n      - b.com\n      - c.com\n";
        let after = apply(
            t,
            &[set(
                "network.egress.allow",
                json!(["a.com", "c.com", "d.com"]),
            )],
        )
        .unwrap();
        assert_eq!(changed(t, &after), ["-      - b.com", "+      - d.com"]);
        assert!(after.contains("a.com   # first"));
        // Reordered: rewritten.
        let after = apply(t, &[set("network.egress.allow", json!(["c.com", "a.com"]))]).unwrap();
        assert_eq!(
            crate::load::parse(&after).unwrap()["network"]["egress"]["allow"],
            json!(["c.com", "a.com"])
        );
        // Emptied: `[]`.
        let after = apply(t, &[set("network.egress.allow", json!([]))]).unwrap();
        assert!(after.contains("    allow: []"), "{after}");
    }

    #[test]
    fn new_fields_go_under_their_section() {
        let t = template();
        let after = apply(
            &t,
            &[
                set("agent.env.DEBUG", json!("1")),
                set("runtime.resources.timeout", json!("8h")),
                set(
                    "secrets.NPM_TOKEN",
                    json!({"from": "keychain://fortling/npm-token", "hosts": ["registry.npmjs.org"]}),
                ),
            ],
        )
        .unwrap();
        let v = crate::load::parse(&after).unwrap();
        assert_eq!(v["agent"]["env"]["DEBUG"], "1");
        assert_eq!(v["runtime"]["resources"]["timeout"], "8h");
        assert_eq!(
            v["secrets"]["NPM_TOKEN"]["hosts"],
            json!(["registry.npmjs.org"])
        );
        // The commented resources line became a block with only what was set.
        assert!(
            after.contains(
                "  resources:  # what is not set here follows the preset\n    timeout: 8h\n"
            ),
            "{after}"
        );
        assert!(!after.contains("# resources:"), "{after}");
        assert!(after.contains("# secrets:"), "{after}");
        assert!(after.contains("# Lines commented out below show what the preset sets."));
    }

    #[test]
    fn removing_returns_a_field_to_the_preset() {
        let t = "version: 1\nruntime:\n  # the image\n  image: base/node-24\n  isolation: gvisor  # strict\npreview:\n  ports: auto\n";
        let after = apply(t, &[unset("runtime.isolation")]).unwrap();
        assert_eq!(changed(t, &after), ["-  isolation: gvisor  # strict"]);
        let after = apply(&after, &[unset("runtime.image")]).unwrap();
        assert!(
            after.starts_with("version: 1\nruntime: {}\n  # the image\npreview:"),
            "{after}"
        );
        // Removing what is not there changes nothing.
        assert_eq!(apply(t, &[unset("agent.version")]).unwrap(), t);
    }

    #[test]
    fn invalid_values_are_refused() {
        let t = template();
        let e = apply(&t, &[set("runtime.isolation", json!("microvm"))]).unwrap_err();
        assert!(e.to_string().contains("isolation"), "{e}");
        assert!(apply(&t, &[set("version", json!(2))]).is_err());
        assert!(apply(&t, &[set("runtime.resources.memory", json!("lots"))]).is_err());
        assert!(apply("version: 1\nbogus: 1\n", &[set("preset", json!("strict"))]).is_err());
    }

    #[test]
    fn profiles_are_fields_too() {
        let t = template();
        let after = apply(
            &t,
            &[set("profiles.local-dev.runtime.isolation", json!("gvisor"))],
        )
        .unwrap();
        let v = crate::load::parse(&after).unwrap();
        assert_eq!(v["profiles"]["local-dev"]["runtime"]["isolation"], "gvisor");
        assert!(
            after.contains("  local-dev:\n    runtime:\n      isolation: gvisor\n"),
            "{after}"
        );
    }

    #[test]
    fn every_field_can_be_set_and_removed_in_any_layout() {
        let flow = "version: 1\nagent: { name: custom, command: [bash] }\nruntime: { image: base/node-24, resources: { cpus: 1 } }\nnetwork: { egress: { allow: [a.com] } }\npreview: { ports: auto }\nprofiles: { ci: { runtime: { isolation: gvisor } } }\n";
        let minimal = "version: 1\n";
        let fields: Vec<(&str, Value)> = vec![
            ("preset", json!("open")),
            ("agent.name", json!("codex")),
            ("agent.version", json!("1.2.3")),
            ("agent.command", json!(["sh", "-c", "x"])),
            ("agent.env.FOO", json!("bar baz")),
            ("runtime.driver", json!("docker")),
            ("runtime.isolation", json!("gvisor")),
            ("runtime.image", json!("base/python-3.13")),
            ("runtime.resources.cpus", json!(1.5)),
            ("runtime.resources.memory", json!("2Gi")),
            ("runtime.resources.timeout", json!("30m")),
            ("workspace.mount", json!("..")),
            ("workspace.readonly", json!(["../shared"])),
            ("workspace.protected", json!([])),
            ("network.egress.default", json!("allow")),
            ("network.egress.privateNetworks", json!("allow")),
            ("network.egress.allow", json!(["x.com", "*.y.org"])),
            ("secrets.GH_TOKEN.from", json!("env://GH_TOKEN")),
            ("secrets.GH_TOKEN.inject.body", json!(true)),
            ("preview.ports", json!([3000, 5173])),
            ("preview.rewriteHost", json!(false)),
            (
                "profiles.ci.network.egress.allow",
                json!(["ci.example.com"]),
            ),
        ];
        for text in [template(), flow.to_string(), minimal.to_string()] {
            for (path, v) in &fields {
                let after = apply(&text, &[set(path, v.clone())])
                    .unwrap_or_else(|e| panic!("set {path} on:\n{text}\n{e}"));
                let back = apply(&after, &[unset(path)])
                    .unwrap_or_else(|e| panic!("unset {path} on:\n{after}\n{e}"));
                assert!(crate::load::parse_and_validate(&back).is_ok(), "{back}");
            }
            // All at once.
            let all: Vec<Change> = fields.iter().map(|(p, v)| set(p, v.clone())).collect();
            apply(&text, &all).unwrap_or_else(|e| panic!("all on:\n{text}\n{e}"));
        }
    }

    #[test]
    fn strings_that_look_like_other_things_are_quoted() {
        let t = "version: 1\nagent:\n  name: custom\n  command: [bash]\n";
        for s in ["yes", "1.0", "a: b", "# x", "null", "x,y", "[a]"] {
            let after = apply(
                t,
                &[
                    set("agent.env.V", json!(s)),
                    set("agent.command", json!(["sh", s])),
                ],
            )
            .unwrap();
            let v = crate::load::parse(&after).unwrap();
            assert_eq!(v["agent"]["env"]["V"], s, "{after}");
            assert_eq!(v["agent"]["command"], json!(["sh", s]), "{after}");
        }
    }
}
