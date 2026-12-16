//! WebSocket 终端连接：首次密码/主机密钥弹窗、会话 attach、控制消息与心跳。
use crate::http::{self, AppState};
use crate::ssh::client::{self, PromptClient, PromptRequest, RemoteConn, SshError};
use crate::terminal::{AttachError, OutMsg};
use crate::util::{parse_hex_16, query_param, query_param_raw};
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

enum InMsg {
    Text(String),
    Binary(Vec<u8>),
    Closed,
}

fn error_frame(reason: &str) -> String {
    json!({"t": "error", "reason": reason}).to_string()
}

fn attach_reason(e: AttachError) -> &'static str {
    match e {
        AttachError::Unauthorized => "unauthorized",
        AttachError::RemoteSessionExpired => "remote_session_expired",
        AttachError::TooManySessions => "too_many_sessions",
        AttachError::PtyFailed => "pty_failed",
    }
}

fn ssh_reason(e: &SshError) -> &'static str {
    match e {
        SshError::HostKeyRejected | SshError::HostKeyChanged => "hostkey_rejected",
        SshError::RevokedHostKey => "hostkey_rejected",
        SshError::AuthFailed { .. }
        | SshError::AuthPromptRequired
        | SshError::AuthInteractiveRequired => "auth_failed",
        SshError::ConnectFailed | SshError::InvalidProxyJump => "connect_failed",
        SshError::KexFailed => "ssh_kex_failed",
        SshError::ChannelFailed => "ssh_channel_failed",
        SshError::ConfigUnsupported | SshError::ConfigUnsupportedMatch | SshError::ConfigUnreadable => {
            "ssh_config_unsupported"
        }
        _ => "ssh_failed",
    }
}

pub async fn handler(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    uri: Uri,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let trust = http::peer_is_loopback(peer.ip());
    if !http::origin_allowed(&headers, trust) {
        return http::plain_response(StatusCode::FORBIDDEN, "origin not allowed\n", true);
    }
    let target = match uri.query() {
        Some(q) if !q.is_empty() => format!("{}?{}", uri.path(), q),
        _ => uri.path().to_string(),
    };
    let cookie = crate::auth::cookie_from_headers(&headers);
    let mut auth_session: Option<[u8; 16]> = None;
    if let Ok(Some(ticket)) = query_param(&target, "ticket") {
        if let Some(sess) = state.auth.consume_ticket(&ticket) {
            auth_session = Some(sess);
        }
    }
    if auth_session.is_none() {
        if let Some(c) = cookie.as_deref() {
            auth_session = state.auth.validate_id(c);
        }
    }
    let Some(auth_session) = auth_session else {
        if http::should_log_auth_failure(peer.ip()) {
            eprintln!(
                "未认证 ws peer={} cookie={}",
                http::peer_text(peer.ip()),
                if cookie.is_none() { "no" } else { "yes" }
            );
        }
        return http::plain_response(StatusCode::UNAUTHORIZED, "unauthorized\n", true);
    };

    let session_id = query_param(&target, "session")
        .ok()
        .flatten()
        .and_then(|s| parse_hex_16(&s));
    let offset = match query_param(&target, "offset").ok().flatten() {
        Some(v) => v.parse::<u64>().unwrap_or(0),
        None => 0,
    };
    let remote_only = query_param_raw(&target, "remote").ok().flatten().is_some();
    let ssh_target = match query_param(&target, "ssh") {
        Ok(v) => v,
        Err(_) => return http::plain_response(StatusCode::BAD_REQUEST, "bad ssh target\n", true),
    };

    eprintln!("ws 连接 peer={}", http::peer_text(peer.ip()));
    ws.on_upgrade(move |socket| async move {
        let reason = serve_ws(
            state,
            socket,
            auth_session,
            session_id,
            offset,
            ssh_target,
            remote_only,
        )
        .await;
        eprintln!("ws 断开 peer={}", http::peer_text(peer.ip()));
        let _ = reason;
    })
}

#[derive(Clone, Copy)]
enum PromptKind {
    HostKey,
    Password,
}

#[derive(Default)]
struct EarlyState {
    resize: Option<(u16, u16)>,
    input: Vec<Vec<u8>>,
    input_bytes: usize,
}

const MAX_EARLY_INPUT: usize = 256 * 1024;

fn handle_early_control(v: &serde_json::Value, early: &mut EarlyState, out_tx: &mpsc::Sender<OutMsg>) {
    let t = v.get("t").and_then(|x| x.as_str()).unwrap_or("");
    match t {
        "resize" => {
            let cols = v.get("cols").and_then(|x| x.as_u64()).and_then(|n| u16::try_from(n).ok());
            let rows = v.get("rows").and_then(|x| x.as_u64()).and_then(|n| u16::try_from(n).ok());
            if let (Some(cols), Some(rows)) = (cols, rows) {
                if cols >= 2 && rows >= 1 {
                    early.resize = Some((cols, rows));
                }
            }
        }
        "ping" => {
            let _ = out_tx.try_send(OutMsg::Text("{\"t\":\"pong\"}".to_string()));
        }
        _ => {}
    }
}

