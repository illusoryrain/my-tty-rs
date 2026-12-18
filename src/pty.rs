//! 平台 PTY 与 shell 环境（Linux/macOS Unix 与 Windows ConPTY）。
use portable_pty::{Child, MasterPty, PtySize};
use std::io::{Read, Write};

#[derive(Clone, Debug)]
pub struct Account {
    pub user: String,
    #[cfg_attr(windows, allow(dead_code))]
    pub home: String,
}

pub struct SpawnedPty {
    pub master: Box<dyn MasterPty + Send>,
    pub reader: Box<dyn Read + Send>,
    pub writer: Box<dyn Write + Send>,
    pub child: Box<dyn Child + Send + Sync>,
    pub pid: Option<u32>,
}

pub fn resize_master(master: &(dyn MasterPty + Send), cols: u16, rows: u16) {
    let _ = master.resize(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 });
}

#[cfg(unix)]
mod unix_impl {
    use super::{Account, SpawnedPty};
    use portable_pty::{native_pty_system, CommandBuilder, PtySize};
    use std::collections::BTreeMap;
    use std::ffi::OsString;
    use std::fs;

    const DEFAULT_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

    pub fn resolve_account() -> Option<Account> {
        let uid = unsafe { libc::getuid() };
        let data = fs::read_to_string("/etc/passwd").ok()?;
        for raw in data.lines() {
            let line = raw.trim_end_matches('\r');
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let fields: Vec<&str> = line.split(':').collect();
            if fields.len() < 7 {
                continue;
            }
            let Ok(parsed) = fields[2].parse::<u32>() else { continue };
            if parsed == uid && !fields[0].is_empty() && !fields[5].is_empty() {
                return Some(Account {
                    user: fields[0].to_string(),
                    home: fields[5].to_string(),
                });
            }
        }
        None
    }

    fn home_accessible(path: &str) -> bool {
        if !path.starts_with('/') {
            return false;
        }
        let Ok(c) = std::ffi::CString::new(path) else { return false };
        unsafe { libc::access(c.as_ptr(), libc::X_OK) == 0 }
    }

    pub fn resolve_home() -> String {
        if let Ok(home) = std::env::var("HOME") {
            if home_accessible(&home) {
                return home;
            }
        }
        if let Some(acct) = resolve_account() {
            return acct.home;
        }
        "/".to_string()
    }

    fn parse_env_line(line_raw: &str) -> Option<(String, String)> {
        let line = line_raw.trim();
        if line.is_empty() || line.starts_with('#') {
            return None;
        }
        let eq = line.find('=')?;
        let key = line[..eq].trim();
        let mut value = line[eq + 1..].trim();
        if key.is_empty() {
            return None;
        }
        let mut chars = key.chars();
        let first = chars.next()?;
        if !(first.is_ascii_alphabetic() || first == '_') {
            return None;
        }
        if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return None;
        }
        if value.len() >= 2
            && ((value.starts_with('"') && value.ends_with('"'))
                || (value.starts_with('\'') && value.ends_with('\'')))
        {
            value = &value[1..value.len() - 1];
        }
        Some((key.to_string(), value.to_string()))
    }

    fn build_env(shell: &str) -> (String, Vec<(String, OsString)>) {
        let account = resolve_account();
        let home = resolve_home();
        let mut env: BTreeMap<String, OsString> = BTreeMap::new();
        env.insert("HOME".into(), OsString::from(&home));
        if let Some(a) = &account {
            env.insert("USER".into(), OsString::from(&a.user));
            env.insert("LOGNAME".into(), OsString::from(&a.user));
        }
        env.insert("SHELL".into(), OsString::from(shell));

        for (key, value) in std::env::vars_os() {
            let Some(k) = key.to_str() else { continue };
            if k == "MYTTY_PASSWORD"
                || k == "HOME"
                || k == "SHELL"
                || k == "TERM"
                || k == "COLORTERM"
                || (k == "USER" && env.contains_key("USER"))
                || (k == "LOGNAME" && env.contains_key("LOGNAME"))
            {
                continue;
            }
            env.insert(k.to_string(), value);
        }
        if !env.contains_key("PATH") {
            env.insert("PATH".into(), OsString::from(DEFAULT_PATH));
        }
        env.insert("TERM".into(), OsString::from("xterm-256color"));
        env.insert("COLORTERM".into(), OsString::from("truecolor"));

        if let Ok(data) = fs::read("/etc/environment") {
            if data.len() <= 64 * 1024 {
                let text = String::from_utf8_lossy(&data);
                for line in text.lines() {
                    if let Some((k, v)) = parse_env_line(line) {
                        if k == "MYTTY_PASSWORD" || env.contains_key(&k) {
                            continue;
                        }
                        env.insert(k, OsString::from(v));
                    }
                }
            }
        }
        if !env.contains_key("LANG") && !env.contains_key("LC_ALL") {
            env.insert("LANG".into(), OsString::from("C.UTF-8"));
        }
        (home, env.into_iter().collect())
    }

    pub fn spawn_local(shell: &str, cols: u16, rows: u16) -> Result<SpawnedPty, String> {
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 })
            .map_err(|e| format!("openpty: {e}"))?;
        let (home, envs) = build_env(shell);
        let mut cmd = CommandBuilder::new_default_prog();
        cmd.env_clear();
        for (k, v) in envs {
            cmd.env(k, v);
        }
        cmd.env("SHELL", shell);
        cmd.env("HOME", &home);
        cmd.cwd(&home);
        let child = pair.slave.spawn_command(cmd).map_err(|e| format!("spawn: {e}"))?;
        drop(pair.slave);
        let reader = pair.master.try_clone_reader().map_err(|e| format!("pty reader: {e}"))?;
        let writer = pair.master.take_writer().map_err(|e| format!("pty writer: {e}"))?;
        let pid = child.process_id();
        Ok(SpawnedPty { master: pair.master, reader, writer, child, pid })
    }

    /// Kill every process whose session id equals `sid`, except the session leader itself.
    pub fn kill_session_children(sid: u32) {
        let Ok(proc_dir) = fs::read_dir("/proc") else { return };
        for ent in proc_dir.flatten() {
            let name = ent.file_name();
            let Some(name_str) = name.to_str() else { continue };
            let Ok(pid) = name_str.parse::<u32>() else { continue };
            if pid <= 1 || pid == sid {
                continue;
            }
            let Ok(stat) = fs::read(format!("/proc/{pid}/stat")) else { continue };
            let Ok(text) = String::from_utf8(stat) else { continue };
            let Some(rparen) = text.rfind(')') else { continue };
            let rest = &text[rparen + 1..];
            let mut fields = rest.split_whitespace();
            let _ = fields.next();
            let _ = fields.next();
            let _ = fields.next();
            let Some(session_text) = fields.next() else { continue };
            let Ok(session) = session_text.parse::<u32>() else { continue };
            if session == sid {
                unsafe { libc::kill(pid as i32, libc::SIGKILL); }
            }
        }
    }

    pub fn read_proc_cwd(pid: u32) -> Option<String> {
        let path = format!("/proc/{pid}/cwd");
        let target = fs::read_link(path).ok()?;
        target.to_str().map(|s| s.to_string())
    }
}

