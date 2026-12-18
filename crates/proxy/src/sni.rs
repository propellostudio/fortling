//! Read a TLS ClientHello far enough to learn the SNI host name, keeping every byte
//! so the connection can then be tunnelled unchanged or handed to a TLS acceptor.

use tokio::io::{AsyncRead, AsyncReadExt};

/// Largest ClientHello we buffer (several records).
const MAX_HELLO: usize = 64 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum Hello {
    /// A ClientHello, with the SNI host if present.
    Sni(Option<String>),
    /// Not TLS, or malformed.
    NotTls,
}

/// Read records until the whole ClientHello handshake message is buffered. Returns
/// the parse result and every byte read.
pub async fn read_client_hello<R: AsyncRead + Unpin>(
    r: &mut R,
) -> std::io::Result<(Hello, Vec<u8>)> {
    let mut raw = Vec::with_capacity(2048);
    let mut handshake = Vec::new();
    loop {
        let mut hdr = [0u8; 5];
        r.read_exact(&mut hdr).await?;
        raw.extend_from_slice(&hdr);
        if hdr[0] != 22 || hdr[1] != 3 {
            return Ok((Hello::NotTls, raw));
        }
        let len = u16::from_be_bytes([hdr[3], hdr[4]]) as usize;
        if len == 0 || len > 16384 + 2048 || raw.len() + len > MAX_HELLO {
            return Ok((Hello::NotTls, raw));
        }
        let start = raw.len();
        raw.resize(start + len, 0);
        r.read_exact(&mut raw[start..]).await?;
        handshake.extend_from_slice(&raw[start..]);
        if handshake.len() >= 4 {
            if handshake[0] != 1 {
                return Ok((Hello::NotTls, raw));
            }
            let need =
                4 + u32::from_be_bytes([0, handshake[1], handshake[2], handshake[3]]) as usize;
            if need > MAX_HELLO {
                return Ok((Hello::NotTls, raw));
            }
            if handshake.len() >= need {
                return Ok((parse_client_hello(&handshake[4..need]), raw));
            }
        }
    }
}

/// Parse a ClientHello body (after the 4-byte handshake header).
pub fn parse_client_hello(b: &[u8]) -> Hello {
    fn take<'a>(b: &'a [u8], i: &mut usize, n: usize) -> Option<&'a [u8]> {
        let s = b.get(*i..i.checked_add(n)?)?;
        *i += n;
        Some(s)
    }
    fn u8_at(b: &[u8], i: &mut usize) -> Option<usize> {
        take(b, i, 1).map(|s| s[0] as usize)
    }
    fn u16_at(b: &[u8], i: &mut usize) -> Option<usize> {
        take(b, i, 2).map(|s| u16::from_be_bytes([s[0], s[1]]) as usize)
    }
    let inner = || -> Option<Option<String>> {
        let mut i = 0;
        take(b, &mut i, 2 + 32)?; // version, random
        let n = u8_at(b, &mut i)?;
        take(b, &mut i, n)?; // session id
        let n = u16_at(b, &mut i)?;
        take(b, &mut i, n)?; // cipher suites
        let n = u8_at(b, &mut i)?;
        take(b, &mut i, n)?; // compression
        if i == b.len() {
            return Some(None); // no extensions
        }
        let ext_len = u16_at(b, &mut i)?;
        let exts = take(b, &mut i, ext_len)?;
        let mut j = 0;
        let mut sni = None;
        while j < exts.len() {
            let typ = u16_at(exts, &mut j)?;
            let len = u16_at(exts, &mut j)?;
            let data = take(exts, &mut j, len)?;
            if typ == 0 {
                if sni.is_some() {
                    return None; // duplicate SNI extension
                }
                let mut k = 0;
                let list_len = u16_at(data, &mut k)?;
                let list = take(data, &mut k, list_len)?;
                let mut m = 0;
                while m < list.len() {
                    let name_type = u8_at(list, &mut m)?;
                    let n = u16_at(list, &mut m)?;
                    let name = take(list, &mut m, n)?;
                    if name_type == 0 {
                        if sni.is_some() {
                            return None; // two host names: ambiguous
                        }
                        sni = Some(std::str::from_utf8(name).ok()?.to_string());
                    }
                }
            }
        }
        Some(sni)
    };
    match inner() {
        Some(sni) => Hello::Sni(sni),
        None => Hello::NotTls,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Capture a real ClientHello from rustls for `name`.
    fn real_hello(name: &str) -> Vec<u8> {
        use std::sync::Arc;
        let roots = rustls::RootCertStore::empty();
        let cfg = rustls::ClientConfig::builder_with_provider(crate::tls::provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let mut c = rustls::ClientConnection::new(
            Arc::new(cfg),
            rustls_pki_types::ServerName::try_from(name.to_string()).unwrap(),
        )
        .unwrap();
        let mut out = vec![];
        c.write_tls(&mut out).unwrap();
        out
    }

    #[tokio::test]
    async fn reads_sni_and_keeps_bytes() {
        let hello = real_hello("api.example.com");
        let mut r = &hello[..];
        let (h, raw) = read_client_hello(&mut r).await.unwrap();
        assert_eq!(h, Hello::Sni(Some("api.example.com".into())));
        assert_eq!(raw, hello);
    }

    #[tokio::test]
    async fn hello_split_across_records() {
        let hello = real_hello("split.example.com");
        let body = &hello[5..];
        let (a, b) = body.split_at(40);
        let mut two = vec![];
        for part in [a, b] {
            two.extend_from_slice(&[22, 3, 1]);
            two.extend_from_slice(&(part.len() as u16).to_be_bytes());
            two.extend_from_slice(part);
        }
        let mut r = &two[..];
        let (h, raw) = read_client_hello(&mut r).await.unwrap();
        assert_eq!(h, Hello::Sni(Some("split.example.com".into())));
        assert_eq!(raw, two);
    }

    #[tokio::test]
    async fn not_tls() {
        let mut r = &b"GET / HTTP/1.1\r\nHost: x\r\n\r\n"[..];
        assert_eq!(read_client_hello(&mut r).await.unwrap().0, Hello::NotTls);
    }

    #[test]
    fn fuzz_never_panics() {
        let hello = real_hello("fuzz.example.com");
        let body = hello[9..].to_vec();
        let mut seed = 0x2545f4914f6cdd1du64;
        for n in 0..body.len() {
            let _ = parse_client_hello(&body[..n]);
        }
        for _ in 0..20000 {
            let mut b = body.clone();
            for _ in 0..4 {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                let i = (seed as usize) % b.len();
                b[i] = (seed >> 32) as u8;
            }
            let _ = parse_client_hello(&b);
        }
    }
}
