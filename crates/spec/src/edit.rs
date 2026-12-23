//! Small, comment-preserving edits to an `agent.yaml` (M6: "allow this host").
//!
//! The edit is made on the text, not by re-serializing, so comments and layout
//! stay as they are. Every result is checked by resolving it: if the edit does
//! not do exactly what it says (the host allowed, nothing else changed), it is
//! refused and the person is asked to edit the file by hand.

use crate::Error;

/// Add `host` to `network.egress.allow` in the base of the file (not in a
/// profile). `profile` is the profile the session runs with: the result must
/// allow the host with it too.
pub fn allow_host(text: &str, host: &str, profile: Option<&str>) -> Result<String, Error> {
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if !fortling_catalog::valid_host(&host) {
        return Err(Error::Invalid(format!(
            "'{host}' is not a host name fortling can allow"
        )));
    }
    let (_, before, _) = crate::resolve(text, profile)?;
    if before.network.egress.allow.contains(&host) {
        return Err(Error::Invalid(format!("{host} is already allowed")));
    }
    let after = insert(text, &host).ok_or_else(|| {
        Error::Invalid(
            "could not find where to add the host in this agent.yaml; add it to network.egress.allow by hand"
                .into(),
        )
    })?;
    let (_, resolved, _) = crate::resolve(&after, profile).map_err(|e| {
        Error::Invalid(format!(
            "the edit would not validate ({e}); add {host} to network.egress.allow by hand"
        ))
    })?;
    let mut expected = before.clone();
    expected.network.egress.allow.push(host.clone());
    if resolved != expected {
        let why = if profile.is_some() && !resolved.network.egress.allow.contains(&host) {
            format!(
                "profile {} sets its own network.egress.allow; add {host} there by hand",
                profile.unwrap_or_default()
            )
        } else {
            format!("add {host} to network.egress.allow by hand")
        };
        return Err(Error::Invalid(format!(
            "the edit would change more than the allow list; {why}"
        )));
    }
    Ok(after)
}

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

/// Content of a line without a trailing comment (good enough for keys and
/// flow lists of host names, which contain no '#').
fn code(line: &str) -> &str {
    match line.find(" #") {
        Some(i) => &line[..i],
        None if line.trim_start().starts_with('#') => "",
        None => line,
    }
}

fn is_meaningful(line: &str) -> bool {
    !code(line).trim().is_empty()
}

/// The lines (start, end exclusive) of the block under the key at `at`.
fn block(lines: &[&str], at: usize) -> (usize, usize) {
    let ind = indent_of(lines[at]);
    let mut end = at + 1;
    while end < lines.len() && (!is_meaningful(lines[end]) || indent_of(lines[end]) > ind) {
        end += 1;
    }
    // Trailing blank or comment lines belong to what follows.
    while end > at + 1 && !is_meaningful(lines[end - 1]) {
        end -= 1;
    }
    (at + 1, end)
}

/// Find a key line `key:` among `range` at the smallest indent there.
fn find_key(lines: &[&str], range: (usize, usize), key: &str) -> Option<usize> {
    let ind = (range.0..range.1)
        .filter(|&i| is_meaningful(lines[i]))
        .map(|i| indent_of(lines[i]))
        .min()?;
    (range.0..range.1).find(|&i| {
        indent_of(lines[i]) == ind
            && code(lines[i])
                .trim_start()
                .strip_prefix(key)
                .is_some_and(|r| r.starts_with(':'))
    })
}

/// Add `host` to a one-line flow list `[...]` after `key:` on `line`.
fn add_to_flow(line: &str, key: &str, host: &str) -> Option<String> {
    let k = line.find(&format!("{key}:"))?;
    let open = k + line[k..].find('[')?;
    let close = open + line[open..].find(']')?;
    let inner = line[open + 1..close].trim();
    let inner = if inner.is_empty() {
        host.to_string()
    } else {
        format!("{inner}, {host}")
    };
    Some(format!("{}[{inner}]{}", &line[..open], &line[close + 1..]))
}

