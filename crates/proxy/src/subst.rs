//! Swapping placeholders for real values on the way out, and real values back to
//! placeholders on the way in (so a server that echoes a key cannot hand it to the
//! sandbox).

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use bytes::{Bytes, BytesMut};
use hyper::header::{AUTHORIZATION, HeaderMap, HeaderValue, PROXY_AUTHORIZATION};

use crate::protocol::Secret;

/// Values shorter than this are not scrubbed from responses: replacing a short
/// string everywhere would corrupt unrelated content.
pub const MIN_SCRUB_LEN: usize = 8;

/// Replace every occurrence of `from` in `hay`. `None` if there was none.
pub fn replace_all(hay: &[u8], from: &[u8], to: &[u8]) -> Option<Vec<u8>> {
    if from.is_empty() || hay.len() < from.len() {
        return None;
    }
    let mut out = Vec::with_capacity(hay.len());
    let mut i = 0;
    let mut hit = false;
    while i < hay.len() {
        if hay[i..].starts_with(from) {
            out.extend_from_slice(to);
            i += from.len();
            hit = true;
        } else {
            out.push(hay[i]);
            i += 1;
        }
    }
    hit.then_some(out)
}

/// Swap placeholders in request headers (including inside `Basic` credentials).
/// Returns the names of the secrets used. Fails if a real value cannot be put in a
/// header (e.g. it contains a newline).
pub fn request_headers(
    headers: &mut HeaderMap,
    secrets: &[&Secret],
) -> Result<Vec<String>, String> {
    let mut used = vec![];
    let secrets: Vec<&&Secret> = secrets.iter().filter(|s| s.inject.headers).collect();
    if secrets.is_empty() {
        return Ok(used);
    }
    for (name, value) in headers.iter_mut() {
        let mut bytes = value.as_bytes().to_vec();
        let mut changed = false;
        for s in &secrets {
            if let Some(b) = replace_all(&bytes, s.placeholder.as_bytes(), s.value.as_bytes()) {
                bytes = b;
                changed = true;
                push_unique(&mut used, &s.name);
            }
        }
        if (name == AUTHORIZATION || name == PROXY_AUTHORIZATION)
            && bytes.len() > 6
            && bytes[..6].eq_ignore_ascii_case(b"basic ")
            && let Ok(mut creds) = B64.decode(bytes[6..].trim_ascii())
        {
            let mut c_changed = false;
            for s in &secrets {
                if let Some(c) = replace_all(&creds, s.placeholder.as_bytes(), s.value.as_bytes()) {
                    creds = c;
                    c_changed = true;
                    push_unique(&mut used, &s.name);
                }
            }
            if c_changed {
                bytes = format!("Basic {}", B64.encode(&creds)).into_bytes();
                changed = true;
            }
        }
        if changed {
            *value = HeaderValue::from_bytes(&bytes)
                .map_err(|_| format!("a secret value cannot be used in the {name} header"))?;
        }
    }
    Ok(used)
}

/// Swap placeholders in the query string, percent-encoding the real value.
pub fn request_query(path_and_query: &str, secrets: &[&Secret]) -> (String, Vec<String>) {
    let mut used = vec![];
    let Some((path, query)) = path_and_query.split_once('?') else {
        return (path_and_query.to_string(), used);
    };
    let mut q = query.to_string();
    for s in secrets.iter().filter(|s| s.inject.query) {
        if q.contains(&s.placeholder) {
            q = q.replace(&s.placeholder, &percent_encode(&s.value));
            push_unique(&mut used, &s.name);
        }
    }
    (format!("{path}?{q}"), used)
}

/// Swap placeholders in a fully-buffered request body.
pub fn request_body(body: &[u8], secrets: &[&Secret]) -> (Option<Vec<u8>>, Vec<String>) {
    let mut used = vec![];
    let mut cur: Option<Vec<u8>> = None;
    for s in secrets.iter().filter(|s| s.inject.body) {
        let src = cur.as_deref().unwrap_or(body);
        if let Some(b) = replace_all(src, s.placeholder.as_bytes(), s.value.as_bytes()) {
            cur = Some(b);
            push_unique(&mut used, &s.name);
        }
    }
    (cur, used)
}

