//! 进程级配置：默认值 < 配置文件 < 环境变量 < 命令行。
use serde::Deserialize;
use std::env;
use std::fs;
use std::net::Ipv4Addr;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const DEFAULT_CONFIG_PATH: &str = "my-tty.json";

#[derive(Clone, Debug)]
pub struct Config {
    pub host: String,
    pub port: u16,
    pub shell: String,
    pub password: Option<String>,
    pub session_ttl_days: u32,
    pub session_idle_hours: u32,
    pub max_tcp_connections: u32,
    pub max_terminals: u32,
    pub pty_idle_minutes: u32,
}

fn default_shell() -> String {
    #[cfg(windows)]
    {
        if let Ok(comspec) = std::env::var("ComSpec") {
            if !comspec.is_empty() {
                return comspec;
            }
        }
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string());
        return format!("{root}\\System32\\cmd.exe");
    }
    #[cfg(not(windows))]
    {
        if let Ok(shell) = std::env::var("SHELL") {
            if !shell.is_empty() {
                return shell;
            }
        }
        "/bin/bash".to_string()
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".into(),
            port: 7387,
            shell: default_shell(),
            password: None,
            session_ttl_days: 7,
            session_idle_hours: 24,
            max_tcp_connections: 0,
            max_terminals: 0,
            pty_idle_minutes: 30,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigError {
    UnknownArgument,
    InvalidPort,
    InvalidNumber,
    InvalidHost,
    EmptyPassword,
    WeakPassword,
    InvalidShell,
    ShellNotFound,
    InvalidSessionTtl,
    InvalidPtyIdle,
    ConfigReadFailed,
    ConfigInvalid,
    Help,
}

impl ConfigError {
    pub fn describe(&self) -> &'static str {
        match self {
            ConfigError::UnknownArgument => "未知参数",
            ConfigError::InvalidPort => "端口不合法",
            ConfigError::InvalidNumber => "数字不合法（需要非负整数）",
            ConfigError::InvalidHost => "监听地址必须是 IPv4 字面量",
            ConfigError::EmptyPassword => "密码不能为空",
            ConfigError::WeakPassword => "密码太弱：至少 8 位，且不能使用 change-me/password",
            ConfigError::InvalidShell => "shell 必须是绝对路径",
            ConfigError::ShellNotFound => "shell 不存在或不可执行",
            ConfigError::InvalidSessionTtl => "登录有效期必须在 1–365 天，空闲超时不得超过 8760 小时",
            ConfigError::InvalidPtyIdle => "pty 保留时间不得超过 7 天（10080 分钟）",
            ConfigError::ConfigReadFailed => "配置文件读取失败",
            ConfigError::ConfigInvalid => "配置文件不是合法 JSON 或字段类型不对",
            ConfigError::Help => "",
        }
    }
}

pub const USAGE: &str = concat!(
"用法: my-tty [选项]\n",
"\n",
"  --config <path>      配置文件（默认 ./my-tty.json，存在才加载）\n",
"  --host <ipv4>        监听地址（默认 127.0.0.1）\n",
"  --port <1-65535>     监听端口（默认 7387）\n",
"  --shell <path>       登录 shell（默认 $SHELL 或平台默认 shell）\n",
"  --password <secret>  登录密码；不填则每次启动随机生成\n",
"  --version            显示版本\n",
"  --session-ttl-days <n>  登录有效期，默认 7 天\n",
"  --session-idle-hours <n>  空闲超时，默认 24 小时（0 关闭）\n",
"  --max-tcp-connections <n>  最大并发 TCP 连接，0 = 不限制（默认 0）\n",
"  --check-config       只校验配置，然后退出\n",
"  --max-terminals <n>  同时存活的终端数，0 = 不限制（默认 0）\n",
"  --pty-idle-minutes <n>  断开后保留 shell 的分钟数（默认 30，0 关闭）\n",
"  -h, --help           显示本帮助\n",
"\n",
"配置文件示例（my-tty.json，字段全部可选）:\n",
"  {\n",
"    \"host\": \"127.0.0.1\",\n",
"    \"port\": 7387,\n",
"    \"shell\": \"/bin/bash\",\n",
"    \"password\": \"replace-with-a-long-random-password\",\n",
"    \"session_ttl_days\": 7,\n",
"    \"session_idle_hours\": 24,\n",
"    \"max_tcp_connections\": 0,\n",
"    \"max_terminals\": 0,\n",
"    \"pty_idle_minutes\": 30\n",
"  }\n",
"\n",
"环境变量: MYTTY_CONFIG / MYTTY_HOST / MYTTY_PORT / MYTTY_SHELL /\n",
"          MYTTY_PASSWORD / MYTTY_SESSION_TTL_DAYS / MYTTY_SESSION_IDLE_HOURS /\n",
"          MYTTY_MAX_TCP_CONNECTIONS / MYTTY_MAX_TERMINALS /\n",
"          MYTTY_PTY_IDLE_MINUTES\n",
"\n",
"TLS 不在本程序范围内：请只监听回环地址，把明文 HTTP/WS 交给外部反向代理。\n"
);