fn insert(text: &str, host: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let mut out: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
    let finish = |out: Vec<String>| {
        let mut t = out.join("\n");
        if text.ends_with('\n') || text.is_empty() {
            t.push('\n');
        }
        Some(t)
    };

    let Some(net) = find_key(&lines, (0, lines.len()), "network") else {
        // No network section: append one.
        if !lines.is_empty() && !text.ends_with('\n') {
            out.push(String::new());
        }
        out.push(format!("network:\n  egress:\n    allow+: [{host}]"));
        return finish(out);
    };

    // `network: { egress: { allow: [...] } }` on one line.
    if code(lines[net]).contains('{') {
        for key in ["allow+", "allow"] {
            if code(lines[net]).contains(&format!("{key}:")) {
                out[net] = add_to_flow(lines[net], key, host)?;
                return finish(out);
            }
        }
        return None;
    }

    let net_block = block(&lines, net);
    let Some(eg) = find_key(&lines, net_block, "egress") else {
        let child = (net_block.0..net_block.1)
            .find(|&i| is_meaningful(lines[i]))
            .map(|i| indent_of(lines[i]))
            .unwrap_or(indent_of(lines[net]) + 2);
        let pad = " ".repeat(child);
        out.insert(net + 1, format!("{pad}egress:\n{pad}  allow+: [{host}]"));
        return finish(out);
    };
    if code(lines[eg]).contains('{') {
        for key in ["allow+", "allow"] {
            if code(lines[eg]).contains(&format!("{key}:")) {
                out[eg] = add_to_flow(lines[eg], key, host)?;
                return finish(out);
            }
        }
        return None;
    }

    let eg_block = block(&lines, eg);
    for key in ["allow+", "allow"] {
        let Some(k) = find_key(&lines, eg_block, key) else {
            continue;
        };
        if code(lines[k]).contains('[') {
            out[k] = add_to_flow(lines[k], key, host)?;
            return finish(out);
        }
        // Block list: items may sit at the key's indent or deeper.
        let kind = indent_of(lines[k]);
        let mut last = None;
        let mut i = k + 1;
        while i < lines.len() {
            if !is_meaningful(lines[i]) {
                i += 1;
                continue;
            }
            let t = code(lines[i]).trim_start();
            if indent_of(lines[i]) >= kind && (t.starts_with("- ") || t == "-") {
                last = Some(i);
                i += 1;
            } else {
                break;
            }
        }
        if !code(lines[k]).trim_end().ends_with(':') {
            return None; // `allow: something` we do not understand
        }
        return match last {
            Some(l) => {
                let prefix: String = lines[l][..indent_of(lines[l])].to_string();
                out.insert(l + 1, format!("{prefix}- {host}"));
                finish(out)
            }
            None => {
                out.insert(k + 1, format!("{}  - {host}", " ".repeat(kind)));
                finish(out)
            }
        };
    }
    let child = (eg_block.0..eg_block.1)
        .find(|&i| is_meaningful(lines[i]))
        .map(|i| indent_of(lines[i]))
        .unwrap_or(indent_of(lines[eg]) + 2);
    out.insert(eg + 1, format!("{}allow+: [{host}]", " ".repeat(child)));
    finish(out)
}

/// One line of a diff: ' ' kept, '-' removed, '+' added, '…' lines left out
/// between two hunks.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DiffLine {
    pub op: char,
    pub text: String,
}

