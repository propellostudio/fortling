//! Hostname pattern matching shared by spec checks and the egress policy.
//!
//! A pattern is an exact hostname (`api.anthropic.com`) or `*.` followed by a
//! suffix (`*.github.com`), which matches any subdomain at any depth but **not**
//! the apex. Matching is ASCII case-insensitive and ignores one trailing dot.

fn norm(s: &str) -> String {
    s.strip_suffix('.').unwrap_or(s).to_ascii_lowercase()
}

/// Does `pattern` match the concrete hostname `host`?
pub fn matches(pattern: &str, host: &str) -> bool {
    let (p, h) = (norm(pattern), norm(host));
    if h.is_empty() {
        return false;
    }
    match p.strip_prefix("*.") {
        Some(suffix) => h.len() > suffix.len() + 1 && h.ends_with(&format!(".{suffix}")),
        None => p == h,
    }
}

/// Does any pattern in `patterns` match `host`? `host` may itself be a pattern, in
/// which case it matches only if every host it could match is covered.
pub fn matches_any(host: &str, patterns: &[String]) -> bool {
    match norm(host).strip_prefix("*.") {
        None => patterns.iter().any(|p| matches(p, host)),
        Some(suffix) => {
            let wanted = format!("*.{suffix}");
            patterns.iter().any(|p| {
                let p = norm(p);
                p == wanted
                    || p.strip_prefix("*.")
                        .is_some_and(|s| suffix.ends_with(&format!(".{s}")))
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_and_wildcard() {
        assert!(matches("api.anthropic.com", "API.Anthropic.com."));
        assert!(!matches("api.anthropic.com", "evil-api.anthropic.com"));
        assert!(matches("*.github.com", "api.github.com"));
        assert!(matches("*.github.com", "a.b.github.com"));
        assert!(!matches("*.github.com", "github.com"));
        assert!(!matches("*.github.com", "evilgithub.com"));
        assert!(!matches("*.github.com", ".github.com"));
        assert!(!matches("x.com", ""));
    }

    #[test]
    fn pattern_coverage() {
        let allow = vec!["*.github.com".to_string(), "a.com".to_string()];
        assert!(matches_any("api.github.com", &allow));
        assert!(matches_any("*.github.com", &allow));
        assert!(matches_any("*.x.github.com", &allow));
        assert!(!matches_any("*.com", &allow));
        assert!(!matches_any("b.com", &allow));
    }
}
