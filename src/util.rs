use sha2::{Digest, Sha256};
use std::io::Write;

pub fn content_version(body: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(body);
    let d = h.finalize();
    let mut s = String::with_capacity(16);
    for b in &d[..8] {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

pub fn log_sanitize(raw: &str) -> String {
    raw.chars()
        .map(|c| if (c as u32) < 0x20 || c == '\x7f' { '?' } else { c })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueryError;

fn hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Percent-decode a query value (application/x-www-form-urlencoded, `+` = space).
/// Returns None if the key is absent; returns Err on malformed `%` escapes.
pub fn query_param_raw(target: &str, key: &str) -> Result<Option<Vec<u8>>, QueryError> {
    let Some(qmark) = target.find('?') else {
        return Ok(None);
    };
    let query = &target[qmark + 1..];
    for pair in query.split('&') {
        let Some(eq) = pair.find('=') else { continue };
        if &pair[..eq] != key {
            continue;
        }
        let raw = pair[eq + 1..].as_bytes();
        let mut out = Vec::with_capacity(raw.len());
        let mut i = 0;
        while i < raw.len() {
            match raw[i] {
                b'+' => out.push(b' '),
                b'%' => {
                    if i + 2 >= raw.len() {
                        return Err(QueryError);
                    }
                    let hi = hex_digit(raw[i + 1]).ok_or(QueryError)?;
                    let lo = hex_digit(raw[i + 2]).ok_or(QueryError)?;
                    out.push((hi << 4) | lo);
                    i += 2;
                }
                b => out.push(b),
            }
            i += 1;
        }
        return Ok(Some(out));
    }
    Ok(None)
}

pub fn query_param(target: &str, key: &str) -> Result<Option<String>, QueryError> {
    match query_param_raw(target, key)? {
        None => Ok(None),
        Some(bytes) => String::from_utf8(bytes).map(Some).map_err(|_| QueryError),
    }
}

pub fn path_only(target: &str) -> &str {
    let end = target.find(|c| c == '?' || c == '#').unwrap_or(target.len());
    &target[..end]
}

pub fn gzip_compress(input: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut enc = flate2::write::GzEncoder::new(Vec::with_capacity(64), flate2::Compression::default());
    enc.write_all(input)?;
    enc.finish()
}

pub fn accepts_gzip(headers: &axum::http::HeaderMap) -> bool {
    for val in headers.get_all(axum::http::header::ACCEPT_ENCODING).iter() {
        let Ok(s) = val.to_str() else { continue };
        for part in s.split(',') {
            let token = part.split(';').next().unwrap_or("").trim();
            if token.eq_ignore_ascii_case("gzip") {
                return true;
            }
        }
    }
    false
}

pub fn parse_hex_16(value: &str) -> Option<[u8; 16]> {
    if value.len() != 32 {
        return None;
    }
    let bytes = value.as_bytes();
    let mut out = [0u8; 16];
    for i in 0..16 {
        let hi = hex_digit(bytes[i * 2])?;
        let lo = hex_digit(bytes[i * 2 + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

pub fn hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

pub fn random_bytes<const N: usize>() -> [u8; N] {
    use rand::RngCore;
    let mut out = [0u8; N];
    rand::rngs::OsRng.fill_bytes(&mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_version_is_stable_and_sensitive() {
        let a = content_version(b"hello\n");
        let b = content_version(b"hello!\n");
        assert_eq!(a.len(), 16);
        assert_eq!(a, content_version(b"hello\n"));
        assert_ne!(a, b);
    }

    #[test]
    fn query_decoding_and_errors() {
        assert_eq!(query_param_raw("/x?q=a+b", "q").unwrap().unwrap(), b"a b");
        assert_eq!(query_param_raw("/x?q=a%2Bb", "q").unwrap().unwrap(), b"a+b");
        assert_eq!(query_param_raw("/x?q=%E4%B8%AD", "q").unwrap().unwrap(), "中".as_bytes());
        assert!(query_param_raw("/x?q=%zz", "q").is_err());
        assert!(query_param_raw("/x?q=%2", "q").is_err());
        assert_eq!(query_param_raw("/x?a=1", "q").unwrap(), None);
    }

    #[test]
    fn path_and_hex_helpers() {
        assert_eq!(path_only("/app.js?v=1"), "/app.js");
        assert_eq!(path_only("/a#x"), "/a");
        assert_eq!(hex_lower(&[0, 15, 255]), "000fff");
        let raw = parse_hex_16("0123456789abcdef0123456789abcdef").unwrap();
        assert_eq!(hex_lower(&raw), "0123456789abcdef0123456789abcdef");
        assert!(parse_hex_16("zz").is_none());
    }
}
