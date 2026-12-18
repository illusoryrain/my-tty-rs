//! 内置 SSH 客户端：配置解析、主机密钥核对、认证、PTY 通道与 SFTP。
use super::config::{self, ConfigError, Resolved, Strict};
use super::known_hosts::{self, HostKeyStatus};
use russh::client::{AuthResult, Handle, Handler, KeyboardInteractiveAuthResponse};
use russh::keys::agent::client::AgentClient;
use russh::keys::agent::AgentIdentity;
use russh::keys::{Certificate, HashAlg, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate};
use russh::{ChannelMsg, ChannelReadHalf, ChannelWriteHalf, Disconnect};
use russh_sftp::client::{RawSftpSession, SftpSession};
use serde_json::{json, Value};
use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, oneshot, Mutex as AsyncMutex};

#[derive(Debug)]
pub enum SshError {
    HostKeyRejected,
    HostKeyChanged,
    UnknownHostKey,
    RevokedHostKey,
    AuthFailed { user: String, host: String, methods: Vec<String> },
    AuthPromptRequired,
    AuthInteractiveRequired,
    ConfigUnsupported,
    ConfigUnsupportedMatch,
    ConfigUnreadable,
    ConnectFailed,
    KexFailed,
    ChannelFailed,
    InvalidProxyJump,
    Russh(russh::Error),
}

impl std::fmt::Display for SshError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SshError::HostKeyRejected => write!(f, "host key rejected"),
            SshError::HostKeyChanged => write!(f, "host key changed"),
            SshError::UnknownHostKey => write!(f, "unknown host key"),
            SshError::RevokedHostKey => write!(f, "revoked host key"),
            SshError::AuthFailed { .. } => write!(f, "authentication failed"),
            SshError::AuthPromptRequired => write!(f, "key passphrase required"),
            SshError::AuthInteractiveRequired => write!(f, "keyboard-interactive authentication required"),
            SshError::ConfigUnsupported => write!(f, "unsupported ssh_config keyword"),
            SshError::ConfigUnsupportedMatch => write!(f, "unsupported ssh_config Match"),
            SshError::ConfigUnreadable => write!(f, "ssh_config unreadable"),
            SshError::ConnectFailed => write!(f, "connect failed"),
            SshError::KexFailed => write!(f, "key exchange failed"),
            SshError::ChannelFailed => write!(f, "channel failed"),
            SshError::InvalidProxyJump => write!(f, "invalid ProxyJump"),
            SshError::Russh(e) => write!(f, "ssh error: {e}"),
        }
    }
}

impl std::error::Error for SshError {}

impl From<russh::Error> for SshError {
    fn from(e: russh::Error) -> Self {
        SshError::Russh(e)
    }
}

pub struct PromptRequest {
    pub payload: String,
    pub resp: oneshot::Sender<Option<Value>>,
}

#[derive(Clone)]
pub struct PromptClient {
    tx: Option<mpsc::UnboundedSender<PromptRequest>>,
}

impl PromptClient {
    pub fn none() -> Self {
        Self { tx: None }
    }
    pub fn new(tx: mpsc::UnboundedSender<PromptRequest>) -> Self {
        Self { tx: Some(tx) }
    }
    pub fn interactive(&self) -> bool {
        self.tx.is_some()
    }
    pub async fn ask(&self, payload: Value) -> Option<Value> {
        let tx = self.tx.as_ref()?;
        let (resp_tx, resp_rx) = oneshot::channel();
        tx.send(PromptRequest { payload: payload.to_string(), resp: resp_tx }).ok()?;
        resp_rx.await.ok().flatten()
    }
}

#[derive(Clone)]
struct HandlerCfg {
    host_lookup: String,
    cert_host: String,
    host_display: String,
    port: u16,
    known_hosts_paths: Vec<std::path::PathBuf>,
    learn_path: Option<std::path::PathBuf>,
    strict: Strict,
    prompt: PromptClient,
}

struct ClientHandler {
    cfg: HandlerCfg,
}

async fn prompt_host_key(cfg: &HandlerCfg, pk: &PublicKey, changed: bool) -> Result<bool, SshError> {
    if !cfg.prompt.interactive() {
        return Err(if changed { SshError::HostKeyChanged } else { SshError::UnknownHostKey });
    }
    let fp = known_hosts::fingerprint(pk);
    let answer = cfg
        .prompt
        .ask(json!({"t":"hostkey","host":cfg.host_display,"fingerprint":fp,"changed":changed}))
        .await;
    let accept = answer.and_then(|v| v.get("accept").and_then(|b| b.as_bool())).unwrap_or(false);
    if !accept {
        return Err(if changed { SshError::HostKeyChanged } else { SshError::HostKeyRejected });
    }
    Ok(true)
}

