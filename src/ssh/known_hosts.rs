//! known_hosts 读取、比对与学习（支持明文、|1| 哈希主机名与 @revoked）。
use crate::ssh::config::glob_match;
use base64::Engine;
use hmac::{Hmac, Mac};
use russh::keys::{parse_public_key_base64, PublicKey};
use sha1::Sha1;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKeyStatus {
    Known,
    Unknown,
    Changed,
    Revoked,
}

fn host_entry_name(host: &str, port: u16) -> String {
    if port == 22 {
        host.to_string()
    } else {
        format!("[{host}]:{port}")
    }
}

fn host_pattern_matches(pattern: &str, host_entry: &str) -> bool {
    if let Some(rest) = pattern.strip_prefix("|1|") {
        let parts: Vec<&str> = rest.split('|').collect();
        if parts.len() != 2 {
            return false;
        }
        let eng = base64::engine::general_purpose::STANDARD;
        let Ok(salt) = eng.decode(parts[0]) else { return false };
        let Ok(hash) = eng.decode(parts[1]) else { return false };
        let Ok(mut mac) = Hmac::<Sha1>::new_from_slice(&salt) else { return false };
        mac.update(host_entry.as_bytes());
        return mac.verify_slice(&hash).is_ok();
    }
    if pattern == host_entry {
        return true;
    }
    if pattern.contains('*') || pattern.contains('?') || pattern.contains('[') {
        return glob_match(pattern, host_entry);
    }
    false
}

fn host_field_matches(field: &str, host_entry: &str) -> bool {
    field.split(',').any(|p| host_pattern_matches(p.trim(), host_entry))
}

fn host_names(host: &str, port: u16) -> (String, String) {
    (host_entry_name(host, port), host.to_string())
}

fn any_host_field_matches(field: &str, names: &(String, String)) -> bool {
    host_field_matches(field, &names.0) || host_field_matches(field, &names.1)
}

pub fn check_host_key(host: &str, port: u16, key: &PublicKey, paths: &[PathBuf]) -> HostKeyStatus {
    let names = host_names(host, port);
    let mut known = false;
    let mut revoked = false;
    let mut other = false;
    for path in paths {
        if fs::metadata(path).map(|m| m.len() > 4 * 1024 * 1024).unwrap_or(true) {
            continue;
        }
        let Ok(data) = fs::read_to_string(path) else { continue };
        for raw in data.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let tokens: Vec<&str> = line.split_whitespace().collect();
            let mut idx = 0usize;
            let mut marker = "";
            if tokens.first().map(|t| t.starts_with('@')).unwrap_or(false) {
                marker = tokens[0];
                idx = 1;
            }
            if tokens.len() < idx + 3 {
                continue;
            }
            if marker == "@cert-authority" {
                continue;
            }
            let hosts = tokens[idx];
            let key_b64 = tokens[idx + 2];
            if !any_host_field_matches(hosts, &names) {
                continue;
            }
            let Ok(parsed) = parse_public_key_base64(key_b64) else { continue };
            if parsed == *key {
                if marker == "@revoked" {
                    revoked = true;
                } else {
                    known = true;
                }
            } else if marker != "@revoked" {
                other = true;
            }
        }
    }
    if revoked {
        HostKeyStatus::Revoked
    } else if known {
        HostKeyStatus::Known
    } else if other {
        HostKeyStatus::Changed
    } else {
        HostKeyStatus::Unknown
    }
}

/// Check whether a CA public key is trusted for this host via @cert-authority.
pub fn check_authority(host: &str, port: u16, ca_key: &PublicKey, paths: &[PathBuf]) -> bool {
    let names = host_names(host, port);
    for path in paths {
        if fs::metadata(path).map(|m| m.len() > 4 * 1024 * 1024).unwrap_or(true) {
            continue;
        }
        let Ok(data) = fs::read_to_string(path) else { continue };
        for raw in data.lines() {
            let line = raw.trim();
            if !line.starts_with("@cert-authority ") {
                continue;
            }
            let rest = line["@cert-authority ".len()..].trim_start_matches(|c| c == ' ' || c == '\t');
            let tokens: Vec<&str> = rest.split_whitespace().collect();
            if tokens.len() < 3 {
                continue;
            }
            let hosts = tokens[0];
            if !any_host_field_matches(hosts, &names) {
                continue;
            }
            let Ok(parsed) = parse_public_key_base64(tokens[2]) else { continue };
            if parsed == *ca_key {
                return true;
            }
        }
    }
    false
}

fn learn_line(host: &str, port: u16, key: &PublicKey, path: &Path, prefix: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let host_entry = host_entry_name(host, port);
    let openssh = key
        .to_openssh()
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, format!("{e}")))?;
    let mut opts = OpenOptions::new();
    opts.read(true).append(true).create(true);
    #[cfg(unix)]
    opts.mode(0o600);
    let mut file = opts.open(path)?;
    let mut ends_newline = false;
    let len = file.metadata()?.len();
    if len > 0 {
        file.seek(SeekFrom::End(-1))?;
        let mut b = [0u8; 1];
        file.read_exact(&mut b)?;
        ends_newline = b[0] == b'\n';
    }
    file.seek(SeekFrom::End(0))?;
    let mut out = String::new();
    if !ends_newline {
        out.push('\n');
    }
    out.push_str(&format!("{prefix}{host_entry} {openssh}\n"));
    file.write_all(out.as_bytes())
}

pub fn learn_host_key(host: &str, port: u16, key: &PublicKey, path: &Path) -> std::io::Result<()> {
    learn_line(host, port, key, path, "")
}

pub fn learn_authority(host: &str, port: u16, ca_key: &PublicKey, path: &Path) -> std::io::Result<()> {
    learn_line(host, port, ca_key, path, "@cert-authority ")
}

pub fn resolved_host_key_paths(rc: &crate::ssh::config::Resolved) -> (Vec<PathBuf>, Option<PathBuf>) {
    let home = crate::pty::resolve_home();
    let expand = |s: &str| -> PathBuf {
        if let Some(rest) = s.strip_prefix("~/") {
            PathBuf::from(&home).join(rest)
        } else if Path::new(s).is_absolute() {
            PathBuf::from(s)
        } else {
            PathBuf::from(&home).join(".ssh").join(s)
        }
    };
    let mut paths: Vec<PathBuf> = Vec::new();
    let mut learn: Option<PathBuf> = None;
    if !rc.user_known_hosts_none {
        if rc.user_known_hosts.is_empty() {
            let p = PathBuf::from(&home).join(".ssh").join("known_hosts");
            learn = Some(p.clone());
            paths.push(p);
        } else {
            for p in &rc.user_known_hosts {
                let pb = expand(p);
                if learn.is_none() {
                    learn = Some(pb.clone());
                }
                paths.push(pb);
            }
        }
    }
    if !rc.global_known_hosts_none {
        if rc.global_known_hosts.is_empty() {
            paths.push(PathBuf::from("/etc/ssh/ssh_known_hosts"));
        } else {
            for p in &rc.global_known_hosts {
                paths.push(expand(p));
            }
        }
    }
    (paths, learn)
}

pub fn fingerprint(key: &PublicKey) -> String {
    format!("{}", key.fingerprint(russh::keys::HashAlg::Sha256))
}

