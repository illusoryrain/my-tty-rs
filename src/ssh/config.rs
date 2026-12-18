//! ~/.ssh/config 解析与主机列表管理。
use crate::pty;
use std::fs;
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

pub const MAX_HOSTS: usize = 256;
pub const MAX_CONFIG_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strict {
    Yes,
    AcceptNew,
    No,
}

#[derive(Debug, Clone)]
pub struct Resolved {
    pub host_name: String,
    pub user: String,
    pub port: u16,
    pub identity_files: Vec<String>,
    pub certificate_files: Vec<String>,
    pub identities_only: bool,
    pub user_known_hosts: Vec<String>,
    pub global_known_hosts: Vec<String>,
    pub user_known_hosts_none: bool,
    pub global_known_hosts_none: bool,
    pub strict: Strict,
    pub host_key_alias: Option<String>,
    pub proxy_jump: Option<String>,
    pub connect_timeout: u32,
    pub server_alive_interval: u32,
    pub server_alive_count_max: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigError {
    Unreadable,
    UnsupportedKeyword,
    UnsupportedMatch,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddParams {
    pub host: String,
    pub user: String,
    pub port: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AddError {
    InvalidCommand,
    HostExists,
    HostNotFound,
    ConfigWriteFailed,
    ConfigUnreadable,
}

pub fn valid_token(value: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    for c in value.chars() {
        match c {
            ' ' | '\t' | '\r' | '\n' | '#' | '"' | '\'' => return false,
            _ => {
                let code = c as u32;
                if code < 0x20 || code == 0x7f {
                    return false;
                }
            }
        }
    }
    true
}

pub fn parse_add_command(text: &str) -> Result<AddParams, AddError> {
    let mut tokens = text.split_whitespace();
    let first = tokens.next().ok_or(AddError::InvalidCommand)?;
    if first != "ssh" {
        return Err(AddError::InvalidCommand);
    }
    let mut host: Option<String> = None;
    let mut user = String::new();
    let mut port: u16 = 22;
    let mut saw_port = false;
    while let Some(token) = tokens.next() {
        if token == "-p" {
            if saw_port {
                return Err(AddError::InvalidCommand);
            }
            let value = tokens.next().ok_or(AddError::InvalidCommand)?;
            port = value.parse::<u16>().map_err(|_| AddError::InvalidCommand)?;
            if port == 0 {
                return Err(AddError::InvalidCommand);
            }
            saw_port = true;
            continue;
        }
        if token == "-l" {
            if !user.is_empty() {
                return Err(AddError::InvalidCommand);
            }
            let value = tokens.next().ok_or(AddError::InvalidCommand)?;
            if !valid_token(value) {
                return Err(AddError::InvalidCommand);
            }
            user = value.to_string();
            continue;
        }
        if token.starts_with('-') {
            return Err(AddError::InvalidCommand);
        }
        if host.is_some() {
            return Err(AddError::InvalidCommand);
        }
        if let Some(at) = token.find('@') {
            if !user.is_empty() {
                return Err(AddError::InvalidCommand);
            }
            let name = &token[..at];
            let address = &token[at + 1..];
            if !valid_token(name) || !valid_token(address) || address.contains('@') {
                return Err(AddError::InvalidCommand);
            }
            user = name.to_string();
            host = Some(address.to_string());
        } else {
            if !valid_token(token) {
                return Err(AddError::InvalidCommand);
            }
            host = Some(token.to_string());
        }
    }
    let address = host.ok_or(AddError::InvalidCommand)?;
    Ok(AddParams { host: address, user, port })
}

fn is_pattern(alias: &str) -> bool {
    alias.starts_with('!') || alias.contains('*') || alias.contains('?')
}

pub fn parse_hosts(data: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in data.lines() {
        let mut line = raw.trim_matches(|c| c == ' ' || c == '\t' || c == '\r');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(hash) = line.find('#') {
            line = line[..hash].trim_end_matches(|c| c == ' ' || c == '\t');
        }
        let mut parts = line.split_whitespace();
        let Some(key) = parts.next() else { continue };
        if !key.eq_ignore_ascii_case("Host") {
            continue;
        }
        for alias in parts {
            if !valid_token(alias) || is_pattern(alias) {
                continue;
            }
            if out.iter().any(|h| h == alias) {
                continue;
            }
            if out.len() >= MAX_HOSTS {
                return out;
            }
            out.push(alias.to_string());
        }
    }
    out
}

pub fn config_path() -> PathBuf {
    PathBuf::from(pty::resolve_home()).join(".ssh").join("config")
}

fn expand_home(path: &str) -> PathBuf {
    let home = pty::resolve_home();
    if path == "~" {
        return PathBuf::from(home);
    }
    if let Some(rest) = path.strip_prefix("~/") {
        return PathBuf::from(home).join(rest);
    }
    if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        PathBuf::from(home).join(path)
    }
}

pub fn list_hosts() -> Result<Vec<String>, ConfigError> {
    let path = config_path();
    match fs::read(&path) {
        Ok(bytes) => {
            if bytes.len() > MAX_CONFIG_BYTES {
                return Err(ConfigError::Unreadable);
            }
            Ok(parse_hosts(&String::from_utf8_lossy(&bytes)))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(_) => Err(ConfigError::Unreadable),
    }
}

pub fn append_host(spec: &AddParams) -> Result<(), AddError> {
    if !valid_token(&spec.host) || (!spec.user.is_empty() && !valid_token(&spec.user)) || spec.port == 0 {
        return Err(AddError::InvalidCommand);
    }
    let path = config_path();
    let existing = match fs::read(&path) {
        Ok(b) => {
            if b.len() > MAX_CONFIG_BYTES {
                return Err(AddError::ConfigUnreadable);
            }
            Some(b)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => return Err(AddError::ConfigUnreadable),
    };
    let data = String::from_utf8_lossy(existing.as_deref().unwrap_or(b"")).into_owned();
    let hosts = parse_hosts(&data);
    if hosts.iter().any(|h| h == &spec.host) {
        return Err(AddError::HostExists);
    }
    let Some(dir) = path.parent() else { return Err(AddError::ConfigWriteFailed) };
    ensure_private_dir(dir).map_err(|_| AddError::ConfigWriteFailed)?;
    let prefix = if !data.is_empty() && !data.ends_with('\n') { "\n" } else { "" };
    let block = if !spec.user.is_empty() {
        format!(
            "{prefix}\n# Added by my-tty\nHost {}\n    HostName {}\n    User {}\n    Port {}\n",
            spec.host, spec.host, spec.user, spec.port
        )
    } else {
        format!(
            "{prefix}\n# Added by my-tty\nHost {}\n    HostName {}\n    Port {}\n",
            spec.host, spec.host, spec.port
        )
    };
    let mut f = open_append_private(&path).map_err(|_| AddError::ConfigWriteFailed)?;
    f.write_all(block.as_bytes()).map_err(|_| AddError::ConfigWriteFailed)?;
    Ok(())
}

fn find_host_block(data: &str, alias: &str) -> Option<(usize, usize)> {
    let bytes = data.as_bytes();
    let mut pos = 0usize;
    let mut start: Option<usize> = None;
    while pos < bytes.len() {
        let line_end = data[pos..].find('\n').map(|i| pos + i).unwrap_or(bytes.len());
        let line = data[pos..line_end].trim_matches(|c| c == ' ' || c == '\t' || c == '\r');
        let mut tokens = line.split_whitespace();
        if let Some(key) = tokens.next() {
            let is_host = key.eq_ignore_ascii_case("Host");
            let is_match = key.eq_ignore_ascii_case("Match");
            if is_host || is_match {
                if let Some(s) = start {
                    return Some((s, pos));
                }
                if is_host {
                    for token in tokens {
                        if token == alias {
                            start = Some(pos);
                            break;
                        }
                    }
                }
            }
        }
        pos = if line_end < bytes.len() { line_end + 1 } else { line_end };
        if line_end == bytes.len() {
            break;
        }
    }
    start.map(|s| (s, bytes.len()))
}

fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(dir)
    }
}

fn open_append_private(path: &Path) -> std::io::Result<fs::File> {
    let mut opts = fs::OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    opts.mode(0o600);
    opts.open(path)
}

fn replace_config_data(data: &str) -> Result<(), AddError> {
    let path = config_path();
    #[cfg(unix)]
    let mode = {
        let meta = fs::metadata(&path).map_err(|_| AddError::ConfigWriteFailed)?;
        meta.permissions().mode() & 0o7777
    };
    let parent = path.parent().ok_or(AddError::ConfigWriteFailed)?;
    let rand: [u8; 8] = crate::util::random_bytes();
    let tmp = parent.join(format!(".my-tty-config-{}.tmp", crate::util::hex_lower(&rand)));
    {
        let mut opts = fs::OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(unix)]
        opts.mode(0o600);
        let mut f = opts.open(&tmp).map_err(|_| AddError::ConfigWriteFailed)?;
        f.write_all(data.as_bytes()).map_err(|_| AddError::ConfigWriteFailed)?;
        #[cfg(unix)]
        {
            let _ = f.set_permissions(fs::Permissions::from_mode(mode));
        }
    }
    match fs::rename(&tmp, &path) {
        Ok(()) => Ok(()),
        Err(_) => {
            let _ = fs::remove_file(&tmp);
            Err(AddError::ConfigWriteFailed)
        }
    }
}

pub fn remove_host(alias: &str) -> Result<(), AddError> {
    let path = config_path();
    let data = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(AddError::HostNotFound),
        Err(_) => return Err(AddError::ConfigUnreadable),
    };
    let Some((start, end)) = find_host_block(&data, alias) else {
        return Err(AddError::HostNotFound);
    };
    let line_end = data[start..].find('\n').map(|i| start + i).unwrap_or(data.len());
    let line = data[start..line_end].trim_matches(|c| c == ' ' || c == '\t' || c == '\r');
    let mut tokens = line.split_whitespace();
    let _ = tokens.next();
    let remaining: Vec<&str> = tokens.filter(|t| *t != alias).collect();
    if remaining.is_empty() && line.split_whitespace().count() <= 1 {
        return Err(AddError::HostNotFound);
    }
    let mut out = String::new();
    if !remaining.is_empty() {
        out.push_str(&data[..start]);
        out.push_str("Host");
        for t in remaining {
            out.push(' ');
            out.push_str(t);
        }
        if line_end < data.len() {
            out.push_str(&data[line_end..]);
        } else {
            out.push('\n');
        }
    } else {
        let mut start = start;
        if start > 0 {
            let before_end = start - 1;
            let prev_nl = if before_end == 0 { None } else { data[..before_end].rfind('\n') };
            let prev_start = prev_nl.map(|p| p + 1).unwrap_or(0);
            if data[prev_start..start].trim_matches(|c| c == ' ' || c == '\t' || c == '\r' || c == '\n') == "# Added by my-tty" {
                start = prev_start;
            }
        }
        out.push_str(&data[..start]);
        out.push_str(&data[end..]);
    }
    replace_config_data(&out)?;
    Ok(())
}