#[derive(Deserialize, Default)]
#[serde(default)]
struct FileConfig {
    host: Option<String>,
    port: Option<u32>,
    shell: Option<String>,
    password: Option<String>,
    session_ttl_days: Option<u32>,
    session_idle_hours: Option<u32>,
    max_tcp_connections: Option<u32>,
    max_terminals: Option<u32>,
    max_connections: Option<u32>,
    max_sessions: Option<u32>,
    pty_idle_minutes: Option<u32>,
}

fn parse_count(v: &str) -> Result<u32, ConfigError> {
    if v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ConfigError::InvalidNumber);
    }
    v.parse::<u32>().map_err(|_| ConfigError::InvalidNumber)
}

fn parse_port_text(v: &str) -> Result<u16, ConfigError> {
    if v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ConfigError::InvalidPort);
    }
    match v.parse::<u16>() {
        Ok(0) | Err(_) => Err(ConfigError::InvalidPort),
        Ok(p) => Ok(p),
    }
}

fn scan_option(args: &[String], name: &str) -> Option<String> {
    let mut i = 1;
    while i < args.len() {
        let a = &args[i];
        if a == name {
            if i + 1 < args.len() {
                return Some(args[i + 1].clone());
            }
        } else if let Some(v) = a.strip_prefix(&format!("{name}=")) {
            return Some(v.to_string());
        }
        i += 1;
    }
    None
}

fn load_config_file(
    path: &str,
    required: bool,
    cfg: &mut Config,
) -> Result<bool, ConfigError> {
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) if !required && e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(_) => return Err(ConfigError::ConfigReadFailed),
    };
    if bytes.len() > 64 * 1024 {
        return Err(ConfigError::ConfigInvalid);
    }
    let file: FileConfig = serde_json::from_slice(&bytes).map_err(|_| ConfigError::ConfigInvalid)?;
    if let Some(v) = file.host {
        cfg.host = v;
    }
    if let Some(v) = file.port {
        if v == 0 || v > 65535 {
            return Err(ConfigError::InvalidPort);
        }
        cfg.port = v as u16;
    }
    let had_shell = file.shell.is_some();
    if let Some(v) = file.shell {
        cfg.shell = v;
    }
    if let Some(v) = file.password {
        cfg.password = Some(v);
    }
    if let Some(v) = file.session_ttl_days {
        cfg.session_ttl_days = v;
    }
    if let Some(v) = file.session_idle_hours {
        cfg.session_idle_hours = v;
    }
    if let Some(v) = file.max_tcp_connections.or(file.max_connections) {
        cfg.max_tcp_connections = v;
    }
    if let Some(v) = file.max_terminals.or(file.max_sessions) {
        cfg.max_terminals = v;
    }
    if let Some(v) = file.pty_idle_minutes {
        cfg.pty_idle_minutes = v;
    }
    Ok(had_shell)
}