async fn check_plain_key(cfg: &HandlerCfg, pk: &PublicKey) -> Result<bool, SshError> {
    let status = known_hosts::check_host_key(&cfg.host_lookup, cfg.port, pk, &cfg.known_hosts_paths);
    match status {
        HostKeyStatus::Revoked => Err(SshError::RevokedHostKey),
        HostKeyStatus::Known => Ok(true),
        HostKeyStatus::Unknown => match cfg.strict {
            Strict::No => Ok(true),
            Strict::Yes => Err(SshError::HostKeyRejected),
            Strict::AcceptNew => {
                prompt_host_key(cfg, pk, false).await?;
                if let Some(path) = &cfg.learn_path {
                    if let Err(e) = known_hosts::learn_host_key(&cfg.host_lookup, cfg.port, pk, path) {
                        eprintln!("known_hosts 写入失败: {e}");
                    }
                }
                Ok(true)
            }
        },
        HostKeyStatus::Changed => match cfg.strict {
            Strict::No => Ok(true),
            Strict::Yes => Err(SshError::HostKeyChanged),
            Strict::AcceptNew => {
                prompt_host_key(cfg, pk, true).await?;
                if let Some(path) = &cfg.learn_path {
                    if let Err(e) = known_hosts::learn_host_key(&cfg.host_lookup, cfg.port, pk, path) {
                        eprintln!("known_hosts 写入失败: {e}");
                    }
                }
                Ok(true)
            }
        },
    }
}

async fn check_host_certificate(cfg: &HandlerCfg, cert: &Certificate) -> Result<bool, SshError> {
    if !cert.cert_type().is_host() || cert.verify_signature().is_err() {
        return Err(SshError::HostKeyRejected);
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    if now < cert.valid_after() || now >= cert.valid_before() {
        return Err(SshError::HostKeyRejected);
    }
    let principals = cert.valid_principals();
    if !principals.is_empty() {
        let host_l = cfg.cert_host.to_ascii_lowercase();
        let ok = principals.iter().any(|p| {
            let pl = p.to_ascii_lowercase();
            crate::ssh::config::glob_match(&pl, &host_l)
        });
        if !ok {
            return Err(SshError::HostKeyRejected);
        }
    }
    let pk = PublicKey::new(cert.public_key().clone(), "");
    let ca_pk = PublicKey::new(cert.signature_key().clone(), "");
    let host_status = known_hosts::check_host_key(&cfg.host_lookup, cfg.port, &pk, &cfg.known_hosts_paths);
    let ca_status = known_hosts::check_host_key(&cfg.host_lookup, cfg.port, &ca_pk, &cfg.known_hosts_paths);
    if host_status == HostKeyStatus::Revoked || ca_status == HostKeyStatus::Revoked {
        return Err(SshError::RevokedHostKey);
    }
    if host_status == HostKeyStatus::Known {
        return Ok(true);
    }
    if known_hosts::check_authority(&cfg.host_lookup, cfg.port, &ca_pk, &cfg.known_hosts_paths) {
        return Ok(true);
    }
    match cfg.strict {
        Strict::No => Ok(true),
        Strict::Yes => Err(SshError::HostKeyRejected),
        Strict::AcceptNew => {
            prompt_host_key(cfg, &pk, host_status == HostKeyStatus::Changed).await?;
            if let Some(path) = &cfg.learn_path {
                if let Err(e) = known_hosts::learn_authority(&cfg.host_lookup, cfg.port, &ca_pk, path) {
                    eprintln!("known_hosts 写入失败: {e}");
                }
            }
            Ok(true)
        }
    }
}

impl Handler for ClientHandler {
    type Error = SshError;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let cfg = self.cfg.clone();
        if let Some(cert) = server_public_key.certificate() {
            return check_host_certificate(&cfg, cert).await;
        }
        let pk = server_public_key.public_key();
        check_plain_key(&cfg, &pk).await
    }
}

fn map_config_error(e: ConfigError) -> SshError {
    match e {
        ConfigError::UnsupportedKeyword => SshError::ConfigUnsupported,
        ConfigError::UnsupportedMatch => SshError::ConfigUnsupportedMatch,
        ConfigError::Unreadable => SshError::ConfigUnreadable,
    }
}