/// 等待与当前 SSH 交互匹配的应答；跳过/缓存浏览器在 ready 之前发来的 resize、ping 和输入。
async fn wait_prompt_answer(
    in_rx: &mut mpsc::Receiver<InMsg>,
    early: &mut EarlyState,
    kind: PromptKind,
    out_tx: &mpsc::Sender<OutMsg>,
) -> Option<Value> {
    loop {
        match in_rx.recv().await? {
            InMsg::Text(t) => {
                let Ok(v) = serde_json::from_str::<Value>(&t) else { continue };
                let ty = v.get("t").and_then(|x| x.as_str()).unwrap_or("");
                let matched = match kind {
                    PromptKind::HostKey => ty == "hostkey" && v.get("accept").is_some(),
                    PromptKind::Password => ty == "password",
                };
                if matched {
                    return Some(v);
                }
                handle_early_control(&v, early, out_tx);
            }
            InMsg::Binary(data) => {
                if early.input_bytes + data.len() <= MAX_EARLY_INPUT {
                    early.input_bytes += data.len();
                    early.input.push(data);
                }
            }
            InMsg::Closed => return None,
        }
    }
}

async fn serve_ws(
    state: AppState,
    socket: WebSocket,
    auth_session: [u8; 16],
    session_id: Option<[u8; 16]>,
    offset: u64,
    ssh_target: Option<String>,
    remote_only: bool,
) -> Result<(), ()> {
    let (sink, mut stream) = socket.split();
    let (out_tx, mut out_rx) = mpsc::channel::<OutMsg>(1024);
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    let writer_shutdown = shutdown_tx.clone();
    let writer: JoinHandle<()> = tokio::spawn(async move {
        let mut sink = sink;
        let mut pending: Option<OutMsg> = None;
        const MAX_WRITE_BATCH: usize = 256 * 1024;
        loop {
            let msg = match pending.take() {
                Some(m) => m,
                None => match out_rx.recv().await {
                    Some(m) => m,
                    None => break,
                },
            };
            match msg {
                OutMsg::Binary(first) => {
                    let mut batch: Option<Vec<u8>> = None;
                    loop {
                        match out_rx.try_recv() {
                            Ok(OutMsg::Binary(next)) => {
                                let cur_len = batch.as_ref().map(|b| b.len()).unwrap_or(first.len());
                                if cur_len + next.len() > MAX_WRITE_BATCH {
                                    pending = Some(OutMsg::Binary(next));
                                    break;
                                }
                                let buf = batch.get_or_insert_with(|| {
                                    let mut v = Vec::with_capacity(cur_len + next.len());
                                    v.extend_from_slice(&first);
                                    v
                                });
                                buf.extend_from_slice(&next);
                                if buf.len() >= MAX_WRITE_BATCH {
                                    break;
                                }
                            }
                            Ok(other) => {
                                pending = Some(other);
                                break;
                            }
                            Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
                            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => break,
                        }
                    }
                    let payload = match batch {
                        Some(v) => bytes::Bytes::from(v),
                        None => first,
                    };
                    if sink.send(Message::Binary(payload)).await.is_err() {
                        let _ = writer_shutdown.send(true);
                        return;
                    }
                }
                OutMsg::Text(t) => {
                    if sink.send(Message::Text(t.into())).await.is_err() {
                        let _ = writer_shutdown.send(true);
                        return;
                    }
                }
                OutMsg::Close(code_reason) => {
                    let ws_msg = match code_reason {
                        Some((code, reason)) => {
                            Message::Close(Some(CloseFrame { code, reason: reason.into() }))
                        }
                        None => Message::Close(None),
                    };
                    let _ = sink.send(ws_msg).await;
                    let _ = sink.close().await;
                    let _ = writer_shutdown.send(true);
                    return;
                }
            }
        }
        let _ = sink.close().await;
        let _ = writer_shutdown.send(true);
    });

    let (in_tx, mut in_rx) = mpsc::channel::<InMsg>(1024);
    let reader: JoinHandle<()> = tokio::spawn(async move {
        while let Some(item) = stream.next().await {
            let msg = match item {
                Ok(Message::Text(t)) => InMsg::Text(t.to_string()),
                Ok(Message::Binary(b)) => InMsg::Binary(b.to_vec()),
                Ok(Message::Close(_)) => break,
                Ok(_) => continue,
                Err(_) => break,
            };
            if in_tx.send(msg).await.is_err() {
                break;
            }
        }
        let _ = in_tx.send(InMsg::Closed).await;
    });

    let _guard_tx = shutdown_tx.clone();
    let alive = Arc::new(AtomicBool::new(true));
    let mut failed_frame: Option<String> = None;
    let mut early = EarlyState::default();

    let attached: Option<(Arc<crate::terminal::Session>, u64)> = if let Some(alias) = ssh_target.clone() {
        // First frame must carry the password (empty string for key/agent auth).
        let Some(first) = wait_prompt_answer(&mut in_rx, &mut early, PromptKind::Password, &out_tx).await else {
            reader.abort();
            drop(out_tx);
            let _ = tokio::time::timeout(Duration::from_secs(2), writer).await;
            return Err(());
        };
        let password = first.get("password").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let (prompt_tx, mut prompt_rx) = mpsc::unbounded_channel::<PromptRequest>();
        let prompt = PromptClient::new(prompt_tx);
        let alias2 = alias.clone();
        let prompt2 = prompt.clone();
        let pw_hint = if password.is_empty() { None } else { Some(password.clone()) };
        let mut est = tokio::spawn(async move { client::establish_remote(&alias2, pw_hint.as_deref(), &prompt2).await });
        let _ = &alias;
        let remote_result: Result<Result<Arc<RemoteConn>, SshError>, tokio::task::JoinError> = loop {
            tokio::select! {
                req = prompt_rx.recv() => {
                    let Some(req) = req else { continue; };
                    let payload_json: Value = serde_json::from_str(&req.payload).unwrap_or(Value::Null);
                    let kind = if payload_json.get("t").and_then(|x| x.as_str()) == Some("hostkey") {
                        PromptKind::HostKey
                    } else {
                        PromptKind::Password
                    };
                    if out_tx.send(OutMsg::Text(req.payload)).await.is_err() {
                        let _ = req.resp.send(None);
                        continue;
                    }
                    let parsed = wait_prompt_answer(&mut in_rx, &mut early, kind, &out_tx).await;
                    let _ = req.resp.send(parsed);
                }
                res = &mut est => { break res; }
            }
        };
        match remote_result {
            Ok(Ok(remote)) => match state
                .manager
                .attach_remote(remote, offset, auth_session, out_tx.clone(), alive.clone())
                .await
            {
                Ok(pair) => Some(pair),
                Err(e) => {
                    failed_frame = Some(error_frame(attach_reason(e)));
                    None
                }
            },
            Ok(Err(e)) => {
                failed_frame = Some(error_frame(ssh_reason(&e)));
                None
            }
            Err(_) => {
                failed_frame = Some(error_frame("ssh_failed"));
                None
            }
        }
    } else {
        match state
            .manager
            .attach(session_id, offset, remote_only, auth_session, out_tx.clone(), alive.clone())
            .await
        {
            Ok(pair) => Some(pair),
            Err(e) => {
                failed_frame = Some(error_frame(attach_reason(e)));
                None
            }
        }
    };

    let Some((session, att_id)) = attached else {
        let frame = failed_frame.unwrap_or_else(|| error_frame("error"));
        let _ = out_tx.send(OutMsg::Text(frame)).await;
        drop(out_tx);
        reader.abort();
        let _ = tokio::time::timeout(Duration::from_secs(2), writer).await;
        return Err(());
    };
    if let Some((cols, rows)) = early.resize {
        session.resize(cols, rows).await;
    }
    for data in early.input.drain(..) {
        session.write_input(data).await;
    }

    let mut closed_rx = session.subscribe_closed();
    loop {
        if !alive.load(Ordering::Acquire) {
            break;
        }
        tokio::select! {
            changed = shutdown_rx.changed() => {
                match changed {
                    Ok(()) => if *shutdown_rx.borrow() { break; },
                    Err(_) => break,
                }
            }
            changed = closed_rx.changed() => {
                match changed {
                    Ok(()) => if *closed_rx.borrow() { break; },
                    Err(_) => break,
                }
            }
            msg = in_rx.recv() => {
                match msg {
                    None | Some(InMsg::Closed) => break,
                    Some(InMsg::Binary(data)) => {
                        if !alive.load(Ordering::Acquire) { break; }
                        session.write_input(data).await;
                    }
                    Some(InMsg::Text(text)) => {
                        if !alive.load(Ordering::Acquire) { break; }
                        let Ok(v) = serde_json::from_str::<Value>(&text) else { continue; };
                        let t = v.get("t").and_then(|x| x.as_str()).unwrap_or("");
                        match t {
                            "close" => {
                                state.manager.destroy_session(&session).await;
                                break;
                            }
                            "ping" => {
                                let _ = out_tx.send(OutMsg::Text("{\"t\":\"pong\"}".to_string())).await;
                            }
                            "cwd" => {
                                crate::terminal::refresh_cwd(&session, true).await;
                            }
                            "resize" => {
                                let cols = v.get("cols").and_then(|x| x.as_u64()).and_then(|n| u16::try_from(n).ok());
                                let rows = v.get("rows").and_then(|x| x.as_u64()).and_then(|n| u16::try_from(n).ok());
                                if let (Some(cols), Some(rows)) = (cols, rows) {
                                    if cols >= 2 && rows >= 1 {
                                        session.resize(cols, rows).await;
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
    }

    state.manager.detach(&session, att_id);
    drop(out_tx);
    reader.abort();
    let _ = tokio::time::timeout(Duration::from_secs(2), writer).await;
    Ok(())
}