fn strip_inline_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut in_quote = false;
    let mut i = 0usize;
    while i < bytes.len() {
        let ch = bytes[i];
        if in_quote && ch == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if ch == b'"' {
            in_quote = !in_quote;
            i += 1;
            continue;
        }
        if ch == b'#' && !in_quote && (i == 0 || bytes[i - 1] == b' ' || bytes[i - 1] == b'\t') {
            return line[..i].trim_end_matches(|c| c == ' ' || c == '\t');
        }
        i += 1;
    }
    line
}

pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let mut dp = vec![vec![false; t.len() + 1]; p.len() + 1];
    dp[0][0] = true;
    for i in 0..=p.len() {
        for j in 0..=t.len() {
            if !dp[i][j] {
                continue;
            }
            if i < p.len() {
                match p[i] {
                    '*' => {
                        dp[i + 1][j] = true;
                        if j < t.len() {
                            dp[i][j + 1] = true;
                        }
                    }
                    '?' => {
                        if j < t.len() {
                            dp[i + 1][j + 1] = true;
                        }
                    }
                    '[' => {
                        // minimal character class support
                        if let Some(close_rel) = p[i + 1..].iter().position(|c| *c == ']') {
                            let close = i + 1 + close_rel;
                            if j < t.len() {
                                let mut neg = false;
                                let mut k = i + 1;
                                if k < close && p[k] == '!' {
                                    neg = true;
                                    k += 1;
                                }
                                let mut matched = false;
                                while k < close {
                                    if k + 2 < close && p[k + 1] == '-' {
                                        let lo = p[k];
                                        let hi = p[k + 2];
                                        if t[j] >= lo && t[j] <= hi {
                                            matched = true;
                                        }
                                        k += 3;
                                    } else {
                                        if p[k] == t[j] {
                                            matched = true;
                                        }
                                        k += 1;
                                    }
                                }
                                if matched != neg {
                                    dp[close + 1][j + 1] = true;
                                }
                            }
                        }
                    }
                    c => {
                        if j < t.len() && c == t[j] {
                            dp[i + 1][j + 1] = true;
                        }
                    }
                }
            }
        }
    }
    dp[p.len()][t.len()]
}