#[cfg(windows)]
mod windows_impl {
    use super::{Account, SpawnedPty};
    use portable_pty::{native_pty_system, CommandBuilder, PtySize};
    use std::collections::BTreeMap;
    use std::ffi::OsString;
    use std::path::Path;
    use std::process::{Command, Stdio};

    pub fn resolve_account() -> Option<Account> {
        let user = std::env::var("USERNAME").ok().filter(|s| !s.is_empty())?;
        let home = resolve_home();
        Some(Account { user, home })
    }

    pub fn resolve_home() -> String {
        if let Ok(home) = std::env::var("HOME") {
            if !home.is_empty() && Path::new(&home).is_dir() {
                return home;
            }
        }
        if let Ok(profile) = std::env::var("USERPROFILE") {
            if !profile.is_empty() {
                return profile;
            }
        }
        if let (Ok(drive), Ok(path)) = (std::env::var("HOMEDRIVE"), std::env::var("HOMEPATH")) {
            let combined = format!("{drive}{path}");
            if !combined.is_empty() {
                return combined;
            }
        }
        std::env::current_dir().map(|p| p.to_string_lossy().to_string()).unwrap_or_else(|_| "C:\\".to_string())
    }

    fn build_env(shell: &str) -> (String, Vec<(String, OsString)>) {
        let home = resolve_home();
        let mut env: BTreeMap<String, OsString> = BTreeMap::new();
        for (key, value) in std::env::vars_os() {
            let Some(k) = key.to_str() else { continue };
            if matches!(k, "MYTTY_PASSWORD" | "HOME" | "USERPROFILE" | "SHELL" | "TERM" | "COLORTERM") {
                continue;
            }
            env.insert(k.to_string(), value);
        }
        env.insert("HOME".into(), OsString::from(&home));
        env.insert("USERPROFILE".into(), OsString::from(&home));
        env.insert("SHELL".into(), OsString::from(shell));
        env.insert("TERM".into(), OsString::from("xterm-256color"));
        env.insert("COLORTERM".into(), OsString::from("truecolor"));
        (home, env.into_iter().collect())
    }

    pub fn spawn_local(shell: &str, cols: u16, rows: u16) -> Result<SpawnedPty, String> {
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 })
            .map_err(|e| format!("openpty: {e}"))?;
        let (home, envs) = build_env(shell);
        let mut cmd = CommandBuilder::new(shell);
        cmd.env_clear();
        for (k, v) in envs {
            cmd.env(k, v);
        }
        cmd.cwd(&home);
        let child = pair.slave.spawn_command(cmd).map_err(|e| format!("spawn: {e}"))?;
        drop(pair.slave);
        let reader = pair.master.try_clone_reader().map_err(|e| format!("pty reader: {e}"))?;
        let writer = pair.master.take_writer().map_err(|e| format!("pty writer: {e}"))?;
        let pid = child.process_id();
        Ok(SpawnedPty { master: pair.master, reader, writer, child, pid })
    }

    pub fn kill_process_tree(pid: u32) {
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    pub fn read_proc_cwd(_pid: u32) -> Option<String> {
        None
    }
}

#[cfg(unix)]
pub use unix_impl::{kill_session_children, read_proc_cwd, resolve_account, resolve_home, spawn_local};
#[cfg(windows)]
pub use windows_impl::{kill_process_tree, read_proc_cwd, resolve_account, resolve_home, spawn_local};