fn classify_connect_error(e: SshError) -> SshError {
    match e {
        SshError::Russh(re) => match re {
            russh::Error::NoCommonAlgo { .. }
            | russh::Error::Kex
            | russh::Error::KexInit
            | russh::Error::Version
            | russh::Error::PacketAuth
            | russh::Error::WrongServerSig
            | russh::Error::UnknownKey
            | russh::Error::DecryptionError => SshError::KexFailed,
            russh::Error::ChannelOpenFailure(_) => SshError::ChannelFailed,
            _ => SshError::ConnectFailed,
        },
        other => other,
    }
}

fn build_russh_config(rc: &Resolved) -> Arc<russh::client::Config> {
    let mut cfg = russh::client::Config::default();
    cfg.nodelay = true;
    if rc.server_alive_interval > 0 {
        cfg.keepalive_interval = Some(Duration::from_secs(rc.server_alive_interval as u64));
        cfg.keepalive_max = if rc.server_alive_count_max == 0 { 3 } else { rc.server_alive_count_max as usize };
    }
    let mut preferred = russh::Preferred::default();
    preferred.compression = Cow::Borrowed(&[russh::compression::NONE]);
    preferred.host_key_certificates = Cow::Owned(vec![
        russh::keys::Algorithm::Ed25519,
        russh::keys::Algorithm::Ecdsa { curve: russh::keys::EcdsaCurve::NistP256 },
        russh::keys::Algorithm::Rsa { hash: Some(russh::keys::HashAlg::Sha256) },
    ]);
    cfg.preferred = preferred;
    Arc::new(cfg)
}

fn handler_for(rc: &Resolved, prompt: &PromptClient) -> ClientHandler {
    let (paths, learn) = known_hosts::resolved_host_key_paths(rc);
    let lookup = rc.host_key_alias.clone().unwrap_or_else(|| rc.host_name.clone());
    ClientHandler {
        cfg: HandlerCfg {
            host_lookup: lookup.clone(),
            cert_host: rc.host_name.clone(),
            host_display: lookup,
            port: rc.port,
            known_hosts_paths: paths,
            learn_path: learn,
            strict: rc.strict,
            prompt: prompt.clone(),
        },
    }
}

struct AuthedConn {
    handle: Arc<AsyncMutex<Handle<ClientHandler>>>,
    ancestors: Vec<Arc<AsyncMutex<Handle<ClientHandler>>>>,
}

struct JumpTarget {
    alias: String,
    user: Option<String>,
    port: Option<u16>,
}