pub fn host_list_matches(list: &str, alias: &str) -> bool {
    let mut positive = false;
    for raw in list.split(|c: char| c == ' ' || c == '\t' || c == ',') {
        if raw.is_empty() {
            continue;
        }
        let (negated, pattern) = if let Some(rest) = raw.strip_prefix('!') {
            (true, rest)
        } else {
            (false, raw)
        };
        if !glob_match(pattern, alias) {
            continue;
        }
        if negated {
            return false;
        }
        positive = true;
    }
    positive
}

struct State {
    home: String,
    alias: String,
    out: Resolved,
    depth: usize,
    seen_hostname: bool,
    seen_user: bool,
    seen_port: bool,
    seen_identities_only: bool,
    seen_strict: bool,
    seen_host_key_alias: bool,
    seen_proxy_jump: bool,
    seen_connect_timeout: bool,
    seen_alive_interval: bool,
    seen_alive_count: bool,
    seen_user_known_hosts: bool,
    seen_global_known_hosts: bool,
    active: bool,
}

fn parse_file(st: &mut State, path: &Path) -> Result<(), ConfigError> {
    if st.depth > 16 {
        return Err(ConfigError::Unreadable);
    }
    let data = match fs::read(path) {
        Ok(b) => {
            if b.len() > 1024 * 1024 {
                return Err(ConfigError::Unreadable);
            }
            b
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(ConfigError::Unreadable),
    };
    let text = String::from_utf8_lossy(&data);
    for raw in text.lines() {
        let line = strip_inline_comment(raw.trim_matches(|c| c == ' ' || c == '\t' || c == '\r'));
        if line.is_empty() {
            continue;
        }
        let key_end = line.find(|c: char| c == ' ' || c == '\t' || c == '=').unwrap_or(line.len());
        let key = &line[..key_end];
        let mut value = line[key_end..].trim_matches(|c| c == ' ' || c == '\t' || c == '=');
        if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
            value = &value[1..value.len() - 1];
        }
        let key_lower = key.to_ascii_lowercase();
        if key_lower == "host" {
            st.active = host_list_matches(value, &st.alias);
            continue;
        }
        if key_lower == "match" {
            st.active = match_condition(st, value)?;
            continue;
        }
        if key_lower == "include" {
            include_file(st, value)?;
            continue;
        }
        if !st.active {
            continue;
        }
        match key_lower.as_str() {
            "hostname" => {
                if !st.seen_hostname && !value.is_empty() {
                    st.out.host_name = value.to_string();
                    st.seen_hostname = true;
                }
            }
            "user" => {
                if !st.seen_user && !value.is_empty() {
                    st.out.user = value.to_string();
                    st.seen_user = true;
                }
            }
            "port" => {
                if !st.seen_port {
                    if let Ok(p) = value.parse::<u16>() {
                        if p != 0 {
                            st.out.port = p;
                            st.seen_port = true;
                        }
                    }
                }
            }
            "identityfile" => {
                if !value.is_empty() {
                    st.out.identity_files.push(value.to_string());
                }
            }
            "certificatefile" => {
                if !value.is_empty() {
                    st.out.certificate_files.push(value.to_string());
                }
            }
            "identitiesonly" => {
                if !st.seen_identities_only {
                    st.out.identities_only = matches!(value.to_ascii_lowercase().as_str(), "yes" | "true" | "on");
                    st.seen_identities_only = true;
                }
            }
            "userknownhostsfile" => {
                if !st.seen_user_known_hosts {
                    st.seen_user_known_hosts = true;
                    let tokens: Vec<&str> = value.split_whitespace().collect();
                    if tokens.len() == 1 && tokens[0].eq_ignore_ascii_case("none") {
                        st.out.user_known_hosts_none = true;
                    } else {
                        st.out.user_known_hosts.extend(tokens.into_iter().map(|s| s.to_string()));
                    }
                }
            }
            "globalknownhostsfile" => {
                if !st.seen_global_known_hosts {
                    st.seen_global_known_hosts = true;
                    let tokens: Vec<&str> = value.split_whitespace().collect();
                    if tokens.len() == 1 && tokens[0].eq_ignore_ascii_case("none") {
                        st.out.global_known_hosts_none = true;
                    } else {
                        st.out.global_known_hosts.extend(tokens.into_iter().map(|s| s.to_string()));
                    }
                }
            }
            "stricthostkeychecking" => {
                if !st.seen_strict {
                    st.out.strict = match value.to_ascii_lowercase().as_str() {
                        "yes" | "true" => Strict::Yes,
                        "no" | "false" | "off" => Strict::No,
                        _ => Strict::AcceptNew,
                    };
                    st.seen_strict = true;
                }
            }
            "hostkeyalias" => {
                if !st.seen_host_key_alias && !value.is_empty() {
                    st.out.host_key_alias = Some(value.to_string());
                    st.seen_host_key_alias = true;
                }
            }
            "proxyjump" => {
                if !st.seen_proxy_jump && !value.is_empty() {
                    st.out.proxy_jump = if value.eq_ignore_ascii_case("none") { None } else { Some(value.to_string()) };
                    st.seen_proxy_jump = true;
                }
            }
            "connecttimeout" => {
                if !st.seen_connect_timeout {
                    if let Ok(n) = value.parse::<u32>() {
                        st.out.connect_timeout = n;
                        st.seen_connect_timeout = true;
                    }
                }
            }
            "serveraliveinterval" => {
                if !st.seen_alive_interval {
                    if let Ok(n) = value.parse::<u32>() {
                        st.out.server_alive_interval = n;
                        st.seen_alive_interval = true;
                    }
                }
            }
            "serveralivecountmax" => {
                if !st.seen_alive_count {
                    if let Ok(n) = value.parse::<u32>() {
                        st.out.server_alive_count_max = n;
                        st.seen_alive_count = true;
                    }
                }
            }
            "proxycommand" => return Err(ConfigError::UnsupportedKeyword),
            "ciphers" | "kexalgorithms" | "macs" | "hostkeyalgorithms" | "pubkeyacceptedalgorithms" => {
                return Err(ConfigError::UnsupportedKeyword)
            }
            "compression" => {
                let v = value.to_ascii_lowercase();
                if v != "none" && v != "no" && v != "off" {
                    return Err(ConfigError::UnsupportedKeyword);
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn match_condition(st: &mut State, value: &str) -> Result<bool, ConfigError> {
    let tokens: Vec<&str> = value.split_whitespace().collect();
    if tokens.is_empty() {
        return Ok(false);
    }
    if tokens.len() == 1 && tokens[0].eq_ignore_ascii_case("all") {
        return Ok(true);
    }
    let mut i = 0;
    let mut ok = true;
    while i < tokens.len() {
        let key = tokens[i].to_ascii_lowercase();
        let Some(pattern) = tokens.get(i + 1) else {
            return Err(ConfigError::UnsupportedMatch);
        };
        let matched = match key.as_str() {
            "host" => host_list_matches(pattern, &st.alias),
            "originalhost" => host_list_matches(pattern, &st.alias),
            "user" => pattern.split(',').any(|p| glob_match(p, &st.out.user)),
            "all" => true,
            _ => return Err(ConfigError::UnsupportedMatch),
        };
        if !matched {
            ok = false;
        }
        i += 2;
    }
    Ok(ok)
}

fn include_file(st: &mut State, value: &str) -> Result<(), ConfigError> {
    let saved_active = st.active;
    let pattern = if let Some(rest) = value.strip_prefix("~/") {
        format!("{}/{}", st.home, rest)
    } else if Path::new(value).is_absolute() {
        value.to_string()
    } else {
        format!("{}/.ssh/{}", st.home, value)
    };
    let result = (|| -> Result<(), ConfigError> {
        if pattern.ends_with("/*") {
            let dir_path = &pattern[..pattern.len() - 2];
            if let Ok(rd) = fs::read_dir(dir_path) {
                let mut files: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
                files.sort();
                for f in files {
                    st.depth += 1;
                    let r = parse_file(st, &f);
                    st.depth -= 1;
                    r?;
                }
            }
            return Ok(());
        }
        if pattern.contains('*') || pattern.contains('?') {
            let p = Path::new(&pattern);
            if let (Some(parent), Some(name)) = (p.parent(), p.file_name().and_then(|s| s.to_str())) {
                if let Ok(rd) = fs::read_dir(parent) {
                    let mut files: Vec<PathBuf> = rd
                        .flatten()
                        .filter(|e| e.file_name().to_str().map(|n| glob_match(name, n)).unwrap_or(false))
                        .map(|e| e.path())
                        .collect();
                    files.sort();
                    for f in files {
                        st.depth += 1;
                        let r = parse_file(st, &f);
                        st.depth -= 1;
                        r?;
                    }
                }
            }
            return Ok(());
        }
        st.depth += 1;
        let r = parse_file(st, Path::new(&pattern));
        st.depth -= 1;
        r
    })();
    st.active = saved_active;
    result
}

pub fn resolve(alias: &str) -> Result<Resolved, ConfigError> {
    let home = pty::resolve_home();
    let default_user = std::env::var("USER")
        .ok()
        .or_else(|| pty::resolve_account().map(|a| a.user))
        .unwrap_or_else(|| "root".to_string());
    let out = Resolved {
        host_name: alias.to_string(),
        user: default_user,
        port: 22,
        identity_files: Vec::new(),
        certificate_files: Vec::new(),
        identities_only: false,
        user_known_hosts: Vec::new(),
        global_known_hosts: Vec::new(),
        user_known_hosts_none: false,
        global_known_hosts_none: false,
        strict: Strict::AcceptNew,
        host_key_alias: None,
        proxy_jump: None,
        connect_timeout: 0,
        server_alive_interval: 0,
        server_alive_count_max: 3,
    };
    let mut st = State {
        home: home.clone(),
        alias: alias.to_string(),
        out,
        depth: 0,
        seen_hostname: false,
        seen_user: false,
        seen_port: false,
        seen_identities_only: false,
        seen_strict: false,
        seen_host_key_alias: false,
        seen_proxy_jump: false,
        seen_connect_timeout: false,
        seen_alive_interval: false,
        seen_alive_count: false,
        seen_user_known_hosts: false,
        seen_global_known_hosts: false,
        active: true,
    };
    let path = PathBuf::from(&home).join(".ssh").join("config");
    parse_file(&mut st, &path)?;
    Ok(st.out)
}

pub fn expand_config_path(value: &str) -> PathBuf {
    expand_home(value)
}