fn push_unique(v: &mut Vec<String>, s: &str) {
    if !v.iter().any(|x| x == s) {
        v.push(s.to_string());
    }
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Pairs (real value → placeholder) to scrub from responses.
pub fn scrub_pairs(secrets: &[&Secret]) -> Vec<(Vec<u8>, Vec<u8>)> {
    secrets
        .iter()
        .filter(|s| s.value.len() >= MIN_SCRUB_LEN)
        .map(|s| {
            (
                s.value.as_bytes().to_vec(),
                s.placeholder.as_bytes().to_vec(),
            )
        })
        .collect()
}

/// Replace real values in response headers. Returns whether anything changed.
pub fn scrub_headers(headers: &mut HeaderMap, pairs: &[(Vec<u8>, Vec<u8>)]) -> bool {
    let mut any = false;
    for value in headers.values_mut() {
        let mut bytes = value.as_bytes().to_vec();
        let mut changed = false;
        for (real, ph) in pairs {
            if let Some(b) = replace_all(&bytes, real, ph) {
                bytes = b;
                changed = true;
            }
        }
        if changed && let Ok(v) = HeaderValue::from_bytes(&bytes) {
            *value = v;
            any = true;
        }
    }
    any
}

/// Streaming replacement of real values in a response body. Holds back just enough
/// bytes to catch a value split across chunks.
pub struct Scrubber {
    pairs: Vec<(Vec<u8>, Vec<u8>)>,
    tail: BytesMut,
    pub replaced: usize,
}

impl Scrubber {
    pub fn new(pairs: Vec<(Vec<u8>, Vec<u8>)>) -> Self {
        Scrubber {
            pairs,
            tail: BytesMut::new(),
            replaced: 0,
        }
    }

    pub fn push(&mut self, chunk: &[u8]) -> Bytes {
        if self.pairs.is_empty() {
            return Bytes::copy_from_slice(chunk);
        }
        self.tail.extend_from_slice(chunk);
        let buf = std::mem::take(&mut self.tail);
        let mut out = BytesMut::with_capacity(buf.len());
        let mut i = 0;
        'scan: while i < buf.len() {
            for (real, ph) in &self.pairs {
                if buf[i..].starts_with(real) {
                    out.extend_from_slice(ph);
                    i += real.len();
                    self.replaced += 1;
                    continue 'scan;
                }
            }
            // A possible match cut off by the end of the buffer: keep it for later.
            if self
                .pairs
                .iter()
                .any(|(real, _)| buf.len() - i < real.len() && real.starts_with(&buf[i..]))
            {
                self.tail.extend_from_slice(&buf[i..]);
                break;
            }
            out.extend_from_slice(&buf[i..i + 1]);
            i += 1;
        }
        out.freeze()
    }

    pub fn finish(&mut self) -> Bytes {
        std::mem::take(&mut self.tail).freeze()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::Inject;

    fn secret(name: &str, ph: &str, val: &str, inject: Inject) -> Secret {
        Secret {
            name: name.into(),
            placeholder: ph.into(),
            value: val.into(),
            hosts: vec![],
            inject,
        }
    }
    const H: Inject = Inject {
        headers: true,
        query: false,
        body: false,
    };
    const ALL: Inject = Inject {
        headers: true,
        query: true,
        body: true,
    };

    #[test]
    fn headers_and_basic() {
        let k = secret("K", "agp_placeholder_k1", "sk-real-1", H);
        let t = secret("T", "agp_placeholder_t2", "ghp_real2", H);
        let mut h = HeaderMap::new();
        h.insert("x-api-key", "agp_placeholder_k1".parse().unwrap());
        let basic = format!("Basic {}", B64.encode("x-access-token:agp_placeholder_t2"));
        h.insert(AUTHORIZATION, basic.parse().unwrap());
        h.insert("x-other", "nothing".parse().unwrap());
        let used = request_headers(&mut h, &[&k, &t]).unwrap();
        assert_eq!(used, ["K", "T"]);
        assert_eq!(h["x-api-key"], "sk-real-1");
        let creds = B64.decode(&h[AUTHORIZATION].as_bytes()[6..]).unwrap();
        assert_eq!(creds, b"x-access-token:ghp_real2");
    }

    #[test]
    fn claude_subscription_bearer_token() {
        // What Claude Code sends with CLAUDE_CODE_OAUTH_TOKEN (checked against the
        // real CLI): `Authorization: Bearer <token>` on /v1/messages.
        let t = secret(
            "CLAUDE_CODE_OAUTH_TOKEN",
            "agp_placeholder_0123456789abcdef0123456789abcdef",
            "sk-ant-oat01-REAL",
            H,
        );
        let mut h = HeaderMap::new();
        h.insert(
            AUTHORIZATION,
            "Bearer agp_placeholder_0123456789abcdef0123456789abcdef"
                .parse()
                .unwrap(),
        );
        let used = request_headers(&mut h, &[&t]).unwrap();
        assert_eq!(used, ["CLAUDE_CODE_OAUTH_TOKEN"]);
        assert_eq!(h[AUTHORIZATION], "Bearer sk-ant-oat01-REAL");
    }

    #[test]
    fn headers_off_means_untouched() {
        let k = secret(
            "K",
            "agp_placeholder_k1",
            "sk-real-1",
            Inject {
                headers: false,
                query: true,
                body: true,
            },
        );
        let mut h = HeaderMap::new();
        h.insert("x-api-key", "agp_placeholder_k1".parse().unwrap());
        assert!(request_headers(&mut h, &[&k]).unwrap().is_empty());
        assert_eq!(h["x-api-key"], "agp_placeholder_k1");
    }

    #[test]
    fn bad_header_value_is_an_error() {
        let k = secret("K", "agp_placeholder_k1", "line\nbreak", H);
        let mut h = HeaderMap::new();
        h.insert("x-api-key", "agp_placeholder_k1".parse().unwrap());
        assert!(request_headers(&mut h, &[&k]).is_err());
    }

    #[test]
    fn query_and_body_are_opt_in() {
        let on = secret("K", "agp_placeholder_k1", "a b&c", ALL);
        let off = secret("K", "agp_placeholder_k1", "a b&c", H);
        assert_eq!(
            request_query("/x?key=agp_placeholder_k1&y=1", &[&on]).0,
            "/x?key=a%20b%26c&y=1"
        );
        assert_eq!(
            request_query("/x?key=agp_placeholder_k1", &[&off]).0,
            "/x?key=agp_placeholder_k1"
        );
        assert_eq!(
            request_query("/agp_placeholder_k1", &[&on]).0,
            "/agp_placeholder_k1"
        );
        let (b, used) = request_body(br#"{"k":"agp_placeholder_k1"}"#, &[&on]);
        assert_eq!(b.unwrap(), br#"{"k":"a b&c"}"#);
        assert_eq!(used, ["K"]);
        assert_eq!(request_body(b"agp_placeholder_k1", &[&off]).0, None);
    }

    #[test]
    fn scrubber_across_chunks() {
        let k = secret("K", "agp_placeholder_k1", "sk-REALVALUE-123", H);
        let pairs = scrub_pairs(&[&k]);
        let input = b"echo: sk-REALVALUE-123 and again sk-REALVALUE-123! sk-REAL".to_vec();
        for split in 1..input.len() {
            let mut s = Scrubber::new(pairs.clone());
            let mut out = vec![];
            for c in input.chunks(split) {
                out.extend_from_slice(&s.push(c));
            }
            out.extend_from_slice(&s.finish());
            assert_eq!(
                String::from_utf8(out).unwrap(),
                "echo: agp_placeholder_k1 and again agp_placeholder_k1! sk-REAL",
                "chunk size {split}"
            );
            assert_eq!(s.replaced, 2);
        }
    }

    #[test]
    fn short_values_not_scrubbed() {
        let k = secret("K", "agp_placeholder_k1", "abc", H);
        assert!(scrub_pairs(&[&k]).is_empty());
    }
}