fn parse_jump(value: &str) -> Result<JumpTarget, SshError> {
    let mut rest = value.split(',').next().unwrap_or("").trim();
    if rest.is_empty() {
        return Err(SshError::InvalidProxyJump);
    }
    let (user, hostpart) = match rest.find('@') {
        Some(i) if i > 0 => (Some(rest[..i].to_string()), &rest[i + 1..]),
        Some(0) => return Err(SshError::InvalidProxyJump),
        _ => (None, rest),
    };
    rest = hostpart;
    let mut alias = rest;
    let mut port = None;
    if !rest.contains(']') {
        if let Some(i) = rest.rfind(':') {
            if let Ok(p) = rest[i + 1..].parse::<u16>() {
                port = Some(p);
                alias = &rest[..i];
            }
        }
    }
    if alias.is_empty() {
        return Err(SshError::InvalidProxyJump);
    }
    Ok(JumpTarget { alias: alias.to_string(), user, port })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AuthMethod {
    Password,
    PublicKey,
    Keyboard,
}

impl AuthMethod {
    fn from_wire(name: &str) -> Option<Self> {
        match name {
            "password" => Some(AuthMethod::Password),
            "publickey" => Some(AuthMethod::PublicKey),
            "keyboard-interactive" => Some(AuthMethod::Keyboard),
            _ => None,
        }
    }
}

enum MethodResult {
    Success,
    Failure { remaining: Vec<String>, partial: bool },
    NotTried,
}

fn auth_result_to_method(res: AuthResult) -> MethodResult {
    match res {
        AuthResult::Success => MethodResult::Success,
        AuthResult::Failure { remaining_methods, partial_success } => MethodResult::Failure {
            remaining: remaining_methods.iter().map(|k| <&str>::from(k).to_string()).collect(),
            partial: partial_success,
        },
    }
}

fn is_secret_prompt(prompt: &str, echo: bool) -> bool {
    if !echo {
        return true;
    }
    let l = prompt.to_ascii_lowercase();
    l.contains("password") || prompt.contains("密码")
}

async fn try_keyboard(
    handle: &mut Handle<ClientHandler>,
    user: &str,
    password_hint: Option<&str>,
    prompt: &PromptClient,
) -> Result<MethodResult, SshError> {
    let mut resp = handle
        .authenticate_keyboard_interactive_start(user, None::<String>)
        .await?;
    let mut rounds = 0;
    loop {
        rounds += 1;
        if rounds > 32 {
            return Ok(MethodResult::Failure { remaining: Vec::new(), partial: false });
        }
        match resp {
            KeyboardInteractiveAuthResponse::Success => return Ok(MethodResult::Success),
            KeyboardInteractiveAuthResponse::Failure { remaining_methods, partial_success } => {
                return Ok(MethodResult::Failure {
                    remaining: remaining_methods.iter().map(|k| <&str>::from(k).to_string()).collect(),
                    partial: partial_success,
                });
            }
            KeyboardInteractiveAuthResponse::InfoRequest { name, instructions, prompts } => {
                let mut answers = Vec::with_capacity(prompts.len());
                for (i, p) in prompts.iter().enumerate() {
                    let answer = if i == 0
                        && password_hint.is_some()
                        && is_secret_prompt(&p.prompt, p.echo)
                    {
                        password_hint.unwrap().to_string()
                    } else if prompt.interactive() {
                        let Some(v) = prompt
                            .ask(json!({
                                "t": "authprompt",
                                "kind": "keyboard",
                                "index": i,
                                "name": name,
                                "instruction": instructions,
                                "prompt": p.prompt,
                                "echo": p.echo,
                            }))
                            .await
                        else {
                            return Ok(MethodResult::NotTried);
                        };
                        v.get("password").and_then(|x| x.as_str()).unwrap_or("").to_string()
                    } else {
                        return Err(SshError::AuthInteractiveRequired);
                    };
                    answers.push(answer);
                }
                resp = handle.authenticate_keyboard_interactive_respond(answers).await?;
            }
        }
    }
}

async fn rsa_hash(handle: &mut Handle<ClientHandler>, key: &russh::keys::PrivateKey) -> Result<Option<HashAlg>, SshError> {
    if key.algorithm().is_rsa() {
        Ok(handle.best_supported_rsa_hash().await?.flatten())
    } else {
        Ok(None)
    }
}

async fn try_publickey(
    handle: &mut Handle<ClientHandler>,
    rc: &Resolved,
    user: &str,
    prompt: &PromptClient,
) -> Result<MethodResult, SshError> {
    let home = crate::pty::resolve_home();
    let mut candidates: Vec<std::path::PathBuf> = rc
        .identity_files
        .iter()
        .map(|p| config::expand_config_path(p))
        .collect();
    if !rc.identities_only {
        for name in ["id_ed25519", "id_ecdsa", "id_rsa"] {
            let p = std::path::PathBuf::from(&home).join(".ssh").join(name);
            if p.exists() && !candidates.contains(&p) {
                candidates.push(p);
            }
        }
    }
    let mut last_failure: Option<MethodResult> = None;
    for path in candidates {
        if !path.exists() {
            continue;
        }
        let path_str = path.to_string_lossy().to_string();
        let key = match russh::keys::load_secret_key(&path, None) {
            Ok(k) => k,
            Err(russh::keys::Error::KeyIsEncrypted) => {
                if !prompt.interactive() {
                    return Err(SshError::AuthPromptRequired);
                }
                let Some(v) = prompt
                    .ask(json!({"t":"authprompt","kind":"passphrase","path":path_str}))
                    .await
                else {
                    continue;
                };
                let pass = v.get("password").and_then(|x| x.as_str()).unwrap_or("");
                if pass.is_empty() {
                    continue;
                }
                match russh::keys::load_secret_key(&path, Some(pass)) {
                    Ok(k) => k,
                    Err(_) => continue,
                }
            }
            Err(_) => continue,
        };
        let hash = rsa_hash(handle, &key).await?;
        let arc_key = Arc::new(key);
        let mut cert_to_try = None;
        for cert_path in &rc.certificate_files {
            let cp = config::expand_config_path(cert_path);
            if let Ok(cert) = russh::keys::load_openssh_certificate(&cp) {
                if cert.public_key() == arc_key.public_key().key_data() {
                    cert_to_try = Some(cert);
                    break;
                }
            }
        }
        let res = if let Some(cert) = cert_to_try {
            handle
                .authenticate_openssh_cert(user, PrivateKeyWithHashAlg::new(arc_key.clone(), hash), cert)
                .await?
        } else {
            handle
                .authenticate_publickey(user, PrivateKeyWithHashAlg::new(arc_key.clone(), hash))
                .await?
        };
        match auth_result_to_method(res) {
            MethodResult::Success => return Ok(MethodResult::Success),
            m @ MethodResult::Failure { partial: true, .. } => return Ok(m),
            m => last_failure = Some(m),
        }
    }

    // ssh-agent
    #[cfg(unix)]
    if std::env::var_os("SSH_AUTH_SOCK").is_some() {
        if let Ok(mut agent) = AgentClient::<tokio::net::UnixStream>::connect_env().await {
            if let Ok(identities) = agent.request_identities().await {
                let outcome = agent_auth_loop(handle, user, &mut agent, identities).await?;
                if let Some(m) = outcome {
                    match m {
                        MethodResult::Success => return Ok(MethodResult::Success),
                        m @ MethodResult::Failure { partial: true, .. } => return Ok(m),
                        m => last_failure = Some(m),
                    }
                }
            }
        }
    }
    #[cfg(windows)]
    {
        if let Ok(mut agent) = AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent").await {
            if let Ok(identities) = agent.request_identities().await {
                let outcome = agent_auth_loop(handle, user, &mut agent, identities).await?;
                if let Some(m) = outcome {
                    match m {
                        MethodResult::Success => return Ok(MethodResult::Success),
                        m @ MethodResult::Failure { partial: true, .. } => return Ok(m),
                        m => last_failure = Some(m),
                    }
                }
            }
        }
    }
    Ok(last_failure.unwrap_or(MethodResult::NotTried))
}