impl Config {
    pub fn parse() -> Result<Config, ConfigError> {
        let args: Vec<String> = env::args().collect();
        let mut cfg = Config::default();

        let explicit_path = scan_option(&args, "--config").or_else(|| env::var("MYTTY_CONFIG").ok());
        let mut shell_set = match explicit_path {
            Some(ref p) => load_config_file(p, true, &mut cfg)?,
            None => load_config_file(DEFAULT_CONFIG_PATH, false, &mut cfg)?,
        };

        if let Ok(v) = env::var("MYTTY_HOST") {
            cfg.host = v;
        }
        if let Ok(v) = env::var("MYTTY_PASSWORD") {
            cfg.password = Some(v);
        }
        if let Ok(v) = env::var("MYTTY_SESSION_TTL_DAYS") {
            cfg.session_ttl_days = parse_count(&v)?;
        }
        if let Ok(v) = env::var("MYTTY_SESSION_IDLE_HOURS") {
            cfg.session_idle_hours = parse_count(&v)?;
        }
        if let Ok(v) = env::var("MYTTY_MAX_TCP_CONNECTIONS").or_else(|_| env::var("MYTTY_MAX_CONNECTIONS")) {
            cfg.max_tcp_connections = parse_count(&v)?;
        }
        if let Ok(v) = env::var("MYTTY_PORT") {
            cfg.port = parse_port_text(&v)?;
        }
        if let Ok(v) = env::var("MYTTY_MAX_TERMINALS").or_else(|_| env::var("MYTTY_MAX_SESSIONS")) {
            cfg.max_terminals = parse_count(&v)?;
        }
        if let Ok(v) = env::var("MYTTY_PTY_IDLE_MINUTES") {
            cfg.pty_idle_minutes = parse_count(&v)?;
        }
        if let Ok(v) = env::var("MYTTY_SHELL") {
            cfg.shell = v;
            shell_set = true;
        }

        let mut i = 1usize;
        while i < args.len() {
            let arg = args[i].clone();
            let opt_val = |name: &str, idx: &mut usize| -> Option<Result<String, ConfigError>> {
                if arg == name {
                    if *idx + 1 >= args.len() {
                        return Some(Err(ConfigError::UnknownArgument));
                    }
                    *idx += 1;
                    return Some(Ok(args[*idx].clone()));
                }
                if let Some(prefix) = arg.strip_prefix(&format!("{name}=")) {
                    return Some(Ok(prefix.to_string()));
                }
                None
            };
            let is_help = arg == "-h" || arg == "--help";
            if is_help {
                return Err(ConfigError::Help);
            }
            if let Some(v) = opt_val("--config", &mut i) {
                v?;
            } else if let Some(v) = opt_val("--host", &mut i) {
                cfg.host = v?;
            } else if let Some(v) = opt_val("--port", &mut i) {
                cfg.port = parse_port_text(&v?)?;
            } else if let Some(v) = opt_val("--shell", &mut i) {
                cfg.shell = v?;
                shell_set = true;
            } else if let Some(v) = opt_val("--password", &mut i) {
                cfg.password = Some(v?);
            } else if let Some(v) = opt_val("--session-ttl-days", &mut i) {
                cfg.session_ttl_days = parse_count(&v?)?;
            } else if let Some(v) = opt_val("--session-idle-hours", &mut i) {
                cfg.session_idle_hours = parse_count(&v?)?;
            } else if let Some(v) = opt_val("--max-tcp-connections", &mut i) {
                cfg.max_tcp_connections = parse_count(&v?)?;
            } else if let Some(v) = opt_val("--max-connections", &mut i) {
                cfg.max_tcp_connections = parse_count(&v?)?;
            } else if let Some(v) = opt_val("--max-terminals", &mut i) {
                cfg.max_terminals = parse_count(&v?)?;
            } else if let Some(v) = opt_val("--max-sessions", &mut i) {
                cfg.max_terminals = parse_count(&v?)?;
            } else if let Some(v) = opt_val("--pty-idle-minutes", &mut i) {
                cfg.pty_idle_minutes = parse_count(&v?)?;
            } else if arg == "--check-config" {
                // main 会处理
            } else {
                return Err(ConfigError::UnknownArgument);
            }
            i += 1;
        }

        if !shell_set {
            if let Ok(v) = env::var("SHELL") {
                if !v.is_empty() {
                    cfg.shell = v;
                }
            }
        }
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.host.parse::<Ipv4Addr>().is_err() {
            return Err(ConfigError::InvalidHost);
        }
        if self.port == 0 {
            return Err(ConfigError::InvalidPort);
        }
        if let Some(p) = &self.password {
            if p.is_empty() {
                return Err(ConfigError::EmptyPassword);
            }
            if p.len() < 8 || p == "change-me" || p == "password" {
                return Err(ConfigError::WeakPassword);
            }
        }
        if !Path::new(&self.shell).is_absolute() {
            return Err(ConfigError::InvalidShell);
        }
        match fs::metadata(&self.shell) {
            Ok(m) if m.is_file() => {
                #[cfg(unix)]
                if (m.permissions().mode() & 0o111) == 0 {
                    return Err(ConfigError::ShellNotFound);
                }
            }
            _ => return Err(ConfigError::ShellNotFound),
        }
        if self.session_ttl_days == 0 || self.session_ttl_days > 365 || self.session_idle_hours > 8760 {
            return Err(ConfigError::InvalidSessionTtl);
        }
        if self.pty_idle_minutes > 10080 {
            return Err(ConfigError::InvalidPtyIdle);
        }
        Ok(())
    }
}