/// Line diff of two small texts (LCS), with `context` unchanged lines kept
/// around each change and the rest left out.
pub fn diff(a: &str, b: &str, context: usize) -> Vec<DiffLine> {
    let a: Vec<&str> = a.lines().collect();
    let b: Vec<&str> = b.lines().collect();
    let (n, m) = (a.len(), b.len());
    let mut lcs = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i][j] = if a[i] == b[j] {
                lcs[i + 1][j + 1] + 1
            } else {
                lcs[i + 1][j].max(lcs[i][j + 1])
            };
        }
    }
    let mut all = vec![];
    let (mut i, mut j) = (0, 0);
    while i < n || j < m {
        if i < n && j < m && a[i] == b[j] {
            all.push((' ', a[i]));
            i += 1;
            j += 1;
        } else if i < n && (j == m || lcs[i + 1][j] >= lcs[i][j + 1]) {
            all.push(('-', a[i]));
            i += 1;
        } else {
            all.push(('+', b[j]));
            j += 1;
        }
    }
    let changed: Vec<usize> = (0..all.len()).filter(|&k| all[k].0 != ' ').collect();
    let mut out = vec![];
    let mut last: Option<usize> = None;
    for (k, (op, t)) in all.iter().enumerate() {
        if !changed.iter().any(|c| c.abs_diff(k) <= context) {
            continue;
        }
        if last.is_some_and(|l| k > l + 1) {
            // Lines left out between two hunks.
            out.push(DiffLine {
                op: '…',
                text: String::new(),
            });
        }
        out.push(DiffLine {
            op: *op,
            text: t.to_string(),
        });
        last = Some(k);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn changed(a: &str, b: &str) -> Vec<String> {
        diff(a, b, 0)
            .into_iter()
            .map(|d| format!("{}{}", d.op, d.text))
            .collect()
    }

    #[test]
    fn hunks_are_separated() {
        let a = "a\nb\nc\nd\ne\nf\ng\n";
        let b = "A\nb\nc\nd\ne\nf\nG\n";
        let ops: String = diff(a, b, 1).iter().map(|d| d.op).collect();
        assert_eq!(ops, "-+ … -+");
    }

    #[test]
    fn block_list_gets_one_line() {
        let text = "version: 1\nnetwork:\n  egress:\n    # registries\n    allow:\n      - registry.npmjs.org   # npm\n      - pypi.org\n\npreview:\n  ports: auto\n";
        let after = allow_host(text, "GitHub.com.", None).unwrap();
        assert_eq!(changed(text, &after), ["+      - github.com"]);
        assert!(after.contains("# registries") && after.contains("# npm"));
    }

    #[test]
    fn the_init_template_gets_one_line() {
        let d = crate::init::Detection {
            stacks: vec![crate::init::Stack::Node],
            frameworks: vec![],
            registries: vec!["registry.npmjs.org".into()],
            ..Default::default()
        };
        let text = crate::init::render(
            &d,
            "claude-code",
            crate::catalog::builtin().agent("claude-code").unwrap(),
            &crate::init::Choices::detected(&d),
        )
        .unwrap();
        let after = allow_host(&text, "github.com", None).unwrap();
        assert_eq!(changed(&text, &after), ["+      - github.com"]);
        // An empty list: `allow: []`.
        let d = crate::init::Detection::default();
        let empty = crate::init::render(
            &d,
            "claude-code",
            crate::catalog::builtin().agent("claude-code").unwrap(),
            &crate::init::Choices::detected(&d),
        )
        .unwrap();
        let after = allow_host(&empty, "github.com", None).unwrap();
        assert_eq!(
            changed(&empty, &after),
            ["-    allow: []", "+    allow: [github.com]"]
        );
    }

    #[test]
    fn flow_styles() {
        let t = "version: 1\nnetwork: { egress: { allow: [registry.npmjs.org] } }\n";
        assert_eq!(
            changed(t, &allow_host(t, "github.com", None).unwrap()),
            [
                "-network: { egress: { allow: [registry.npmjs.org] } }",
                "+network: { egress: { allow: [registry.npmjs.org, github.com] } }"
            ]
        );
        let t = "version: 1\nnetwork:\n  egress:\n    allow+: [a.com]  # extra\n";
        assert_eq!(
            changed(t, &allow_host(t, "b.com", None).unwrap()),
            [
                "-    allow+: [a.com]  # extra",
                "+    allow+: [a.com, b.com]  # extra"
            ]
        );
    }

    #[test]
    fn missing_sections_are_added() {
        let t = "version: 1\nagent: { name: claude-code }\n";
        let after = allow_host(t, "github.com", None).unwrap();
        assert!(
            after.ends_with("network:\n  egress:\n    allow+: [github.com]\n"),
            "{after}"
        );
        let t = "version: 1\nnetwork:\n  egress:\n    default: deny\n";
        let after = allow_host(t, "github.com", None).unwrap();
        assert_eq!(changed(t, &after), ["+    allow+: [github.com]"]);
        let t = "version: 1\nnetwork:\n  egress: {}\n";
        assert!(
            allow_host(t, "github.com", None).is_err(),
            "flow without allow: by hand"
        );
    }

    #[test]
    fn refusals() {
        let t = "version: 1\nnetwork: { egress: { allow: [a.com] } }\n";
        assert!(
            allow_host(t, "a.com", None)
                .unwrap_err()
                .to_string()
                .contains("already")
        );
        assert!(allow_host(t, "*.evil.com", None).is_err());
        assert!(allow_host(t, "a.com:443", None).is_err());
        assert!(allow_host(t, "", None).is_err());
        // A profile with its own list: the base edit would not help.
        let t = "version: 1\nnetwork:\n  egress:\n    allow:\n      - a.com\nprofiles:\n  ci:\n    network: { egress: { allow: [a.com] } }\n";
        let e = allow_host(t, "b.com", Some("ci")).unwrap_err().to_string();
        assert!(e.contains("profile ci"), "{e}");
        assert!(allow_host(t, "b.com", None).is_ok());
    }

    #[test]
    fn diff_keeps_context() {
        let a = "1\n2\n3\n4\n5\n6\n";
        let b = "1\n2\n3\nx\n4\n5\n6\n";
        let d: Vec<String> = diff(a, b, 1)
            .into_iter()
            .map(|d| format!("{}{}", d.op, d.text))
            .collect();
        assert_eq!(d, [" 3", "+x", " 4"]);
    }
}