async fn agent_auth_loop<S>(
    handle: &mut Handle<ClientHandler>,
    user: &str,
    agent: &mut AgentClient<S>,
    identities: Vec<AgentIdentity>,
) -> Result<Option<MethodResult>, SshError>
where
    S: russh::keys::agent::client::AgentStream + Send + Unpin,
{
    let mut last: Option<MethodResult> = None;
    for id in identities {
        match id {
            AgentIdentity::PublicKey { key, .. } => {
                let hash = if key.algorithm().is_rsa() {
                    handle.best_supported_rsa_hash().await?.flatten()
                } else {
                    None
                };
                if let Ok(r) = handle.authenticate_publickey_with(user, key.clone(), hash, agent).await {
                    match auth_result_to_method(r) {
                        MethodResult::Success => return Ok(Some(MethodResult::Success)),
                        m @ MethodResult::Failure { partial: true, .. } => return Ok(Some(m)),
                        m => last = Some(m),
                    }
                }
            }
            AgentIdentity::Certificate { certificate, .. } => {
                if let Ok(r) = handle
                    .authenticate_certificate_with(user, certificate.clone(), None, agent)
                    .await
                {
                    match auth_result_to_method(r) {
                        MethodResult::Success => return Ok(Some(MethodResult::Success)),
                        m @ MethodResult::Failure { partial: true, .. } => return Ok(Some(m)),
                        m => last = Some(m),
                    }
                }
            }
        }
    }
    Ok(last)
}

async fn try_method(
    method: AuthMethod,
    handle: &mut Handle<ClientHandler>,
    rc: &Resolved,
    user: &str,
    host: &str,
    password_hint: Option<&str>,
    prompt: &PromptClient,
) -> Result<MethodResult, SshError> {
    match method {
        AuthMethod::Password => {
            let pw = if let Some(p) = password_hint {
                p.to_string()
            } else if prompt.interactive() {
                let Some(v) = prompt.ask(json!({"t":"authprompt","host":host,"user":user})).await else {
                    return Ok(MethodResult::NotTried);
                };
                v.get("password").and_then(|x| x.as_str()).unwrap_or("").to_string()
            } else {
                return Ok(MethodResult::NotTried);
            };
            let res = handle.authenticate_password(user, pw).await?;
            Ok(auth_result_to_method(res))
        }
        AuthMethod::Keyboard => try_keyboard(handle, user, password_hint, prompt).await,
        AuthMethod::PublicKey => try_publickey(handle, rc, user, prompt).await,
    }
}

