use super::{map_io, FsError};
use std::fs;
use std::path::PathBuf;

/// Normalize a path relative to `/`: reject absolute paths, `..`, NUL and non-UTF8.
pub fn normalize(raw: &[u8]) -> Result<String, FsError> {
    if !raw.is_empty() && raw[0] == b'/' {
        return Err(FsError::InvalidPath);
    }
    if raw.contains(&0) {
        return Err(FsError::InvalidPath);
    }
    #[cfg(windows)]
    if raw.contains(&b'\\') || raw.contains(&b':') {
        return Err(FsError::InvalidPath);
    }
    let mut parts: Vec<&[u8]> = Vec::new();
    for part in raw.split(|b| *b == b'/') {
        if part.is_empty() || part == b"." {
            continue;
        }
        if part == b".." {
            return Err(FsError::InvalidPath);
        }
        if part.len() > 255 {
            return Err(FsError::NameTooLong);
        }
        parts.push(part);
    }
    let joined = parts.join(&b'/');
    let s = String::from_utf8(joined).map_err(|_| FsError::InvalidPath)?;
    if s.len() > 4096 {
        return Err(FsError::NameTooLong);
    }
    Ok(s)
}

pub fn join_abs(root: &str, rel: &str) -> String {
    if rel.is_empty() {
        return root.to_string();
    }
    if root == "/" {
        format!("/{rel}")
    } else {
        format!("{root}/{rel}")
    }
}

pub fn basename(path: &str) -> String {
    match path.rfind('/') {
        Some(i) => path[i + 1..].to_string(),
        None => path.to_string(),
    }
}

fn map_canonical_err(e: std::io::Error) -> FsError {
    #[cfg(unix)]
    if let Some(code) = e.raw_os_error() {
        return match code {
            libc::ENOENT => FsError::NotFound,
            libc::EACCES | libc::EPERM => FsError::AccessDenied,
            libc::ENAMETOOLONG => FsError::NameTooLong,
            libc::ENOTDIR | libc::ELOOP | libc::EINVAL => FsError::InvalidPath,
            _ => map_io(e),
        };
    }
    map_io(e)
}

/// Resolve an existing path; symlinks are followed (realpath).
pub fn resolve_existing(rel: &str) -> Result<PathBuf, FsError> {
    let joined = join_abs("/", rel);
    fs::canonicalize(&joined).map_err(map_canonical_err)
}

/// Resolve a path whose final component may not exist; the parent must exist.
pub fn resolve_new(rel: &str) -> Result<PathBuf, FsError> {
    if rel.is_empty() {
        return Err(FsError::InvalidPath);
    }
    match rel.rfind('/') {
        None => {
            let parent = resolve_existing("")?;
            Ok(parent.join(rel))
        }
        Some(slash) => {
            let parent_rel = &rel[..slash];
            let base = &rel[slash + 1..];
            if base.is_empty() || base == "." || base == ".." {
                return Err(FsError::InvalidPath);
            }
            let parent = resolve_existing(parent_rel)?;
            Ok(parent.join(base))
        }
    }
}

pub fn resolve_write_target(rel: &str) -> Result<PathBuf, FsError> {
    match resolve_existing(rel) {
        Ok(p) => Ok(p),
        Err(FsError::NotFound) => resolve_new(rel),
        Err(e) => Err(e),
    }
}

/// Resolve a leaf without following the final symlink.
pub fn resolve_leaf(rel: &str) -> Result<PathBuf, FsError> {
    if rel.is_empty() {
        return Err(FsError::InvalidPath);
    }
    resolve_new(rel)
}

fn is_url_safe(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'-' || c == b'_' || c == b'.' || c == b'~'
}

pub fn content_disposition(name: &str) -> String {
    let mut out = String::from("attachment; filename=\"");
    for &c in name.as_bytes() {
        let safe = c >= 0x20 && c < 0x7f && c != b'"' && c != b'\\';
        out.push(if safe { c as char } else { '_' });
    }
    out.push_str("\"; filename*=UTF-8''");
    for &c in name.as_bytes() {
        if is_url_safe(c) {
            out.push(c as char);
        } else {
            out.push_str(&format!("%{:02X}", c));
        }
    }
    out
}

pub fn remote_join_abs(dir: &str, name: &str) -> String {
    if dir == "/" {
        format!("/{name}")
    } else if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

pub fn shell_quote(text: &str) -> String {
    let mut out = String::from("'");
    for ch in text.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_rejects_unsafe_paths() {
        assert_eq!(normalize(b"a//b/./").unwrap(), "a/b");
        assert_eq!(normalize(b".").unwrap(), "");
        assert_eq!(normalize(b"").unwrap(), "");
        assert!(normalize(b"../etc").is_err());
        assert!(normalize(b"a/../../b").is_err());
        assert!(normalize(b"/etc/passwd").is_err());
        assert!(normalize(b"bad\xffname").is_err());
        assert!(normalize(&vec![b'a'; 300]).is_err());
    }

    #[test]
    fn disposition_escapes_and_utf8() {
        let plain = content_disposition("a.txt");
        assert!(plain.contains("filename=\"a.txt\""));
        let cjk = content_disposition("中文.txt");
        assert!(cjk.contains("filename*=UTF-8''%E4%B8%AD%E6%96%87.txt"));
    }
}