async fn authenticate(
    handle: &mut Handle<ClientHandler>,
    rc: &Resolved,
    user: &str,
    host: &str,
    password_hint: Option<&str>,
    prompt: &PromptClient,
) -> Result<(), SshError> {
    let mut methods = if password_hint.is_some() {
        vec![AuthMethod::Password, AuthMethod::Keyboard, AuthMethod::PublicKey]
    } else if prompt.interactive() {
        vec![AuthMethod::PublicKey, AuthMethod::Keyboard, AuthMethod::Password]
    } else {
        vec![AuthMethod::Password, AuthMethod::Keyboard, AuthMethod::PublicKey]
    };
    let mut last_methods: Vec<String> = Vec::new();
    let mut rounds = 0;
    while !methods.is_empty() && rounds < 16 {
        rounds += 1;
        let m = methods.remove(0);
        match try_method(m, handle, rc, user, host, password_hint, prompt).await? {
            MethodResult::Success => return Ok(()),
            MethodResult::NotTried => {}
            MethodResult::Failure { remaining, partial } => {
                if !remaining.is_empty() {
                    last_methods = remaining.clone();
                }
                if partial {
                    let mut next: Vec<AuthMethod> = Vec::new();
                    for name in &remaining {
                        if let Some(mm) = AuthMethod::from_wire(name) {
                            if !next.contains(&mm) {
                                next.push(mm);
                            }
                        }
                    }
                    methods = next;
                }
            }
        }
    }
    Err(SshError::AuthFailed {
        user: user.to_string(),
        host: host.to_string(),
        methods: last_methods,
    })
}

async fn connect_authed(
    alias: &str,
    depth: u8,
    user_override: Option<&str>,
    port_override: Option<u16>,
    password_hint: Option<&str>,
    prompt: &PromptClient,
) -> Result<AuthedConn, SshError> {
    if depth > 4 {
        return Err(SshError::ConnectFailed);
    }
    let rc = config::resolve(alias).map_err(map_config_error)?;
    let user = user_override.unwrap_or(&rc.user).to_string();
    let port = port_override.unwrap_or(rc.port);
    let handler = handler_for(&rc, prompt);
    let rconfig = build_russh_config(&rc);
    let timeout_secs = if rc.connect_timeout > 0 { rc.connect_timeout as u64 } else { 15 };
    let timeout = Duration::from_secs(timeout_secs);

    let mut ancestors: Vec<Arc<AsyncMutex<Handle<ClientHandler>>>> = Vec::new();
    let mut handle: Handle<ClientHandler>;
    if let Some(pj) = &rc.proxy_jump {
        let target = parse_jump(pj)?;
        let mut jump = Box::pin(connect_authed(
            &target.alias,
            depth + 1,
            target.user.as_deref(),
            target.port,
            password_hint,
            prompt,
        ))
        .await?;
        let channel = {
            let h = jump.handle.lock().await;
            h.channel_open_direct_tcpip(rc.host_name.clone(), port as u32, "127.0.0.1", 0)
                .await
                .map_err(|_| SshError::ChannelFailed)?
        };
        let stream = channel.into_stream();
        handle = tokio::time::timeout(timeout, russh::client::connect_stream(rconfig, stream, handler))
            .await
            .map_err(|_| SshError::ConnectFailed)?
            .map_err(classify_connect_error)?;
        ancestors.push(jump.handle);
        ancestors.extend(jump.ancestors.drain(..));
    } else {
        handle = tokio::time::timeout(
            timeout,
            russh::client::connect(rconfig, (rc.host_name.as_str(), port), handler),
        )
        .await
        .map_err(|_| SshError::ConnectFailed)?
        .map_err(classify_connect_error)?;
    }

    authenticate(&mut handle, &rc, &user, &rc.host_name, password_hint, prompt).await?;
    Ok(AuthedConn {
        handle: Arc::new(AsyncMutex::new(handle)),
        ancestors,
    })
}

pub enum ProbeResult {
    Ok,
    UnknownHostKey,
    ChangedHostKey,
    RevokedHostKey,
    AuthPromptRequired,
    AuthInteractiveRequired,
    AuthOkExecFailed,
    ProxyJumpUntested,
    AuthFailed { user: String, host: String, methods: String },
    Failed(String),
}

pub async fn probe(alias: &str, password: Option<&str>) -> ProbeResult {
    let rc = match config::resolve(alias) {
        Ok(rc) => rc,
        Err(ConfigError::UnsupportedKeyword) | Err(ConfigError::UnsupportedMatch) => {
            return ProbeResult::Failed("ssh_config 包含不支持的选项".to_string())
        }
        Err(ConfigError::Unreadable) => return ProbeResult::Failed("无法读取 ~/.ssh/config".to_string()),
    };
    if rc.proxy_jump.is_some() {
        return ProbeResult::ProxyJumpUntested;
    }
    let prompt = PromptClient::none();
    let authed = match connect_authed(alias, 0, None, None, password, &prompt).await {
        Ok(a) => a,
        Err(SshError::UnknownHostKey) => return ProbeResult::UnknownHostKey,
        Err(SshError::HostKeyChanged) => return ProbeResult::ChangedHostKey,
        Err(SshError::RevokedHostKey) => return ProbeResult::RevokedHostKey,
        Err(SshError::HostKeyRejected) => return ProbeResult::UnknownHostKey,
        Err(SshError::AuthPromptRequired) => return ProbeResult::AuthPromptRequired,
        Err(SshError::AuthInteractiveRequired) => return ProbeResult::AuthInteractiveRequired,
        Err(SshError::AuthFailed { user, host, methods }) => {
            return ProbeResult::AuthFailed { user, host, methods: methods.join(",") }
        }
        Err(SshError::ConfigUnsupported) | Err(SshError::ConfigUnsupportedMatch) => {
            return ProbeResult::Failed("ssh_config 包含不支持的选项".to_string())
        }
        Err(SshError::ConfigUnreadable) => return ProbeResult::Failed("无法读取 ~/.ssh/config".to_string()),
        Err(_) => return ProbeResult::Failed("连接失败".to_string()),
    };

    let handle = authed.handle.lock().await;
    let mut channel = match handle.channel_open_session().await {
        Ok(c) => c,
        Err(_) => return ProbeResult::AuthOkExecFailed,
    };
    if channel.exec(true, b"true".to_vec()).await.is_err() {
        return ProbeResult::AuthOkExecFailed;
    }
    let wait = async {
        loop {
            match channel.wait().await {
                Some(ChannelMsg::Success) => return true,
                Some(ChannelMsg::Failure) | Some(ChannelMsg::Close) | Some(ChannelMsg::Eof) | None => return false,
                _ => {}
            }
        }
    };
    match tokio::time::timeout(Duration::from_secs(10), wait).await {
        Ok(true) => {
            let _ = channel.close().await;
            ProbeResult::Ok
        }
        _ => ProbeResult::AuthOkExecFailed,
    }
}

pub struct RemoteConn {
    handle: Arc<AsyncMutex<Handle<ClientHandler>>>,
    pub sftp: AsyncMutex<SftpSession>,
    pub raw_sftp: AsyncMutex<Option<RawSftpSession>>,
    term_write: AsyncMutex<Option<ChannelWriteHalf<russh::client::Msg>>>,
    term_read: AsyncMutex<Option<ChannelReadHalf>>,
    initial_output: StdMutex<Vec<u8>>,
    pid_file: String,
    remote_pid: StdMutex<Option<u32>>,
    cwd_cache: StdMutex<Option<String>>,
    closed: AtomicBool,
    _ancestors: Vec<Arc<AsyncMutex<Handle<ClientHandler>>>>,
}

impl RemoteConn {
    pub async fn take_terminal_read(&self) -> Option<ChannelReadHalf> {
        self.term_read.lock().await.take()
    }

    pub fn take_initial_output(&self) -> Vec<u8> {
        std::mem::take(&mut *self.initial_output.lock().unwrap())
    }

    pub async fn write_input(&self, data: Vec<u8>) -> Result<(), ()> {
        if self.closed.load(Ordering::Acquire) {
            return Err(());
        }
        let guard = self.term_write.lock().await;
        match guard.as_ref() {
            Some(w) => w.data_bytes(bytes::Bytes::from(data)).await.map_err(|_| ()),
            None => Err(()),
        }
    }

    pub async fn resize(&self, cols: u16, rows: u16) {
        let guard = self.term_write.lock().await;
        if let Some(w) = guard.as_ref() {
            let _ = w.window_change(cols as u32, rows as u32, 0, 0).await;
        }
    }

    pub async fn refresh_cwd(&self) -> Option<String> {
        let sftp = self.sftp.lock().await;
        let pid = {
            let cached = *self.remote_pid.lock().unwrap();
            if let Some(p) = cached {
                p
            } else {
                let data = sftp.read(self.pid_file.as_str()).await.ok()?;
                if data.len() > 64 {
                    return None;
                }
                let text = String::from_utf8_lossy(&data);
                let p = text.trim().parse::<u32>().ok()?;
                *self.remote_pid.lock().unwrap() = Some(p);
                p
            }
        };
        let real = sftp.canonicalize(format!("/proc/{pid}/cwd")).await.ok()?;
        let s = real;
        if !s.starts_with('/') {
            return None;
        }
        *self.cwd_cache.lock().unwrap() = Some(s.clone());
        Some(s)
    }

    pub async fn close(&self) {
        self.closed.store(true, Ordering::Release);
        let w = self.term_write.lock().await.take();
        if let Some(w) = w {
            let _ = tokio::time::timeout(Duration::from_millis(500), w.eof()).await;
            let _ = tokio::time::timeout(Duration::from_millis(500), w.close()).await;
        }
        let h = self.handle.lock().await;
        let _ = tokio::time::timeout(
            Duration::from_millis(500),
            h.disconnect(Disconnect::ByApplication, "session closed", "en"),
        )
        .await;
    }
}

pub async fn establish_remote(
    alias: &str,
    password_hint: Option<&str>,
    prompt: &PromptClient,
) -> Result<Arc<RemoteConn>, SshError> {
    let authed = connect_authed(alias, 0, None, None, password_hint, prompt).await?;
    let sftp_channel = {
        let h = authed.handle.lock().await;
        h.channel_open_session().await.map_err(|_| SshError::ChannelFailed)?
    };
    sftp_channel
        .request_subsystem(true, "sftp")
        .await
        .map_err(|_| SshError::ChannelFailed)?;
    let sftp = SftpSession::new(sftp_channel.into_stream())
        .await
        .map_err(|_| SshError::ChannelFailed)?;
    let raw_sftp: Option<RawSftpSession> = async {
        let raw_channel = {
            let h = authed.handle.lock().await;
            h.channel_open_session().await.ok()?
        };
        raw_channel.request_subsystem(true, "sftp").await.ok()?;
        let raw = RawSftpSession::new(raw_channel.into_stream());
        raw.init().await.ok()?;
        Some(raw)
    }
    .await;
    let home = sftp
        .canonicalize(".")
        .await
        .map_err(|_| SshError::ChannelFailed)?;
    let rand_hex = crate::util::hex_lower(&crate::util::random_bytes::<16>());
    let dir = format!("{}/.cache/my-tty", home.trim_end_matches('/'));
    let pid_path = format!("{dir}/{rand_hex}.pid");
    let cmd = format!(
        "umask 077; d={}; mkdir -p \"$d\" && chmod 700 \"$d\"; printf %s $$ > {}; exec \"${{SHELL:-/bin/sh}}\" -l",
        super::super::fs::path::shell_quote(&dir),
        super::super::fs::path::shell_quote(&pid_path)
    );

    let mut channel = {
        let h = authed.handle.lock().await;
        h.channel_open_session().await.map_err(|_| SshError::ChannelFailed)?
    };
    channel
        .request_pty(false, "xterm-256color", 80, 24, 0, 0, &[])
        .await
        .map_err(|_| SshError::ChannelFailed)?;
    channel
        .exec(true, cmd.into_bytes())
        .await
        .map_err(|_| SshError::ChannelFailed)?;
    let mut buffered: Vec<u8> = Vec::new();
    loop {
        match channel.wait().await {
            Some(ChannelMsg::Success) => break,
            Some(ChannelMsg::Failure) | Some(ChannelMsg::Close) | Some(ChannelMsg::Eof) | None => {
                return Err(SshError::ChannelFailed)
            }
            Some(ChannelMsg::Data { data }) => buffered.extend_from_slice(&data),
            Some(ChannelMsg::ExtendedData { data, .. }) => buffered.extend_from_slice(&data),
            _ => {}
        }
    }
    let (read_half, write_half) = channel.split();

    Ok(Arc::new(RemoteConn {
        handle: authed.handle,
        sftp: AsyncMutex::new(sftp),
        raw_sftp: AsyncMutex::new(raw_sftp),
        term_write: AsyncMutex::new(Some(write_half)),
        term_read: AsyncMutex::new(Some(read_half)),
        initial_output: StdMutex::new(buffered),
        pid_file: pid_path,
        remote_pid: StdMutex::new(None),
        cwd_cache: StdMutex::new(None),
        closed: AtomicBool::new(false),
        _ancestors: authed.ancestors,
    }))
}
